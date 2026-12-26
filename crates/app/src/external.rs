//! Editing a clip in another program.
//!
//! A session is over when one of these is true and the file holds nothing that
//! was not reported:
//! - The app called `finish`, because the person said so.
//! - The process we started has ended, and it was the editor itself: it ran for
//!   `LONG_RUN`, or the file changed while it ran. A process that ends sooner may
//!   have handed the file to a program that was already running, so its end says
//!   nothing.
//! - The system reported that it could not open the file.
//! - The file did not change for `IDLE_LIMIT`, whatever the process does. That is
//!   told, since the editor can still have the file open.

use crate::instance::elevated;
use crate::lang::Lang;
use hoardling_core::{Kind, is_png};
use hoardling_sys::volume::make_private;
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};
use system::Process;

const FOLDER: &str = "editing";
const TEXT_FILE: &str = "clip.txt";
const IMAGE_FILE: &str = "clip.png";
const RECORD: &str = "known";
const BOM: &[u8] = b"\xef\xbb\xbf";

/// How long size and time must stay the same before the file counts as written.
const SETTLE: Duration = Duration::from_millis(500);
/// How long a missing, empty or locked file may be a save in progress.
const GAP: Duration = Duration::from_secs(3);
/// No program takes this long to hand a file to a running one.
const LONG_RUN: Duration = Duration::from_secs(30);
/// A change seen this soon after the process was last alive was made by it.
const LAST_LOOK: Duration = Duration::from_secs(2);
const IDLE_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);

type Digest = [u8; 32];

/// Stands last in the record of a clip that was deleted for good.
const DISCARDED: Digest = [0; 32];

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    Unchanged,
    /// The new content. Call `taken_over` once it is stored, or `refused`.
    Saved(Vec<u8>),
    /// The session is over and its files are gone, except for these. They hold
    /// something that was not taken over, so tell the person with `left_sentence`.
    Finished(Vec<PathBuf>),
}

pub enum Error {
    /// Only text and PNG images can be edited, and only within the size limit.
    Unsupported,
    /// An editor with administrator rights would lend them to whatever it opens.
    Elevated,
    Folder(io::Error),
    Start(io::Error),
    /// The person saved something else than UTF-8. Their file stays here.
    NotUtf8(PathBuf),
    /// The person saved something else than a PNG image. Their file stays here.
    NotPng(PathBuf),
    /// The person saved more than the app takes. Their file stays here.
    TooLarge(PathBuf),
    /// The app could not store what the person saved. Their file stays here.
    NotStored(PathBuf),
    /// Nothing was saved for `IDLE_LIMIT`.
    GivenUp,
}

impl Error {
    /// What the person reads. It names the file that stays, so it must not go into a log.
    pub fn sentence(&self, lang: &Lang) -> String {
        use io::ErrorKind::{InvalidInput, QuotaExceeded, StorageFull, Unsupported};
        let (key, path) = match self {
            Error::Unsupported => ("external.unsupported", None),
            Error::Elevated => ("external.elevated", None),
            Error::Folder(e) => match e.kind() {
                StorageFull | QuotaExceeded => ("external.full", None),
                Unsupported => ("external.not-private", None),
                _ => ("external.no-file", None),
            },
            Error::Start(e) if e.kind() == InvalidInput => ("external.batch-file", None),
            Error::Start(_) => ("external.no-program", None),
            Error::NotUtf8(path) => ("external.not-utf8", Some(path)),
            Error::NotPng(path) => ("external.not-png", Some(path)),
            Error::TooLarge(path) => ("external.too-large", Some(path)),
            Error::NotStored(path) => ("external.not-stored", Some(path)),
            Error::GivenUp => ("external.given-up", None),
        };
        let path = path.map_or(String::new(), |path| path.display().to_string());
        lang.say(key, &[("path", &path)])
    }
}

/// For the log, so it leaves out the path.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported => {
                f.write_str("only text and images within the size limit can be edited")
            }
            Error::Elevated => f.write_str("an administrator copy starts no editor"),
            Error::Folder(e) => write!(f, "cannot make a private file for editing: {e}"),
            Error::Start(e) => write!(f, "cannot start the editor: {e}"),
            Error::NotUtf8(_) => f.write_str("the text saved in the editor is not UTF-8"),
            Error::NotPng(_) => f.write_str("the image saved in the editor is not a PNG"),
            Error::TooLarge(_) => f.write_str("the file saved in the editor is too large"),
            Error::NotStored(_) => f.write_str("what the editor saved could not be stored"),
            Error::GivenUp => f.write_str("the editor saved nothing for a long time"),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}

impl std::error::Error for Error {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

pub struct Session {
    kind: Kind,
    folder: PathBuf,
    file: PathBuf,
    /// The text began with a byte order mark when it was opened.
    bom: bool,
    max_bytes: u64,
    /// What the app has, oldest first. The last one is the clip as it is now.
    known: Vec<Digest>,
    /// Reported, but not taken over yet.
    waiting: Option<Digest>,
    first: Option<Stamp>,
    seen: Option<Stamp>,
    read: Option<Stamp>,
    /// When the file was last seen to change.
    since: Instant,
    opened: Instant,
    process: Option<Process>,
    alive_at: Instant,
    /// The process turned out to be the editor and not a messenger.
    is_editor: bool,
    closed: bool,
}

/// Writes the clip to a private file below `dir` and starts `program`, or the
/// system's default for the file type. A clip or a save over `max_bytes` is refused, and so is
/// everything in a copy with administrator rights.
///
/// On Windows, call it on the window's thread, since the default may be started
/// through COM. There `dir` should also be outside AppData: Windows moves new files
/// that a Store app writes there to a place of its own, so a save that replaces the
/// file would never be seen.
pub fn open(
    dir: &Path,
    bytes: &[u8],
    kind: Kind,
    program: Option<&Path>,
    max_bytes: u64,
) -> Result<Session, Error> {
    open_as(elevated(), dir, bytes, kind, program, max_bytes)
}

fn open_as(
    elevated: bool,
    dir: &Path,
    bytes: &[u8],
    kind: Kind,
    program: Option<&Path>,
    max_bytes: u64,
) -> Result<Session, Error> {
    if elevated {
        return Err(Error::Elevated);
    }
    let mut session = Session::prepare(dir, bytes, kind, max_bytes)?;
    session.process = system::start(&session.file, program).map_err(Error::Start)?;
    Ok(session)
}

/// The `dir` for `open` and `sweep` of a Hoardling that has its history in `data`.
pub fn folder(data: &Path) -> PathBuf {
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    let app_data = var("APPDATA").filter(|_| cfg!(windows));
    folder_beside(data, app_data, var("USERPROFILE"))
}

// The uninstaller knows this name too.
fn folder_beside(data: &Path, app_data: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    match (app_data, home) {
        (Some(app_data), Some(home)) if data.starts_with(&app_data) => home.join(".hoardling"),
        _ => data.into(),
    }
}

/// What the person reads about files that stay after `Finished` or `sweep`. It names them, so it
/// must not go into a log.
pub fn left_sentence(files: &[PathBuf], lang: &Lang) -> Option<String> {
    let names: Vec<_> = files
        .iter()
        .map(|file| file.display().to_string())
        .collect();
    let count = files.len() as u64;
    (count > 0).then(|| lang.count("external.left", count, &[("files", &names.join(", "))]))
}

/// Removes what an earlier run left below `dir` and returns the files that stay,
/// because they hold changes that were not taken over. Like the end of a session, it
/// also removes `dir` itself when that is empty. Call it once at the start,
/// before the first `open`.
pub fn sweep(dir: &Path, max_bytes: u64) -> io::Result<Vec<PathBuf>> {
    let editing = std::path::absolute(dir)?.join(FOLDER);
    match fs::symlink_metadata(&editing) {
        Ok(meta) if meta.is_dir() => {}
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        // Not there, or a link to something that is not ours.
        _ => return Ok(Vec::new()),
    }
    let mut kept = Vec::new();
    for entry in fs::read_dir(&editing)?.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            kept.extend(remove_session(&path, &read_record(&path), max_bytes));
        } else if path.extension().is_some_and(|e| e == RECORD) {
            remove_stray_record(&path.with_extension(""));
        }
    }
    remove_empty(&editing);
    Ok(kept)
}

impl Session {
    fn prepare(dir: &Path, bytes: &[u8], kind: Kind, max_bytes: u64) -> Result<Session, Error> {
        let name = match kind {
            Kind::Text => TEXT_FILE,
            Kind::Image => IMAGE_FILE,
            Kind::Files | Kind::Other => return Err(Error::Unsupported),
        };
        if bytes.len() as u64 > max_bytes || !is_valid(kind, bytes) {
            return Err(Error::Unsupported);
        }
        let editing = private_folder(dir).map_err(Error::Folder)?;
        let folder = editing.join(hoardling_core::transform::guid());
        let file = folder.join(name);
        let digest = digest(bytes);
        let written = fs::create_dir(&folder)
            .and_then(|()| add_to_record(&folder, &digest))
            .and_then(|()| fs::write(&file, bytes));
        if let Err(e) = written {
            let _ = fs::remove_dir_all(&folder);
            remove_stray_record(&folder);
            remove_empty(&editing);
            return Err(Error::Folder(e));
        }
        let stamp = Stamp::of(&file);
        let now = Instant::now();
        Ok(Session {
            kind,
            folder,
            file,
            bom: bytes.starts_with(BOM),
            max_bytes,
            known: vec![digest],
            waiting: None,
            first: stamp,
            seen: stamp,
            read: stamp,
            since: now,
            opened: now,
            process: None,
            alive_at: now,
            is_editor: false,
            closed: false,
        })
    }

    /// Looks at the file and the process once. Every save is reported, but the next
    /// one only after `taken_over` or `refused`. An error is about one save: the session
    /// goes on, and the person can save again. Only `Start` ends it, when the system
    /// turns out to have no program for the file, and `GivenUp`. `Finished` follows them.
    pub fn poll(&mut self) -> Result<Status, Error> {
        self.poll_at(Instant::now())
    }

    /// The app has stored what `poll` reported last. Until then that save counts as
    /// a change that must not be removed.
    pub fn taken_over(&mut self) {
        if let Some(digest) = self.waiting.take() {
            self.known.push(digest);
            // If this fails and the app dies, the file is kept without need.
            let _ = add_to_record(&self.folder, &digest);
        }
    }

    /// The app could not store what `poll` reported last. The file keeps it, and the
    /// next save is reported as usual. Returns what to tell the person.
    #[must_use]
    pub fn refused(&mut self) -> Error {
        self.waiting = None;
        Error::NotStored(self.file.clone())
    }

    /// The person is done. Keep polling until `Finished`, so that a save from just
    /// now still counts.
    pub fn finish(&mut self) {
        self.let_go();
        self.closed = true;
    }

    /// Ends the session and removes the file whatever it holds, for a clip that was
    /// deleted for good. Returns the files that stay, which are those the person
    /// saved under another name.
    pub fn discard(mut self) -> Vec<PathBuf> {
        self.mark_discarded();
        self.remove_files()
    }

    fn poll_at(&mut self, now: Instant) -> Result<Status, Error> {
        // Asked first, so that everything a process wrote before it ended is seen.
        let running = self.process.as_mut().map_or(Ok(false), Process::running);
        let stamp = Stamp::of(&self.file);
        self.judge_process(matches!(running, Ok(true)), stamp, now);
        if let Err(e) = running
            && !self.closed
        {
            self.closed = true;
            return Err(Error::Start(e));
        }

        if stamp != self.seen {
            self.seen = stamp;
            self.since = now;
            return Ok(Status::Unchanged);
        }
        let quiet = now.duration_since(self.since);
        let settle = match stamp {
            Some(stamp) if stamp.len > 0 => SETTLE,
            _ => GAP,
        };
        if self.waiting.is_some() || quiet < settle {
            return Ok(Status::Unchanged);
        }
        let over = self.closed || quiet >= IDLE_LIMIT;

        if stamp.is_some() && stamp != self.read {
            match read_file(&self.file, self.max_bytes) {
                Ok(bytes) if Stamp::of(&self.file) == stamp => {
                    self.read = stamp;
                    let bytes = bytes.ok_or_else(|| Error::TooLarge(self.file.clone()))?;
                    if let Some(new) = self.judge_content(bytes)? {
                        return Ok(Status::Saved(new));
                    }
                }
                // Locked by the editor. That can last as long as it is open.
                Err(_) if over && quiet >= GAP => {}
                _ => return Ok(Status::Unchanged),
            }
        }
        if !over {
            return Ok(Status::Unchanged);
        }
        if !self.closed {
            self.closed = true;
            return Err(Error::GivenUp);
        }
        Ok(Status::Finished(self.remove_files()))
    }

    /// The record finishes the job at the next start if the file is in use now.
    fn mark_discarded(&mut self) {
        self.known.push(DISCARDED);
        let _ = add_to_record(&self.folder, &DISCARDED);
    }

    fn let_go(&mut self) {
        if let Some(process) = self.process.take() {
            process.let_go();
        }
    }

    fn remove_files(&self) -> Vec<PathBuf> {
        let kept = remove_session(&self.folder, &self.known, self.max_bytes);
        if let Some(editing) = self.folder.parent() {
            remove_empty(editing);
        }
        kept
    }

    fn judge_process(&mut self, running: bool, stamp: Option<Stamp>, now: Instant) {
        if self.process.is_none() {
            return;
        }
        if running {
            self.alive_at = now;
        }
        let changed = stamp.is_some() && stamp != self.first;
        let just_now = now.duration_since(self.alive_at) <= LAST_LOOK;
        let ran_long = self.alive_at.duration_since(self.opened) >= LONG_RUN;
        self.is_editor |= changed && just_now || ran_long;
        if !running {
            self.process = None;
            self.closed = self.is_editor;
        }
    }

    fn judge_content(&mut self, bytes: Vec<u8>) -> Result<Option<Vec<u8>>, Error> {
        let digest = digest(&bytes);
        if self.known.last() == Some(&digest) {
            return Ok(None);
        }
        if !is_valid(self.kind, &bytes) {
            let path = self.file.clone();
            return Err(match self.kind {
                Kind::Image => Error::NotPng(path),
                _ => Error::NotUtf8(path),
            });
        }
        self.waiting = Some(digest);
        Ok(Some(match (self.bom, bytes.strip_prefix(BOM)) {
            (false, Some(text)) => text.to_vec(),
            (true, None) => [BOM, &bytes].concat(),
            _ => bytes,
        }))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.remove_files();
        self.let_go();
    }
}

impl Stamp {
    fn of(file: &Path) -> Option<Stamp> {
        // Reading a pipe would block, and a folder is not a save.
        let meta = fs::metadata(file).ok().filter(fs::Metadata::is_file)?;
        Some(Stamp {
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

/// A byte order mark makes no difference, since editors add and drop it unasked.
fn digest(bytes: &[u8]) -> Digest {
    blake3::hash(bytes.strip_prefix(BOM).unwrap_or(bytes)).into()
}

fn is_valid(kind: Kind, bytes: &[u8]) -> bool {
    match kind {
        Kind::Text => std::str::from_utf8(bytes).is_ok(),
        Kind::Image => is_whole_png(bytes),
        Kind::Files | Kind::Other => false,
    }
}

fn is_whole_png(bytes: &[u8]) -> bool {
    let Some(mut rest) = bytes.get(8..).filter(|_| is_png(bytes)) else {
        return false;
    };
    while let Some((len, chunk)) = rest.split_first_chunk() {
        // The length leaves out the name and the checksum, four bytes each.
        let end = u32::from_be_bytes(*len) as usize + 8;
        let Some((chunk, next)) = chunk.split_at_checked(end) else {
            return false;
        };
        if chunk.starts_with(b"IEND") {
            return true;
        }
        rest = next;
    }
    false
}

fn private_folder(dir: &Path) -> io::Result<PathBuf> {
    let folder = std::path::absolute(dir)?.join(FOLDER);
    fs::create_dir_all(&folder)?;
    make_private(&folder)?;
    Ok(folder)
}

/// Removes the folder of all sessions, and then the one that holds it, if nothing
/// is left in them.
fn remove_empty(editing: &Path) {
    for folder in editing.ancestors().take(2) {
        // Windows removes a link even when the folder behind it is full.
        if fs::symlink_metadata(folder).is_ok_and(|meta| meta.is_dir()) {
            let _ = fs::remove_dir(folder);
        }
    }
}

/// `None` when the file is larger than the app takes.
fn read_file(path: &Path, max_bytes: u64) -> io::Result<Option<Vec<u8>>> {
    let file = fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len > max_bytes {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(len as usize);
    // It may have grown since, and a part must not pass for the whole.
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= max_bytes).then_some(bytes))
}

/// The record lies beside the session's folder and tells the next start which
/// content the app already has.
fn add_to_record(folder: &Path, digest: &Digest) -> io::Result<()> {
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(folder.with_extension(RECORD))?
        .write_all(digest)
}

fn read_record(folder: &Path) -> Vec<Digest> {
    let bytes = fs::read(folder.with_extension(RECORD)).unwrap_or_default();
    bytes.as_chunks().0.to_vec()
}

fn remove_stray_record(folder: &Path) {
    if !folder.exists() {
        let _ = fs::remove_file(folder.with_extension(RECORD));
    }
}

fn remove_session(folder: &Path, known: &[Digest], max_bytes: u64) -> Vec<PathBuf> {
    let mut kept = Vec::new();
    remove_known(folder, true, known, max_bytes, &mut kept);
    remove_stray_record(folder);
    kept
}

/// Editors put backups beside the file, and people save under a new name there. The
/// content tells them apart: what the app already has may go.
fn remove_known(
    folder: &Path,
    is_session: bool,
    known: &[Digest],
    max_bytes: u64,
    kept: &mut Vec<PathBuf>,
) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => remove_known(&path, false, known, max_bytes, kept),
            Ok(kind) if kind.is_file() && has_changes(&path, is_session, known, max_bytes) => {
                kept.push(path);
            }
            Err(_) => kept.push(path),
            Ok(_) => {
                let _ = fs::remove_file(&path);
            }
        }
    }
    let _ = fs::remove_dir(folder);
}

fn has_changes(path: &Path, in_session: bool, known: &[Digest], max_bytes: u64) -> bool {
    let name = path.file_name().unwrap_or_default();
    // The person may have used the same name in a folder of their own.
    let is_clip = in_session && (name == TEXT_FILE || name == IMAGE_FILE);
    // Finder leaves a .DS_Store in every folder it shows.
    if name == ".DS_Store" || is_clip && known.last() == Some(&DISCARDED) {
        return false;
    }
    let Ok(Some(bytes)) = read_file(path, max_bytes) else {
        return true;
    };
    let digest = digest(&bytes);
    if is_clip {
        // Going back to an older version is a change too.
        known.last() != Some(&digest)
    } else {
        !known.contains(&digest)
    }
}

#[cfg(unix)]
mod system {
    use std::io;
    use std::path::Path;
    use std::process::{Child, Command};
    use std::sync::Mutex;

    pub struct Process {
        pub child: Child,
        /// It only hands the file to the system and is not the editor.
        pub opener: bool,
    }

    impl From<Child> for Process {
        fn from(child: Child) -> Process {
            Process {
                child,
                opener: false,
            }
        }
    }

    impl Process {
        /// An error means that the system could not open the file.
        pub fn running(&mut self) -> io::Result<bool> {
            match self.child.try_wait() {
                Ok(None) => Ok(true),
                Ok(Some(status)) if self.opener && !status.success() => Err(io::Error::other(
                    format!("the system could not open the file ({status})"),
                )),
                _ => Ok(false),
            }
        }

        pub fn let_go(mut self) {
            reap();
            if self.opener {
                // It only waits for the app, which goes on without it.
                let _ = self.child.kill();
                let _ = self.child.wait();
            } else if let Ok(mut left) = LEFT.lock() {
                left.push(self.child);
            }
        }
    }

    /// Editors that still ran when their session ended. The system keeps a process
    /// that has ended in its list until somebody asks for its status.
    static LEFT: Mutex<Vec<Child>> = Mutex::new(Vec::new());

    pub fn reap() {
        if let Ok(mut left) = LEFT.lock() {
            left.retain_mut(|child| matches!(child.try_wait(), Ok(None)));
        }
    }

    pub fn start(file: &Path, program: Option<&Path>) -> io::Result<Option<Process>> {
        reap();
        let (mut command, opener) = editor(program);
        let child = command.arg(file).spawn()?;
        Ok(Some(Process { child, opener }))
    }

    #[cfg(target_os = "macos")]
    fn editor(program: Option<&Path>) -> (Command, bool) {
        let is_bundle = |p: &Path| p.extension().is_some_and(|e| e == "app");
        if let Some(program) = program.filter(|p| !is_bundle(p)) {
            return (Command::new(program), false);
        }
        // With -W it ends when the app does.
        let mut open = Command::new("/usr/bin/open");
        open.arg("-W");
        if let Some(app) = program {
            open.arg("-a").arg(app);
        }
        (open, true)
    }

    #[cfg(not(target_os = "macos"))]
    fn editor(program: Option<&Path>) -> (Command, bool) {
        let command = Command::new(program.unwrap_or(Path::new("xdg-open")));
        (command, program.is_none())
    }
}

#[cfg(windows)]
mod system {
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::process::{Child, Command};
    use windows::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::WaitForSingleObject;
    use windows::Win32::UI::Shell::{
        SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
        ShellExecuteExW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::PCWSTR;

    pub struct Process(OwnedHandle);

    impl From<Child> for Process {
        fn from(child: Child) -> Process {
            Process(child.into())
        }
    }

    impl Process {
        pub fn running(&mut self) -> io::Result<bool> {
            // SAFETY: we own the handle.
            let state = unsafe { WaitForSingleObject(HANDLE(self.0.as_raw_handle()), 0) };
            Ok(state == WAIT_TIMEOUT)
        }

        pub fn let_go(self) {}

        #[cfg(test)]
        pub fn id(&self) -> u32 {
            use windows::Win32::System::Threading::GetProcessId;
            // SAFETY: we own the handle.
            unsafe { GetProcessId(HANDLE(self.0.as_raw_handle())) }
        }
    }

    pub fn start(file: &Path, program: Option<&Path>) -> io::Result<Option<Process>> {
        let Some(program) = program else {
            return start_default(file);
        };
        // The full path is without the dots and spaces that Windows ignores at the end.
        let full = std::path::absolute(program)?;
        let is = |e: &str| full.extension().is_some_and(|x| x.eq_ignore_ascii_case(e));
        if is("bat") || is("cmd") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a batch file runs in a command shell",
            ));
        }
        Ok(Some(Command::new(program).arg(file).spawn()?.into()))
    }

    fn start_default(file: &Path) -> io::Result<Option<Process>> {
        let file = wide(file.as_os_str());
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpFile: PCWSTR(file.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        // SAFETY: the path outlives the call, and a process handle is ours to close.
        unsafe {
            ShellExecuteExW(&mut info)?;
            let started = !info.hProcess.is_invalid();
            Ok(started.then(|| Process(OwnedHandle::from_raw_handle(info.hProcess.0))))
        }
    }

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain(std::iter::once(0)).collect()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::{Child, Command};
    use tempfile::TempDir;

    const MOMENT: Duration = Duration::from_millis(100);

    /// The runners of GitHub have administrator rights on Windows.
    fn open(
        dir: &Path,
        bytes: &[u8],
        kind: Kind,
        program: Option<&Path>,
        max_bytes: u64,
    ) -> Result<Session, Error> {
        open_as(false, dir, bytes, kind, program, max_bytes)
    }

    #[test]
    fn an_administrator_copy_starts_no_editor() {
        let dir = tempfile::tempdir().unwrap();
        for program in [None, Some(Path::new("no such editor"))] {
            let result = open_as(true, dir.path(), b"one", Kind::Text, program, LIMIT);
            let error = result.err().unwrap();
            assert!(matches!(error, Error::Elevated));
            let sentence = error.sentence(&Lang::new("en", &[]));
            assert!(sentence.contains("administrator"), "{sentence}");
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
    const SECOND: Duration = Duration::from_secs(1);
    const LIMIT: u64 = 1000;

    /// One open session with a clock that the test moves by hand.
    struct Desk {
        dir: TempDir,
        now: Instant,
        session: Session,
    }

    impl Desk {
        fn new(bytes: &[u8], kind: Kind) -> Desk {
            let dir = tempfile::tempdir().unwrap();
            let session = Session::prepare(dir.path(), bytes, kind, LIMIT).unwrap();
            let now = Instant::now();
            Desk { dir, now, session }
        }

        fn text(text: &str) -> Desk {
            Desk::new(text.as_bytes(), Kind::Text)
        }

        fn running(text: &str) -> Desk {
            let mut desk = Desk::text(text);
            desk.session.process = Some(sleeper().into());
            desk
        }

        fn save(&self, bytes: impl AsRef<[u8]>) {
            fs::write(&self.session.file, bytes).unwrap();
        }

        fn after(&mut self, wait: Duration) -> Result<Status, Error> {
            self.now += wait;
            self.session.poll_at(self.now)
        }

        fn quiet(&mut self, wait: Duration) {
            assert_eq!(self.after(wait).unwrap(), Status::Unchanged);
        }

        /// Polls until the file has settled and gives back what that poll said.
        fn settled(&mut self) -> Result<Status, Error> {
            self.quiet(MOMENT);
            self.after(SECOND)
        }

        fn takes(&mut self, bytes: impl AsRef<[u8]>) {
            assert_eq!(
                self.settled().unwrap(),
                Status::Saved(bytes.as_ref().to_vec())
            );
            self.session.taken_over();
        }

        fn end_process(&mut self) {
            stop(self.session.process.as_mut().unwrap());
        }

        fn left_nothing(&self) -> bool {
            !self.dir.path().exists()
        }
    }

    fn sleeper() -> Child {
        let (program, args) = if cfg!(windows) {
            ("ping", ["-n", "60", "127.0.0.1"].as_slice())
        } else {
            ("sleep", ["60"].as_slice())
        };
        let quiet = std::process::Stdio::null();
        Command::new(program)
            .args(args)
            .stdout(quiet)
            .spawn()
            .unwrap()
    }

    fn png(body: &[u8]) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        for (kind, data) in [(b"IDAT", body), (b"IEND", b"".as_slice())] {
            out.extend((data.len() as u32).to_be_bytes());
            out.extend(kind);
            out.extend(data);
            out.extend([0; 4]);
        }
        out
    }

    fn finished(status: Result<Status, Error>) -> Vec<PathBuf> {
        match status {
            Ok(Status::Finished(kept)) => kept,
            other => panic!("not finished: {other:?}"),
        }
    }

    #[test]
    fn a_file_nobody_saved_is_unchanged() {
        let mut desk = Desk::text("one");
        assert!(desk.session.file.ends_with("clip.txt"));
        assert_eq!(fs::read(&desk.session.file).unwrap(), b"one");
        for _ in 0..5 {
            desk.quiet(SECOND);
        }
        desk.save("one");
        desk.quiet(MOMENT);
        desk.quiet(SECOND);
    }

    #[test]
    fn every_save_in_place_is_reported_once() {
        let mut desk = Desk::text("one");
        for text in ["one two", "one two three", "one"] {
            desk.save(text);
            desk.takes(text);
            desk.quiet(SECOND);
        }
    }

    #[test]
    fn a_save_of_the_same_size_is_seen_by_its_time() {
        let mut desk = Desk::text("one");
        desk.save("two");
        let file = fs::File::options().write(true).open(&desk.session.file);
        let later = SystemTime::now() + Duration::from_secs(5);
        file.unwrap().set_modified(later).unwrap();
        desk.takes("two");
    }

    #[test]
    fn a_file_that_still_grows_is_not_reported() {
        let mut desk = Desk::text("one");
        desk.save("first half");
        desk.quiet(MOMENT);
        desk.quiet(MOMENT);
        desk.save("first half and second half");
        desk.quiet(SECOND);
        desk.quiet(MOMENT);
        assert_eq!(
            desk.after(SETTLE).unwrap(),
            Status::Saved(b"first half and second half".to_vec())
        );
    }

    #[test]
    fn a_save_by_renaming_is_reported_after_the_gap() {
        let mut desk = Desk::running("one");
        let new = desk.session.folder.join("new.tmp");
        fs::write(&new, "one two").unwrap();
        fs::remove_file(&desk.session.file).unwrap();
        for _ in 0..10 {
            desk.quiet(SECOND);
        }
        fs::rename(&new, &desk.session.file).unwrap();
        desk.takes("one two");
        desk.end_process();
        assert!(finished(desk.after(SECOND)).is_empty());
    }

    #[test]
    fn an_empty_moment_is_not_a_save() {
        let mut desk = Desk::text("one");
        desk.save("");
        desk.quiet(MOMENT);
        desk.quiet(SECOND);
        desk.save("one two");
        desk.takes("one two");
    }

    #[test]
    fn text_that_stays_empty_was_cleared_on_purpose() {
        let mut desk = Desk::text("one");
        desk.save("");
        desk.quiet(MOMENT);
        assert_eq!(desk.after(GAP).unwrap(), Status::Saved(Vec::new()));
    }

    #[test]
    fn the_next_save_waits_until_the_last_one_is_taken_over() {
        let mut desk = Desk::text("one");
        desk.save("one two");
        assert_eq!(desk.settled().unwrap(), Status::Saved(b"one two".to_vec()));
        desk.save("one two three");
        desk.quiet(MOMENT);
        desk.quiet(SECOND);
        desk.session.taken_over();
        assert_eq!(
            desk.after(MOMENT).unwrap(),
            Status::Saved(b"one two three".to_vec())
        );
    }

    #[test]
    fn a_refused_save_stays_and_later_ones_still_count() {
        let mut desk = Desk::text("one");
        let file = desk.session.file.clone();
        desk.save("too long");
        assert!(matches!(desk.settled(), Ok(Status::Saved(_))));
        assert!(matches!(desk.session.refused(), Error::NotStored(path) if path == file));
        desk.quiet(SECOND);
        desk.save("short");
        desk.takes("short");
        desk.save("too long again");
        assert!(matches!(desk.settled(), Ok(Status::Saved(_))));
        let _ = desk.session.refused();
        desk.session.finish();
        assert_eq!(finished(desk.after(MOMENT)), [file.as_path()]);
        assert_eq!(fs::read(&file).unwrap(), b"too long again");
    }

    #[test]
    fn line_breaks_and_characters_come_back_as_saved() {
        let text = "a\r\nb\nc\rd\u{2028}\u{1f600}e\u{301}\n\n";
        let mut desk = Desk::text(text);
        assert_eq!(fs::read(&desk.session.file).unwrap(), text.as_bytes());
        let edited = format!("{text}\r\nmore\n");
        desk.save(&edited);
        desk.takes(&edited);
    }

    #[test]
    fn a_byte_order_mark_from_the_editor_is_removed() {
        let mut desk = Desk::text("one");
        desk.save("\u{feff}one");
        desk.quiet(MOMENT);
        desk.quiet(SECOND);
        desk.save("\u{feff}one two");
        desk.takes("one two");
    }

    #[test]
    fn a_byte_order_mark_that_was_there_stays() {
        let mut desk = Desk::text("\u{feff}one");
        desk.save("\u{feff}one two");
        desk.takes("\u{feff}one two");
        desk.save("one two three");
        desk.takes("\u{feff}one two three");
    }

    #[test]
    fn text_that_is_not_utf8_is_kept_and_named() {
        let mut desk = Desk::running("one");
        let file = desk.session.file.clone();
        desk.save(b"caf\xe9 au lait");
        let error = desk.settled().unwrap_err();
        assert!(matches!(&error, Error::NotUtf8(path) if *path == file));
        for code in ["en", "de"] {
            let sentence = error.sentence(&Lang::new(code, &[]));
            assert!(sentence.ends_with(&format!(": {}", file.display())));
        }
        desk.quiet(SECOND);

        desk.end_process();
        assert_eq!(finished(desk.after(SECOND)), [file.as_path()]);
        drop(desk.session);
        assert_eq!(fs::read(&file).unwrap(), b"caf\xe9 au lait");
        assert_eq!(sweep(desk.dir.path(), LIMIT).unwrap(), [file]);
    }

    #[test]
    fn a_person_reads_the_path_in_their_language_and_a_log_never_has_it() {
        let path = || PathBuf::from("/home/ada/secret/clip.txt");
        let (en, de) = (Lang::new("en", &[]), Lang::new("de", &[]));
        for (error, english, german) in [
            (
                Error::NotUtf8(path()),
                "not UTF-8 text",
                "kein Text in UTF-8",
            ),
            (Error::NotPng(path()), "not a PNG image", "kein PNG-Bild"),
            (Error::TooLarge(path()), "larger than", "größer als"),
            (
                Error::NotStored(path()),
                "could not be stored",
                "nicht übernommen",
            ),
        ] {
            for (lang, words) in [(&en, english), (&de, german)] {
                let sentence = error.sentence(lang);
                assert!(sentence.contains(words), "{sentence}");
                assert!(sentence.contains("/home/ada/secret/clip.txt"), "{sentence}");
            }
            for logged in [error.to_string(), format!("{error:?}")] {
                assert!(!logged.contains("ada"), "{logged}");
            }
        }
    }

    #[test]
    fn the_files_are_never_in_app_data() {
        let [apps, home] = ["/home/ada/AppData/Roaming", "/home/ada"].map(PathBuf::from);
        let folder =
            |data: &str| folder_beside(Path::new(data), Some(apps.clone()), Some(home.clone()));
        assert_eq!(
            folder("/home/ada/AppData/Roaming/Hoardling"),
            Path::new("/home/ada/.hoardling")
        );
        let portable = "/stick/Hoardling/data";
        assert_eq!(folder(portable), Path::new(portable));
        let elsewhere = Path::new("/home/ada/.local/share/hoardling");
        assert_eq!(folder_beside(elsewhere, None, None), elsewhere);
    }

    #[test]
    fn files_that_stay_are_named() {
        let (en, de) = (Lang::new("en", &[]), Lang::new("de", &[]));
        assert_eq!(left_sentence(&[], &en), None);
        let files = ["/tmp/a/clip.txt", "/tmp/b/clip.png"].map(PathBuf::from);
        assert_eq!(
            left_sentence(&files[..1], &en).unwrap(),
            "A file from editing in another program holds changes that the clip does not have, so it was not deleted. It is here: /tmp/a/clip.txt"
        );
        assert_eq!(
            left_sentence(&files, &de).unwrap(),
            "2 Dateien vom Bearbeiten in einem anderen Programm enthalten Änderungen, die den Clips fehlen, und wurden deshalb nicht gelöscht. Sie liegen hier: /tmp/a/clip.txt, /tmp/b/clip.png"
        );
    }

    #[test]
    fn a_clip_that_cannot_be_opened_is_told_why() {
        use io::ErrorKind::{InvalidInput, NotFound, PermissionDenied, StorageFull, Unsupported};
        let (en, de) = (Lang::new("en", &[]), Lang::new("de", &[]));
        for (error, english, german) in [
            (Error::Unsupported, "Only text and", "nur Text und"),
            (
                Error::Folder(StorageFull.into()),
                "disk is full",
                "Datenträger ist voll",
            ),
            (
                Error::Folder(Unsupported.into()),
                "other accounts",
                "anderen Konten",
            ),
            (
                Error::Folder(PermissionDenied.into()),
                "not be written",
                "nicht in eine Datei",
            ),
            (
                Error::Start(InvalidInput.into()),
                "batch file",
                "Batchdatei",
            ),
            (
                Error::Start(NotFound.into()),
                "Choose a program",
                "ein Programm aus",
            ),
        ] {
            assert!(error.sentence(&en).contains(english), "{error}");
            assert!(error.sentence(&de).contains(german), "{error}");
        }
        // They name a setting, which must still be called that.
        let setting = crate::help::entry("outside-editor").unwrap();
        for kind in [InvalidInput, NotFound] {
            let error = Error::Start(kind.into());
            assert!(
                error
                    .sentence(&en)
                    .contains(&format!("“{}”", en.label(setting)))
            );
            assert!(
                error
                    .sentence(&de)
                    .contains(&format!("„{}“", de.label(setting)))
            );
        }
    }

    #[test]
    fn a_bad_save_can_be_followed_by_a_good_one() {
        let mut desk = Desk::text("one");
        desk.save(b"caf\xe9");
        assert!(desk.settled().is_err());
        desk.save("café");
        desk.takes("café");
        drop(desk.session);
        assert!(sweep(desk.dir.path(), LIMIT).unwrap().is_empty());
    }

    #[test]
    fn an_image_is_reported_when_it_is_a_whole_png() {
        let mut desk = Desk::new(&png(b"red"), Kind::Image);
        assert!(desk.session.file.ends_with("clip.png"));
        let new = png(b"green and blue");
        desk.save(&new[..new.len() - 6]);
        assert!(matches!(desk.settled(), Err(Error::NotPng(_))));
        desk.save(&new);
        desk.takes(&new);
        desk.save(b"\xff\xd8\xff\xe0 this is a jpeg");
        assert!(matches!(desk.settled(), Err(Error::NotPng(_))));
    }

    #[test]
    fn a_save_over_the_limit_is_kept_and_named() {
        let mut desk = Desk::text("one");
        let file = desk.session.file.clone();
        let most = "x".repeat(LIMIT as usize);
        desk.save(&most);
        desk.takes(&most);
        desk.save(most.clone() + "x");
        assert!(matches!(desk.settled(), Err(Error::TooLarge(path)) if path == file));
        desk.quiet(SECOND);
        desk.save("short");
        desk.takes("short");
        desk.save(most + "x");
        assert!(desk.settled().is_err());
        desk.session.finish();
        assert_eq!(finished(desk.after(MOMENT)), [file.as_path()]);
    }

    #[test]
    fn a_clip_over_the_limit_is_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let result = Session::prepare(dir.path(), b"four", Kind::Text, 3);
        assert!(matches!(result, Err(Error::Unsupported)));
        assert!(Session::prepare(dir.path(), b"four", Kind::Text, 4).is_ok());
    }

    #[test]
    fn the_next_start_keeps_a_file_over_the_limit() {
        let desk = Desk::text("four");
        let file = desk.session.file.clone();
        std::mem::forget(desk.session);
        assert_eq!(sweep(desk.dir.path(), 3).unwrap(), [file.as_path()]);
        assert!(sweep(desk.dir.path(), 4).unwrap().is_empty());
    }

    #[test]
    fn only_a_real_file_counts_as_the_clip() {
        let mut desk = Desk::text("one");
        let file = desk.session.file.clone();
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert!(Stamp::of(&file).is_none());
        #[cfg(unix)]
        {
            fs::remove_dir(&file).unwrap();
            let made = Command::new("mkfifo").arg(&file).status();
            assert!(made.unwrap().success());
            // Reading it would wait for somebody who writes.
            assert!(Stamp::of(&file).is_none());
        }
        desk.session.finish();
        desk.quiet(MOMENT);
        assert!(finished(desk.after(GAP)).is_empty());
        assert!(desk.left_nothing());
    }

    #[test]
    fn other_kinds_and_broken_content_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        for (bytes, kind) in [
            (b"file:///a".as_slice(), Kind::Files),
            (b"x", Kind::Other),
            (b"not a png", Kind::Image),
            (b"\xff\xfe", Kind::Text),
        ] {
            let result = open(dir.path(), bytes, kind, None, LIMIT);
            assert!(matches!(result, Err(Error::Unsupported)));
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_process_that_ends_at_once_does_not_end_the_session() {
        let mut desk = Desk::running("one");
        desk.end_process();
        desk.quiet(SECOND);
        desk.quiet(LONG_RUN * 10);
        desk.save("one two");
        desk.takes("one two");
        desk.quiet(LONG_RUN * 10);
        desk.session.finish();
        assert!(finished(desk.after(MOMENT)).is_empty());
        assert!(desk.left_nothing());
    }

    #[test]
    fn a_change_long_after_the_last_look_does_not_prove_an_editor() {
        let mut desk = Desk::running("one");
        desk.quiet(SECOND);
        desk.end_process();
        desk.save("one two");
        desk.quiet(SECOND * 10);
        assert!(matches!(desk.after(SECOND), Ok(Status::Saved(_))));
        desk.session.taken_over();
        desk.quiet(SECOND * 10);
    }

    #[test]
    fn a_process_that_saved_and_ended_ends_the_session() {
        let mut desk = Desk::running("one");
        desk.save("one two");
        desk.takes("one two");
        desk.quiet(SECOND);
        desk.end_process();
        assert!(finished(desk.after(SECOND)).is_empty());
        assert!(desk.left_nothing());
    }

    #[test]
    fn a_save_on_closing_is_reported_before_the_end() {
        let mut desk = Desk::running("one");
        desk.quiet(SECOND);
        desk.save("one two");
        desk.end_process();
        assert_eq!(desk.settled().unwrap(), Status::Saved(b"one two".to_vec()));
        desk.quiet(SECOND);
        assert!(desk.session.file.exists());
        desk.session.taken_over();
        assert!(finished(desk.after(MOMENT)).is_empty());
        assert!(desk.left_nothing());
    }

    #[test]
    fn a_process_that_ran_long_ends_the_session_without_a_save() {
        let mut desk = Desk::running("one");
        desk.quiet(SECOND);
        desk.quiet(LONG_RUN);
        desk.end_process();
        assert!(finished(desk.after(SECOND)).is_empty());
    }

    #[test]
    fn a_session_ends_after_a_day_of_quiet_and_says_so() {
        for runs in [false, true] {
            let mut desk = if runs {
                Desk::running("one")
            } else {
                Desk::text("one")
            };
            desk.quiet(IDLE_LIMIT - SECOND);
            desk.save("one two");
            desk.takes("one two");
            desk.quiet(IDLE_LIMIT - SECOND * 2);
            assert!(matches!(desk.after(SECOND * 2), Err(Error::GivenUp)));
            assert!(finished(desk.after(SECOND)).is_empty());
            assert!(desk.left_nothing());
            if runs {
                desk.end_process();
            }
        }
    }

    #[test]
    fn a_dropped_session_leaves_nothing_behind() {
        let desk = Desk::text("one");
        assert!(desk.session.file.exists());
        let Desk { dir, session, .. } = desk;
        drop(session);
        assert!(!dir.path().exists());
    }

    #[test]
    fn a_discarded_session_removes_its_file_whatever_it_holds() {
        for (content, reported) in [("one", false), ("secret", false), ("secret", true)] {
            let mut desk = Desk::running("one");
            desk.save(content);
            if reported {
                assert!(matches!(desk.settled(), Ok(Status::Saved(_))));
            }
            desk.end_process();
            assert!(desk.session.discard().is_empty());
            assert!(!desk.dir.path().exists());
        }
    }

    #[test]
    fn discarding_keeps_what_was_saved_under_another_name() {
        let desk = Desk::text("one");
        let file = desk.session.file.clone();
        let other = desk.session.folder.join("shopping list.txt");
        fs::write(&other, "milk").unwrap();
        desk.save("secret");
        assert_eq!(desk.session.discard(), [other.as_path()]);
        assert!(other.exists() && !file.exists());
    }

    #[test]
    fn discarding_keeps_the_same_name_in_a_folder_of_the_person() {
        let desk = Desk::text("one");
        let own = desk.session.folder.join("mine");
        fs::create_dir(&own).unwrap();
        let other = own.join(TEXT_FILE);
        fs::write(&other, "milk").unwrap();
        assert_eq!(desk.session.discard(), [other.as_path()]);
        assert!(other.exists());
    }

    #[test]
    fn the_next_start_ends_what_discarding_could_not() {
        let mut desk = Desk::text("one");
        desk.save("secret");
        desk.session.mark_discarded();
        std::mem::forget(desk.session);
        assert!(sweep(desk.dir.path(), LIMIT).unwrap().is_empty());
        assert!(!desk.dir.path().exists());
    }

    #[test]
    fn a_save_that_was_not_taken_over_outlives_the_session() {
        for reported in [false, true] {
            let mut desk = Desk::text("one");
            let file = desk.session.file.clone();
            desk.save("one two");
            if reported {
                assert!(matches!(desk.settled(), Ok(Status::Saved(_))));
            }
            drop(desk.session);
            assert_eq!(fs::read(&file).unwrap(), b"one two");
        }
    }

    #[test]
    fn the_next_start_removes_what_holds_no_changes() {
        let mut desk = Desk::text("one");
        desk.save("one two");
        desk.takes("one two");
        std::mem::forget(desk.session);
        assert!(sweep(desk.dir.path(), LIMIT).unwrap().is_empty());
        assert!(!desk.dir.path().exists());
    }

    #[test]
    fn the_next_start_keeps_and_names_changes() {
        let mut desk = Desk::text("one");
        let file = desk.session.file.clone();
        desk.save("one two");
        desk.takes("one two");
        // Going back to the first text is a change as well.
        desk.save("one");
        std::mem::forget(desk.session);
        for _ in 0..2 {
            assert_eq!(sweep(desk.dir.path(), LIMIT).unwrap(), [file.as_path()]);
            assert_eq!(fs::read(&file).unwrap(), b"one");
        }
    }

    #[test]
    fn a_folder_we_know_nothing_about_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        assert!(sweep(dir.path(), LIMIT).unwrap().is_empty());
        let folder = dir.path().join(FOLDER).join("made-again-by-an-editor");
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("clip.txt");
        fs::write(&file, "late").unwrap();
        assert_eq!(sweep(dir.path(), LIMIT).unwrap(), [file]);
    }

    pub(crate) fn link(target: &Path, at: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, at).unwrap();
        #[cfg(windows)]
        {
            let start = ["/C", "mklink", "/J"].map(std::ffi::OsStr::new);
            let paths = [at.as_os_str(), target.as_os_str()];
            output("cmd", &[start.as_slice(), &paths].concat());
        }
    }

    #[test]
    fn only_folders_that_are_empty_are_removed() {
        let desk = Desk::text("one");
        let other = desk.dir.path().join("settings.toml");
        fs::write(&other, "x").unwrap();
        let second = Session::prepare(desk.dir.path(), b"two", Kind::Text, LIMIT).unwrap();
        drop(desk.session);
        assert!(second.file.exists());
        drop(second);
        assert!(!desk.dir.path().join(FOLDER).exists());
        assert!(other.exists());
    }

    #[test]
    fn a_link_to_the_folder_is_not_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (real, at) = (dir.path().join("real"), dir.path().join("link"));
        fs::create_dir(&real).unwrap();
        link(&real, &at);
        drop(Session::prepare(&at, b"one", Kind::Text, LIMIT).unwrap());
        assert!(!real.join(FOLDER).exists());
        assert!(real.exists() && fs::symlink_metadata(&at).is_ok());
    }

    #[test]
    fn the_next_start_does_not_follow_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let (record, empty) = (other.path().join("a.known"), other.path().join("b"));
        fs::write(&record, "x").unwrap();
        fs::create_dir(&empty).unwrap();
        link(other.path(), &dir.path().join(FOLDER));
        assert!(sweep(dir.path(), LIMIT).unwrap().is_empty());
        assert!(record.exists() && empty.exists());
    }

    #[test]
    fn copies_by_the_editor_go_and_new_files_stay() {
        let mut desk = Desk::text("one");
        let backup = desk.session.folder.join("clip.txt~");
        let other = desk.session.folder.join("shopping list.txt");
        fs::write(&backup, "one").unwrap();
        fs::write(&other, "milk").unwrap();
        desk.save("one two");
        desk.takes("one two");
        desk.session.finish();
        assert_eq!(finished(desk.after(MOMENT)), [other.as_path()]);
        assert!(other.exists() && !backup.exists());
        assert!(!desk.session.file.exists());
    }

    #[test]
    fn an_editor_that_does_not_start_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("no such editor");
        let result = open(dir.path(), b"one", Kind::Text, Some(&program), LIMIT);
        assert!(matches!(result, Err(Error::Start(_))));
        assert!(!dir.path().exists());
    }

    #[cfg(unix)]
    fn stop(process: &mut Process) {
        process.child.kill().unwrap();
        process.child.wait().unwrap();
    }

    #[cfg(unix)]
    fn failed(opener: bool) -> Process {
        let mut child = Command::new("false").spawn().unwrap();
        child.wait().unwrap();
        Process { child, opener }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_the_system_cannot_open_is_reported() {
        let mut desk = Desk::text("one");
        desk.session.process = Some(failed(true));
        assert!(matches!(desk.after(SECOND), Err(Error::Start(_))));
        assert!(finished(desk.after(SECOND)).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn the_status_of_an_editor_says_nothing() {
        let mut desk = Desk::text("one");
        desk.session.process = Some(failed(false));
        desk.quiet(SECOND);
        desk.quiet(SECOND);

        let mut desk = Desk::running("one");
        desk.session.process.as_mut().unwrap().opener = true;
        desk.save("one two");
        desk.takes("one two");
        desk.end_process();
        assert!(finished(desk.after(SECOND)).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_outlives_its_session_is_cleared_away() {
        let kill = |signal: &str, id: u32| {
            let mut kill = Command::new("kill");
            kill.args([signal, &id.to_string()]);
            kill.stderr(std::process::Stdio::null());
            kill.status().unwrap().success()
        };
        let let_go = |opener| {
            let mut desk = Desk::running("one");
            let process = desk.session.process.as_mut().unwrap();
            process.opener = opener;
            let id = process.child.id();
            desk.session.finish();
            id
        };
        assert!(!kill("-0", let_go(true)));

        let editor = let_go(false);
        assert!(kill("-0", editor));
        assert!(kill("-9", editor));
        let gone = (0..50).any(|_| {
            std::thread::sleep(MOMENT);
            system::reap();
            !kill("-0", editor)
        });
        assert!(gone);
    }

    #[cfg(unix)]
    #[test]
    fn the_program_gets_the_path_as_one_argument() {
        let dir = tempfile::tempdir().unwrap();
        let odd = dir.path().join("a b; $(touch c) 'd' \"e\" *");
        let mut session = open(&odd, b"one", Kind::Text, Some(Path::new("rm")), LIMIT).unwrap();
        let mut rm = session.process.take().unwrap();
        assert!(rm.child.wait().unwrap().success());
        assert!(session.folder.exists() && !session.file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn only_the_user_can_look_into_the_folder() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join(FOLDER);
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o777)).unwrap();
        let _session = Session::prepare(dir.path(), b"one", Kind::Text, LIMIT).unwrap();
        let mode = fs::metadata(&folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);

        let other = tempfile::tempdir().unwrap();
        link(dir.path(), &other.path().join(FOLDER));
        let result = Session::prepare(other.path(), b"one", Kind::Text, LIMIT);
        assert!(matches!(result, Err(Error::Folder(_))));
    }

    #[cfg(windows)]
    fn stop(process: &mut Process) {
        let id = process.id().to_string();
        let done = Command::new("taskkill").args(["/F", "/PID", &id]).output();
        assert!(done.unwrap().status.success());
        while process.running().unwrap() {
            std::thread::sleep(MOMENT);
        }
    }

    #[cfg(windows)]
    fn output(program: &str, args: &[&std::ffi::OsStr]) -> String {
        let out = Command::new(program).args(args).output().unwrap();
        assert!(out.status.success(), "{program}: {out:?}");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[cfg(windows)]
    #[test]
    fn only_the_user_can_look_into_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let grant = ["/grant", "*S-1-1-0:(OI)(CI)F"].map(std::ffi::OsStr::new);
        let args = [&[dir.path().as_os_str()], grant.as_slice()].concat();
        output("icacls", &args);
        // It may be there already, made by something else.
        fs::create_dir(dir.path().join(FOLDER)).unwrap();
        let session = Session::prepare(dir.path(), b"one", Kind::Text, LIMIT).unwrap();
        let user = output("whoami", &[]).trim().to_lowercase();
        for path in [&dir.path().join(FOLDER), &session.folder, &session.file] {
            let list = output("icacls", &[path.as_os_str()]).to_lowercase();
            assert_eq!(list.matches(":(").count(), 1, "{list}");
            assert!(list.contains(&format!("{user}:(")), "{user} {list}");
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn check_refused(dir: &Path) {
        match Session::prepare(dir, b"one", Kind::Text, LIMIT).err() {
            Some(Error::Folder(e)) => assert_eq!(e.kind(), io::ErrorKind::Unsupported, "{e}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(fs::read_dir(dir.join(FOLDER)).unwrap().count(), 0);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs a drive with exFAT, and its path in HOARDLING_EXFAT"]
    fn drive_without_access_lists_gets_no_clip() {
        let drive = std::env::var("HOARDLING_EXFAT").unwrap();
        let dir = tempfile::tempdir_in(drive).unwrap();
        check_refused(dir.path());
        let elsewhere = tempfile::tempdir().unwrap();
        let link = elsewhere.path().join("link");
        std::os::windows::fs::symlink_dir(dir.path(), &link).unwrap();
        check_refused(&link);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn drive_that_ignores_owners_gets_no_clip() {
        use crate::peers::tests::Image;
        check_refused(&Image::new("ExFAT", "off").path());
        let drive = Image::new("APFS", "on");
        Session::prepare(&drive.path(), b"one", Kind::Text, LIMIT).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_file_the_editor_has_locked_is_read_later() {
        use std::os::windows::fs::OpenOptionsExt;
        let mut desk = Desk::running("one");
        let mut locked = fs::File::options()
            .write(true)
            .truncate(true)
            .share_mode(0)
            .open(&desk.session.file)
            .unwrap();
        locked.write_all(b"one two").unwrap();
        locked.sync_all().unwrap();
        desk.quiet(MOMENT);
        desk.quiet(SECOND);
        desk.quiet(GAP * 2);
        drop(locked);
        desk.now += SECOND;
        let first = desk.session.poll_at(desk.now).unwrap();
        // Closing the file may still change its time.
        let status = match first {
            Status::Unchanged => desk.after(SECOND).unwrap(),
            other => other,
        };
        assert_eq!(status, Status::Saved(b"one two".to_vec()));
        desk.end_process();
    }

    #[cfg(windows)]
    #[test]
    fn a_discarded_file_that_is_in_use_goes_at_the_next_start() {
        use std::os::windows::fs::OpenOptionsExt;
        let desk = Desk::text("one");
        let file = desk.session.file.clone();
        desk.save("secret");
        let in_use = fs::File::options().read(true).share_mode(1).open(&file);
        let in_use = in_use.unwrap();
        assert!(desk.session.discard().is_empty());
        assert!(file.exists());
        drop(in_use);
        assert!(sweep(desk.dir.path(), LIMIT).unwrap().is_empty());
        assert!(!desk.dir.path().exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_batch_file_is_not_an_editor() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["edit.cmd", "edit.BAT", "edit.bat. "] {
            let program = dir.path().join(name);
            let result = open(dir.path(), b"one", Kind::Text, Some(&program), LIMIT);
            let Err(Error::Start(e)) = result else {
                panic!("{name} was started");
            };
            assert_eq!(e.kind(), io::ErrorKind::InvalidInput, "{name}: {e}");
        }
    }

    // Notepad puts the name of the file it really opened in its title.
    #[cfg(windows)]
    fn opens_in_notepad(program: Option<&Path>) {
        // On Windows 11 all files share one Notepad, and ending it would close a person's texts.
        if std::env::var_os("CI").is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let odd = dir.path().join("a b & %PATH% é");
        let mut session = open(&odd, b"one", Kind::Text, program, LIMIT).unwrap();
        let script = "Get-Process notepad | Where-Object MainWindowTitle -like '*clip*' \
                      | ForEach-Object Id";
        let mut found = String::new();
        for _ in 0..20 {
            let args = ["-NoProfile", "-Command", script].map(std::ffi::OsStr::new);
            let out = Command::new("powershell").args(args).output().unwrap();
            found = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !found.is_empty() {
                break;
            }
            std::thread::sleep(SECOND);
        }
        assert!(!found.is_empty(), "no Notepad window shows the clip");
        assert_eq!(session.poll().unwrap(), Status::Unchanged);
        output(
            "taskkill",
            &["/F", "/PID", &found].map(std::ffi::OsStr::new),
        );
        session.finish();
        let end = (0..50).find_map(|_| {
            std::thread::sleep(MOMENT);
            Some(session.poll().unwrap()).filter(|status| *status != Status::Unchanged)
        });
        assert_eq!(end, Some(Status::Finished(Vec::new())));
    }

    #[cfg(windows)]
    #[test]
    fn the_chosen_program_opens_the_clip() {
        opens_in_notepad(Some(Path::new("notepad.exe")));
    }

    #[cfg(windows)]
    #[test]
    fn the_default_program_opens_the_clip() {
        opens_in_notepad(None);
    }
}
