//! Reads the text in an image in a separate process: `hoardling --read-image`
//! takes a PNG on standard input and writes the text to standard output.
//! macOS keeps its text recognition in memory once it is loaded, so it must
//! never be loaded into the app itself.

use hoardling_core::png_size;
use hoardling_sys::ocr::OcrError;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

const FLAG: &str = "--read-image";

const NO_LANGUAGE: i32 = 3;
const BAD_IMAGE: i32 = 4;
const FAILED: i32 = 5;
const GAVE_UP: i32 = 6;

const TIME_LIMIT: Duration = Duration::from_secs(30);
// Only matters when the app could not end the child itself.
const CHILD_TIME_LIMIT: Duration = Duration::from_secs(35);
const POLL: Duration = Duration::from_millis(20);
const PARENT_POLL: Duration = Duration::from_millis(250);

const MAX_PIXELS: u64 = 100_000_000;
const MAX_IMAGE_BYTES: usize = 128 << 20;
const MAX_TEXT_BYTES: usize = 8 << 20;
const MAX_ERROR_BYTES: usize = 64 << 10;
const MAX_REASON_CHARS: usize = 300;

#[cfg(windows)]
const KEPT_ENVIRONMENT: &[&str] = &["SystemRoot", "SystemDrive", "windir"];
#[cfg(not(windows))]
const KEPT_ENVIRONMENT: &[&str] = &["HOME", "TMPDIR"];

#[cfg(target_os = "macos")]
use hoardling_sys::macos::ocr::recognise;
#[cfg(windows)]
use hoardling_sys::windows::ocr::recognise;

#[cfg(not(any(windows, target_os = "macos")))]
fn recognise(_png: &[u8]) -> Result<String, OcrError> {
    Err(failed("this system has no text recognition"))
}

/// Blocks until the child is done, so call it from a worker thread. Setting
/// `cancel` ends the child and returns `OcrError::Failed`.
pub fn read_text(png: &[u8], cancel: &AtomicBool) -> Result<String, OcrError> {
    let program = std::env::current_exe().map_err(could_not_start)?;
    read_text_with(&program, TIME_LIMIT, png, cancel)
}

#[doc(hidden)]
pub fn read_text_with(
    program: &Path,
    time_limit: Duration,
    png: &[u8],
    cancel: &AtomicBool,
) -> Result<String, OcrError> {
    check_image(png)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(cancelled());
    }
    let deadline = Instant::now() + time_limit;
    let reader = Reader::start(program).map_err(could_not_start)?;

    thread::scope(|scope| {
        // Dropped before the scope waits for the thread below, and that only
        // ends once the child has.
        let mut reader = reader;
        let (input, output, errors) = (
            reader.child.stdin.take(),
            reader.child.stdout.take(),
            reader.child.stderr.take(),
        );
        // shortcut: a process that keeps the child's input open without reading it blocks this
        // thread, and with it the call. Copy the image for a thread of its own if one turns up.
        thread::Builder::new()
            .name("image reader".into())
            .spawn_scoped(scope, move || {
                // A child that stops reading early says why in its exit code.
                input.map(|mut input| input.write_all(png))
            })
            .map_err(could_not_start)?;
        let text = pipe(move || read_up_to(output, MAX_TEXT_BYTES))?;
        let errors = pipe(move || read_end(errors, MAX_ERROR_BYTES))?;

        let status = reader.wait(deadline, cancel)?;
        // Known without the text, which may never come when another process holds the pipe.
        match status.code() {
            Some(NO_LANGUAGE) => return Err(OcrError::NoLanguage),
            Some(BAD_IMAGE) => return Err(OcrError::BadImage),
            _ => {}
        }
        let text = received(&text, deadline, cancel)?;
        if text.len() > MAX_TEXT_BYTES {
            return Err(failed("there is too much text"));
        }
        match status.code() {
            Some(0) => String::from_utf8(text).map_err(|_| failed("the text came back damaged")),
            Some(FAILED) => {
                let errors = received(&errors, deadline, cancel)?;
                Err(OcrError::Failed(last_line(&errors)))
            }
            // What a crash prints may quote the text, so it is not passed on.
            _ => Err(failed(&format!(
                "the reader stopped unexpectedly, {status}"
            ))),
        }
    })
}

struct Reader {
    child: Child,
    #[cfg(windows)]
    _job: Option<job::Job>,
}

impl Reader {
    fn start(program: &Path) -> io::Result<Self> {
        let mut command = Command::new(program);
        command
            .arg(FLAG)
            .env_clear()
            .envs(
                KEPT_ENVIRONMENT
                    .iter()
                    .filter_map(|name| Some((name, std::env::var_os(name)?))),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows::Win32::System::Threading::{
                BELOW_NORMAL_PRIORITY_CLASS, DETACHED_PROCESS,
            };
            command.creation_flags((DETACHED_PROCESS | BELOW_NORMAL_PRIORITY_CLASS).0);
        }

        #[cfg_attr(not(windows), expect(unused_mut))]
        let mut reader = Reader {
            child: command.spawn()?,
            #[cfg(windows)]
            _job: None,
        };
        // The child has had no input yet. If the app dies before this line,
        // the child finds its input closed and ends by itself.
        #[cfg(windows)]
        {
            reader._job = Some(job::Job::holding(&reader.child)?);
        }
        Ok(reader)
    }

    fn wait(&mut self, deadline: Instant, cancel: &AtomicBool) -> Result<ExitStatus, OcrError> {
        loop {
            let status = self.child.try_wait();
            if let Some(status) = status.map_err(|e| failed(&e.to_string()))? {
                return Ok(status);
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            if Instant::now() >= deadline {
                return Err(failed("it took too long"));
            }
            thread::sleep(POLL);
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(windows)]
mod job {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows::core::PCWSTR;

    /// Ends the child when the last handle closes, which Windows also does
    /// when the app is killed.
    pub struct Job(OwnedHandle);

    impl Job {
        pub fn holding(child: &Child) -> io::Result<Self> {
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            // The second flag keeps Windows from showing a dialog when the
            // child crashes.
            limits.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            // SAFETY: the new handle has one owner, `limits` outlives the call
            // that reads it and has the size given, and `child` is open.
            unsafe {
                let handle = CreateJobObjectW(None, PCWSTR::null()).map_err(os_error)?;
                let job = Job(OwnedHandle::from_raw_handle(handle.0));
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of_val(&limits) as u32,
                )
                .map_err(os_error)?;
                AssignProcessToJobObject(
                    HANDLE(job.0.as_raw_handle()),
                    HANDLE(child.as_raw_handle()),
                )
                .map_err(os_error)?;
                Ok(job)
            }
        }
    }

    fn os_error(error: windows::core::Error) -> io::Error {
        io::Error::other(error.message())
    }
}

/// Does not return if this process was started to read an image. Call it
/// before anything else in `main`.
pub fn run_if_child() {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == FLAG) {
        run_child(recognise);
    }
}

#[doc(hidden)]
pub fn run_child(recognise: impl FnOnce(&[u8]) -> Result<String, OcrError>) -> ! {
    let code = match answer(recognise) {
        Ok(()) => 0,
        Err(OcrError::NoLanguage) => NO_LANGUAGE,
        Err(OcrError::BadImage) => BAD_IMAGE,
        Err(OcrError::Failed(reason)) => {
            let reason: Vec<&str> = reason.lines().collect();
            let _ = writeln!(io::stderr(), "{}", reason.join(" "));
            FAILED
        }
    };
    std::process::exit(code)
}

fn answer(recognise: impl FnOnce(&[u8]) -> Result<String, OcrError>) -> Result<(), OcrError> {
    let io_failed = |e: io::Error| failed(&e.to_string());
    #[cfg(unix)]
    // SAFETY: only changes this process's own priority.
    unsafe {
        libc::nice(10);
    }
    end_with_parent().map_err(io_failed)?;

    let png = read_up_to(Some(io::stdin().lock()), MAX_IMAGE_BYTES).map_err(io_failed)?;
    check_image(&png)?;
    let text = recognise(&png)?;

    let mut output = io::stdout().lock();
    output
        .write_all(text.as_bytes())
        .and_then(|()| output.flush())
        .map_err(io_failed)
}

// On Windows the job object ends the child with the app. Elsewhere a process is
// not told that its parent died, so it has to look.
fn end_with_parent() -> io::Result<()> {
    #[cfg(unix)]
    let parent = std::os::unix::process::parent_id();
    let started = Instant::now();
    let watch = move || {
        loop {
            thread::sleep(PARENT_POLL);
            #[cfg(unix)]
            if std::os::unix::process::parent_id() != parent {
                exit_at_once();
            }
            if started.elapsed() > CHILD_TIME_LIMIT {
                exit_at_once();
            }
        }
    };
    thread::Builder::new().name("watch".into()).spawn(watch)?;
    Ok(())
}

// The main thread may be deep inside a system library, whose clean-up code must
// not run underneath it.
fn exit_at_once() -> ! {
    #[cfg(unix)]
    // SAFETY: ends the process without running any more of its code.
    unsafe {
        libc::_exit(GAVE_UP)
    }
    #[cfg(windows)]
    // SAFETY: the handle always stands for this process.
    unsafe {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        let _ = TerminateProcess(GetCurrentProcess(), GAVE_UP as u32);
    }
    #[cfg(not(unix))]
    std::process::exit(GAVE_UP)
}

fn check_image(png: &[u8]) -> Result<(), OcrError> {
    let (width, height) = png_size(png).ok_or(OcrError::BadImage)?;
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || pixels > MAX_PIXELS || png.len() > MAX_IMAGE_BYTES {
        return Err(OcrError::BadImage);
    }
    Ok(())
}

// One byte more than `most` tells the caller that there was too much.
fn read_up_to(source: Option<impl Read>, most: usize) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(source) = source {
        source.take(most as u64 + 1).read_to_end(&mut bytes)?;
    }
    Ok(bytes)
}

// The reason is written last, after whatever a system library had to say.
fn read_end(source: Option<impl Read>, most: usize) -> io::Result<Vec<u8>> {
    let mut end = Vec::new();
    if let Some(mut source) = source {
        while source.by_ref().take(most as u64).read_to_end(&mut end)? > 0 {
            end.drain(..end.len().saturating_sub(most));
        }
    }
    Ok(end)
}

type Answer = Receiver<io::Result<Vec<u8>>>;

// Not part of the scope: another process that holds the pipe open would keep the thread for ever.
fn pipe(read: impl FnOnce() -> io::Result<Vec<u8>> + Send + 'static) -> Result<Answer, OcrError> {
    let (send, answer) = mpsc::channel();
    thread::Builder::new()
        .name("image reader".into())
        .spawn(move || send.send(read()))
        .map_err(could_not_start)?;
    Ok(answer)
}

fn received(answer: &Answer, deadline: Instant, cancel: &AtomicBool) -> Result<Vec<u8>, OcrError> {
    loop {
        match answer.recv_timeout(POLL) {
            Ok(Ok(bytes)) => return Ok(bytes),
            Err(RecvTimeoutError::Timeout) => {}
            _ => return Err(failed("the reader's answer could not be read")),
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(cancelled());
        }
        if Instant::now() >= deadline {
            return Err(failed("it took too long"));
        }
    }
}

fn last_line(errors: &[u8]) -> String {
    let errors = String::from_utf8_lossy(errors);
    let line = errors.lines().rfind(|line| !line.trim().is_empty());
    line.unwrap_or("no reason was given")
        .chars()
        .take(MAX_REASON_CHARS)
        .collect()
}

fn failed(reason: &str) -> OcrError {
    OcrError::Failed(reason.into())
}

fn cancelled() -> OcrError {
    failed("it was cancelled")
}

fn could_not_start(error: io::Error) -> OcrError {
    failed(&format!("the reader could not be started: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_survives_many_warnings() {
        let printed = "a warning\n".repeat(5000) + "no memory\n";
        let end = read_end(Some(printed.as_bytes()), 100).unwrap();
        assert_eq!(end.len(), 100);
        assert_eq!(last_line(&end), "no memory");
    }
}
