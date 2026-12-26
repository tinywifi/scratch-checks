use std::fmt;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use system::Tree;

const TIME_LIMIT: Duration = Duration::from_secs(5);
const MAX_OUTPUT: usize = 4 * 1024 * 1024;

/// A program the user allows scripts to start. The arguments may hold a key or
/// a password, so there is no `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Program {
    pub name: String,
    pub path: PathBuf,
    pub args: Vec<String>,
}

pub struct Programs {
    list: Vec<Program>,
}

/// The messages name neither the program nor its input or output: a script may
/// pass clip text as any of them.
#[derive(Debug)]
pub enum ProgramError {
    Unknown,
    System(io::Error),
    TimedOut,
    TooMuchOutput,
    NotUtf8,
    Failed(Option<i32>),
}

impl fmt::Display for ProgramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProgramError::Unknown => f.write_str("no program with this name is in the list"),
            ProgramError::System(e) => write!(f, "the program could not be run: {e}"),
            ProgramError::TimedOut => write!(
                f,
                "the program was ended after {} seconds",
                TIME_LIMIT.as_secs()
            ),
            ProgramError::TooMuchOutput => write!(
                f,
                "the program was ended because it wrote more than {} MiB",
                MAX_OUTPUT / (1024 * 1024)
            ),
            ProgramError::NotUtf8 => f.write_str("the program's output is not UTF-8 text"),
            ProgramError::Failed(Some(code)) => {
                write!(f, "the program failed with exit code {code}")
            }
            ProgramError::Failed(None) => f.write_str("the program was ended by a signal"),
        }
    }
}

impl std::error::Error for ProgramError {}

impl From<io::Error> for ProgramError {
    fn from(e: io::Error) -> ProgramError {
        ProgramError::System(e)
    }
}

impl Programs {
    pub fn new(list: &[Program]) -> Programs {
        Programs {
            list: list.to_vec(),
        }
    }

    pub fn run(&self, name: &str, input: &str) -> Result<String, ProgramError> {
        let program = self
            .list
            .iter()
            .find(|p| p.name == name)
            .ok_or(ProgramError::Unknown)?;
        let deadline = Instant::now() + TIME_LIMIT;
        let mut running = Running::start(program)?;
        let output = running.talk(input, deadline)?;
        let status = running.finish(deadline)?.ok_or(ProgramError::TimedOut)?;
        if !status.success() {
            return Err(ProgramError::Failed(status.code()));
        }
        String::from_utf8(output).map_err(|_| ProgramError::NotUtf8)
    }
}

/// A started program and everything it starts in turn. Dropping this ends them all.
struct Running {
    child: Child,
    tree: Option<Tree>,
}

impl Running {
    fn start(program: &Program) -> io::Result<Running> {
        let mut command = Command::new(&program.path);
        command
            .args(&program.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        system::prepare(&mut command);
        let mut running = Running {
            child: command.spawn()?,
            tree: None,
        };
        running.tree = Some(Tree::of(&running.child)?);
        Ok(running)
    }

    // Both threads end when the pipes close. Nobody joins them, because a
    // process that got away from the tree could keep a pipe open.
    fn talk(&mut self, input: &str, deadline: Instant) -> Result<Vec<u8>, ProgramError> {
        let pipes = self.child.stdin.take().zip(self.child.stdout.take());
        let (mut stdin, stdout) = pipes
            .ok_or(io::ErrorKind::BrokenPipe)
            .map_err(io::Error::from)?;
        let input = input.as_bytes().to_vec();
        thread::Builder::new().spawn(move || {
            // A program may end without reading all of its input.
            let _ = stdin.write_all(&input);
        })?;
        let (done, finished) = mpsc::channel();
        thread::Builder::new().spawn(move || {
            let mut output = Vec::new();
            let read = stdout.take(MAX_OUTPUT as u64 + 1).read_to_end(&mut output);
            let _ = done.send(read.map(|_| output));
        })?;
        let output = finished
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| ProgramError::TimedOut)??;
        if output.len() > MAX_OUTPUT {
            return Err(ProgramError::TooMuchOutput);
        }
        Ok(output)
    }

    /// `None` if the program still runs at the deadline.
    fn finish(&mut self, deadline: Instant) -> io::Result<Option<ExitStatus>> {
        while !system::has_exited(&mut self.child)? {
            if Instant::now() >= deadline {
                return Ok(None);
            }
            thread::sleep(Duration::from_millis(2));
        }
        self.end().map(Some)
    }

    fn end(&mut self) -> io::Result<ExitStatus> {
        drop(self.tree.take());
        let _ = self.child.kill();
        self.child.wait()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

#[cfg(unix)]
mod system {
    use std::io;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};

    pub fn prepare(command: &mut Command) {
        command.process_group(0);
    }

    /// The process group, which has the id of the program that leads it.
    pub struct Tree(libc::pid_t);

    impl Tree {
        pub fn of(child: &Child) -> io::Result<Tree> {
            libc::pid_t::try_from(child.id())
                .map(Tree)
                .map_err(io::Error::other)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            // SAFETY: only sends a signal. The program has not been waited for
            // yet, so its id still belongs to it.
            unsafe { libc::kill(-self.0, libc::SIGKILL) };
        }
    }

    // `Child::try_wait` would free the process id while the group still needs it.
    pub fn has_exited(child: &mut Child) -> io::Result<bool> {
        // SAFETY: all zeros is a valid `siginfo_t`, and `waitid` only writes to it.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
            if libc::waitid(libc::P_PID, child.id(), &mut info, flags) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(info.si_pid() != 0)
        }
    }
}

#[cfg(windows)]
mod system {
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    use windows::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    };
    use windows::core::PCWSTR;

    // Suspended, so that it can't start anything before it is in the job.
    pub fn prepare(command: &mut Command) {
        command.creation_flags((CREATE_NO_WINDOW | CREATE_SUSPENDED).0);
    }

    /// A job object. Windows ends everything in it when its only handle closes.
    pub struct Tree {
        _job: OwnedHandle,
    }

    impl Tree {
        pub fn of(child: &Child) -> io::Result<Tree> {
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: the handles are open, and the size is that of `limits`.
            let job = unsafe {
                let job = OwnedHandle::from_raw_handle(CreateJobObjectW(None, PCWSTR::null())?.0);
                SetInformationJobObject(
                    HANDLE(job.as_raw_handle()),
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast(),
                    size_of_val(&limits) as u32,
                )?;
                AssignProcessToJobObject(
                    HANDLE(job.as_raw_handle()),
                    HANDLE(child.as_raw_handle()),
                )?;
                job
            };
            resume(child.id())?;
            Ok(Tree { _job: job })
        }
    }

    // `Command` does not give out the handle of the first thread, so look it up.
    fn resume(process: u32) -> io::Result<()> {
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut resumed = false;
        // SAFETY: the handles are open, and `entry` says how large it is.
        unsafe {
            let threads =
                OwnedHandle::from_raw_handle(CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?.0);
            let list = HANDLE(threads.as_raw_handle());
            let mut next = Thread32First(list, &mut entry);
            while next.is_ok() {
                if entry.th32OwnerProcessID == process {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID)?;
                    let thread = OwnedHandle::from_raw_handle(thread.0);
                    if ResumeThread(HANDLE(thread.as_raw_handle())) == u32::MAX {
                        return Err(io::Error::last_os_error());
                    }
                    resumed = true;
                }
                next = Thread32Next(list, &mut entry);
            }
        }
        resumed
            .then_some(())
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    pub fn has_exited(child: &mut Child) -> io::Result<bool> {
        Ok(child.try_wait()?.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoardling_core::script::{Outcome, Script, ScriptClip};

    // The test binary prints a heading of its own before the child's output.
    const START: &str = "<<child>>";

    /// This test binary, started again to run only `child` below.
    fn program(mode: &str, args: &[&str]) -> Program {
        let own = [
            "--exact",
            "programs::tests::child",
            "--ignored",
            "--nocapture",
            "--",
            mode,
        ];
        Program {
            name: mode.to_owned(),
            path: std::env::current_exe().unwrap(),
            args: own.iter().chain(args).map(|a| (*a).to_owned()).collect(),
        }
    }

    fn output(result: Result<String, ProgramError>) -> String {
        let text = result.unwrap();
        let (_, output) = text.split_once(START).expect("the child did not run");
        output.to_owned()
    }

    // Windows hands a child every handle that can be inherited, also an output that it was not
    // given, and `run` would then wait for the child.
    #[cfg(windows)]
    fn keep_output_to_ourselves() {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::{
            HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation,
        };
        for handle in [io::stdout().as_raw_handle(), io::stderr().as_raw_handle()] {
            // SAFETY: both stay open for as long as this process runs.
            unsafe {
                SetHandleInformation(HANDLE(handle), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0))
                    .unwrap();
            }
        }
    }

    #[test]
    #[ignore = "the other tests start it as a program"]
    #[expect(clippy::zombie_processes, reason = "leaving one behind is the test")]
    fn child() {
        let mut args = std::env::args().skip_while(|a| a != "--").skip(1);
        let Some(mode) = args.next() else { return };
        let mut out = io::stdout().lock();
        out.write_all(START.as_bytes()).unwrap();
        match mode.as_str() {
            "echo" => {
                let mut input = Vec::new();
                io::stdin().read_to_end(&mut input).unwrap();
                out.write_all(&input).unwrap();
            }
            "arguments" => {
                for arg in args {
                    writeln!(out, "{arg}").unwrap();
                }
            }
            "endless" => while out.write_all(&[b'a'; 4096]).is_ok() {},
            "latin1" => out.write_all(b"caf\xe9").unwrap(),
            "fail" => {
                out.flush().unwrap();
                std::process::exit(3);
            }
            "family" => {
                let late = program("late", &[&args.next().unwrap(), &args.next().unwrap()]);
                let mut command = Command::new(late.path);
                command.args(late.args);
                if args.next().as_deref() == Some("wait") {
                    command.spawn().unwrap();
                    thread::sleep(Duration::from_secs(60));
                }
                #[cfg(windows)]
                keep_output_to_ourselves();
                command
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .unwrap();
            }
            "late" => {
                let marker = PathBuf::from(args.next().unwrap());
                std::fs::write(marker.with_extension("started"), "").unwrap();
                thread::sleep(Duration::from_secs(args.next().unwrap().parse().unwrap()));
                std::fs::write(marker, "").unwrap();
            }
            other => panic!("unknown mode {other}"),
        }
        out.flush().unwrap();
        std::process::exit(0);
    }

    #[test]
    fn unknown_program_is_an_error() {
        let programs = Programs::new(&[program("echo", &[])]);
        let e = programs.run("a secret", "another").unwrap_err();
        assert!(matches!(e, ProgramError::Unknown));
        assert!(!format!("{e} {e:?}").contains("secret"));
    }

    #[test]
    fn missing_program_is_an_error() {
        let missing = Program {
            name: "x".to_owned(),
            path: PathBuf::from("hoardling-no-such-program"),
            args: Vec::new(),
        };
        let e = Programs::new(&[missing]).run("x", "").unwrap_err();
        assert!(matches!(e, ProgramError::System(_)), "{e}");
    }

    #[test]
    fn slow_program_is_ended_with_its_children() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let family = program("family", &[marker.to_str().unwrap(), "7", "wait"]);
        let start = Instant::now();
        let e = Programs::new(&[family]).run("family", "").unwrap_err();
        let took = start.elapsed();
        assert!(matches!(e, ProgramError::TimedOut), "{e}");
        assert!(took >= TIME_LIMIT && took < TIME_LIMIT * 2, "{took:?}");
        assert!(marker.with_extension("started").exists());
        thread::sleep(Duration::from_secs(4));
        assert!(!marker.exists(), "the child of the program lived on");
    }

    #[test]
    fn nothing_outlives_a_program_that_ended_well() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("marker");
        let family = program("family", &[marker.to_str().unwrap(), "2"]);
        output(Programs::new(&[family]).run("family", ""));
        thread::sleep(Duration::from_secs(4));
        assert!(!marker.exists(), "the child of the program lived on");
    }

    #[test]
    fn arguments_are_not_a_shell_line() {
        let args = [
            "a b",
            "; echo no",
            "& echo no",
            "$(echo no)",
            "`echo no`",
            "%PATH%",
            "$HOME",
            "*",
            "> no.txt",
            "say \"hi\"",
            "it's",
            "back\\slash\\",
            "",
            "\u{fc}\u{4f60}\u{1f600}",
        ];
        let programs = Programs::new(&[program("arguments", &args)]);
        let out = output(programs.run("arguments", ""));
        assert_eq!(out.lines().collect::<Vec<_>>(), args);
    }

    #[test]
    fn non_ascii_goes_there_and_back() {
        let programs = Programs::new(&[program("echo", &[])]);
        let text = "stra\u{df}e \u{4f60}\u{597d} \"\u{1f600}\"\r\nend";
        let script = Script::compile(&format!(
            "let answer = run(\"echo\", clip.text).split(\"{START}\");
             if matches(answer[1], \"^stra\u{df}e .*\\\"\u{1f600}\\\"\\r\\nend$\") {{ clip.text = answer[1]; }}
             clip.title = \"\u{fc}\";"
        ))
        .unwrap();
        let clip = ScriptClip {
            text: Some(text.to_owned()),
            app: None,
            title: None,
            group: None,
        };
        let runner = |name: &str, input: &str| programs.run(name, input).map_err(|e| e.to_string());
        let Ok(Outcome::Keep(clip)) = script.run_with(clip, Some(&runner)) else {
            panic!("the script failed");
        };
        assert_eq!(clip.text.as_deref(), Some(text));
        assert_eq!(clip.title.as_deref(), Some("\u{fc}"));
    }

    #[test]
    fn output_that_is_not_utf8_is_an_error() {
        let e = Programs::new(&[program("latin1", &[])])
            .run("latin1", "")
            .unwrap_err();
        assert!(matches!(e, ProgramError::NotUtf8), "{e}");
    }

    #[test]
    fn endless_output_is_cut_off() {
        let start = Instant::now();
        let e = Programs::new(&[program("endless", &[])])
            .run("endless", "")
            .unwrap_err();
        assert!(matches!(e, ProgramError::TooMuchOutput), "{e}");
        assert!(start.elapsed() < TIME_LIMIT);
    }

    #[test]
    fn large_input_and_output_do_not_block_each_other() {
        let text = "a".repeat(MAX_OUTPUT - 1024);
        let programs = Programs::new(&[program("echo", &[])]);
        assert!(output(programs.run("echo", &text)) == text);
    }

    #[test]
    fn program_may_ignore_its_input() {
        let programs = Programs::new(&[program("arguments", &["done"])]);
        let text = "a".repeat(MAX_OUTPUT);
        assert_eq!(output(programs.run("arguments", &text)), "done\n");
    }

    #[test]
    fn failed_program_shows_its_exit_code() {
        let e = Programs::new(&[program("fail", &[])])
            .run("fail", "")
            .unwrap_err();
        assert!(matches!(e, ProgramError::Failed(Some(3))), "{e}");
        assert!(e.to_string().contains("exit code 3"));
    }
}
