use crate::peers::{
    Kinds, Outgoing, PeerId, Peers, Switches, WhyNot, allowed, may_go, plain_name, private_folder,
};
use hoardling_core::{Capture, Format, Kind, Origin};
use hoardling_sync::{Announced, MAX_FORMATS, Peer, SyncError, accept_pairing, offer_pairing};
use hoardling_sys::network::{self, Address};
use hoardling_sys::volume::NotPrivate;
#[cfg(not(test))]
use hoardling_sys::volume::lends_rights;
use std::{
    collections::HashMap,
    ffi::OsStr,
    fmt::{self, Write as _},
    fs,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
#[cfg(test)]
use tests::lends_rights;

/// Where a machine listens for clips. Nothing is registered for this port, and it is below the
/// range that Windows and macOS give out by themselves.
pub const PORT: u16 = 47215;

/// Paired machines that can send at the same time, each over one connection.
const MAX_SENDERS: usize = 4;
/// Connections that have not shown whose they are. One more puts out the oldest of them.
const MAX_STRANGERS: usize = 8;
const MAX_STRANGERS_EACH: usize = 2;
/// A connection that was put out still needs a moment to end.
const MAX_THREADS: usize = 32;
/// A clip is held in memory as a whole on both sides.
const MAX_BYTES: u64 = 64 << 20;
/// Everything in the folder for received files, in which the smallest file counts as one block.
const MAX_FOLDER: u64 = 2 << 30;
const BLOCK: u64 = 4096;
/// How much of a file is read or written before we look whether to stop.
const PART: u64 = 1 << 20;
const MAX_SAME_NAME: u32 = 999;
const MAX_FILE_NAME: usize = 200;

const CONNECT: Duration = Duration::from_secs(5);
/// How long nothing may move on a connection.
const SILENCE: Duration = Duration::from_secs(10);
/// How long the receiver may take to answer once it has begun to. It can have to wait for its
/// place, save many files and wait for the app, and a clip that it keeps must not look lost.
const ANSWER: Duration = Duration::from_secs(30);
/// How long someone who has not shown who they are may take in all.
const STRANGER: Duration = Duration::from_secs(5);
/// How long a paired machine waits for its place.
const PLACE: Duration = Duration::from_secs(5);
const LONGEST_PAUSE: Duration = Duration::from_millis(20);

/// A copied file travels as a format with this in front of its name, and what is in the file
/// as its data. Paths never travel.
const FILE: &str = "file:";
const FILE_LIST: &str = "text/uri-list";
/// Everything else a clip can hold stays where it is.
const KNOWN: [(&str, Kind); 4] = [
    ("text/plain", Kind::Text),
    ("text/html", Kind::Text),
    ("text/rtf", Kind::Text),
    ("image/png", Kind::Image),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendError {
    /// Our own rules keep the clip here. Nothing was sent.
    NotAllowed(WhyNot),
    /// There is no way to that address, or no machine there.
    NotFound,
    /// The machine is there, but nothing listens, or it does not accept this clip. It never tells
    /// us why, so this is also what we get if it stops while the clip is under way.
    Refused,
    /// Nothing came back. The machine is asleep, or a firewall swallows the connection.
    NoAnswer,
    /// It is not the machine we paired with, or it does not know us any more. It can also have
    /// stopped just then, or had no place for one more connection.
    WrongKey,
    Cancelled,
    /// Nothing moved any more part of the way through.
    CutOff,
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SendError::NotAllowed(why) => return write!(f, "{why}"),
            SendError::NotFound => {
                "the other machine cannot be reached at its address. It may be off, or it may have a new address. Pairing again takes that over"
            }
            SendError::Refused => {
                "the other machine did not take the clip. Sync may be off or busy there, it may accept nothing from this machine, or it may run another version of Hoardling. If it does not accept this kind of clip, or could not save the files, Hoardling on that machine says why"
            }
            SendError::NoAnswer => {
                "the other machine did not answer. It may be asleep, a firewall may be in the way, or it may have a new address. Pairing again takes that over"
            }
            SendError::WrongKey => {
                "the two machines may not be paired any more. Try again, and pair them again if this stays"
            }
            SendError::Cancelled => "sending was cancelled",
            SendError::CutOff => "the connection to the other machine was lost",
        })
    }
}

#[derive(Debug)]
pub enum PairError {
    /// The other machine was not reached, or the user stopped.
    Net(SendError),
    Sync(SyncError),
}

// Has no `Debug`, because it holds a clip.
pub struct Received {
    pub from: PeerId,
    /// Why a clip was not taken from a machine that may send something here. The user should hear
    /// it, since the machine that sent the clip learns only that it was refused.
    pub clip: Result<Capture, Refusal>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// Clips of this kind are not accepted from that machine. A picture is refused as `Text` if
    /// text came in front of it.
    KindOff(Kind),
    FileKind,
    FolderFull,
    DriveFull,
    /// The drive cannot store that a file came from another computer.
    NoMark,
    /// The folder is a link to another place.
    Link,
    /// Its drive cannot keep other accounts out of the files.
    NotPrivate,
    NotSaved,
}

impl Refusal {
    fn of(e: &io::Error, otherwise: Refusal) -> Refusal {
        match e.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Refusal::DriveFull,
            _ => otherwise,
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refusal::KindOff(_) => {
                "accepting this kind of clip from that machine is turned off in the settings"
            }
            Refusal::FileKind => {
                "one of the files is a shortcut, a theme or a settings file, and those are never accepted"
            }
            Refusal::FolderFull => {
                "the folder for received files holds at most 2 GB, so some have to be deleted first"
            }
            Refusal::DriveFull => {
                "the drive with the folder for received files is full, so make room on it first"
            }
            Refusal::NoMark => {
                "this drive cannot mark files as coming from another computer, so none are accepted. Move Hoardling to a drive with NTFS on Windows or APFS on macOS"
            }
            Refusal::Link => {
                "the folder for received files is a link to another place, so none are accepted. Remove the link, and Hoardling makes the folder itself"
            }
            Refusal::NotPrivate => {
                "the drive with the folder for received files cannot keep them from other accounts, so none are accepted. Move Hoardling to a drive with NTFS on Windows or APFS on macOS"
            }
            Refusal::NotSaved => {
                "the files could not be saved in the folder for received files. Check that this folder can be opened"
            }
        })
    }
}

/// Nothing here works while this program has rights that other programs of the person lack. It could
/// not keep received files from other accounts then, and everybody on the network could talk to it.
fn not_elevated() -> Result<(), WhyNot> {
    if lends_rights() {
        return Err(WhyNot::Elevated);
    }
    Ok(())
}

/// Sends one clip on a thread of its own, where `done` is called too. Only if the system has no
/// thread to give, it is called right here. `Ok` means that the other machine kept the clip.
pub fn send(
    peers: &Peers,
    to: &PeerId,
    c: Outgoing,
    cancel: Arc<AtomicBool>,
    done: impl FnOnce(Result<(), SendError>) + Send + 'static,
) {
    let (peers, to, may) = (peers.clone(), *to, not_elevated());
    let work = move || {
        may.map_err(SendError::NotAllowed)?;
        deliver(&peers, &to, c, &cancel)
    };
    in_background(work, Err(SendError::CutOff), done);
}

fn deliver(
    peers: &Peers,
    to: &PeerId,
    mut c: Outgoing,
    cancel: &AtomicBool,
) -> Result<(), SendError> {
    let find = || {
        let machine = peers.find(to);
        machine.ok_or(SendError::NotAllowed(WhyNot::NotPaired))
    };
    let cancelled = || cancel.load(Ordering::Relaxed);
    let machine = find()?;
    allowed(&machine.switches, &c).map_err(SendError::NotAllowed)?;
    let kind = c.clip.kind();
    let formats = std::mem::take(&mut c.clip.formats);
    let formats = outgoing(machine.switches.send, kind, formats, &cancelled);
    let formats = formats.map_err(|why| {
        if cancelled() {
            SendError::Cancelled
        } else {
            SendError::NotAllowed(why)
        }
    })?;

    let stop = || cancelled() || peers.find(to).is_none();
    let sent = connect(machine.address, &stop).and_then(|mut wire| {
        let machine = find()?;
        let formats = still_allowed(&machine.switches, kind, &c, formats);
        let formats = formats.map_err(SendError::NotAllowed)?;
        let sent = hoardling_sync::send(&mut wire, peers.identity(), &machine.peer(), &formats);
        sent.map_err(|e| wire.why(&e))
    });
    match sent {
        Err(SendError::Cancelled) if !cancelled() => Err(SendError::NotAllowed(WhyNot::NotPaired)),
        sent => sent,
    }
}

/// Files were read and a connection was opened, so the rules may have changed. `formats` have
/// been taken out of `c`.
fn still_allowed(
    sw: &Switches,
    kind: Kind,
    c: &Outgoing,
    formats: Vec<Format>,
) -> Result<Vec<Format>, WhyNot> {
    may_go(sw, kind, c)?;
    Ok(if kind == Kind::Files {
        formats
    } else {
        keep(sw.send, formats)
    })
}

fn outgoing(
    kinds: Kinds,
    kind: Kind,
    formats: Vec<Format>,
    stopped: &dyn Fn() -> bool,
) -> Result<Vec<Format>, WhyNot> {
    let formats = if kind == Kind::Files {
        read_files(&formats, stopped)?
    } else {
        keep(kinds, formats)
    };
    let size: usize = formats
        .iter()
        .map(|f| 10 + f.name.len() + f.data.len())
        .sum();
    if size as u64 > MAX_BYTES {
        return Err(WhyNot::TooLarge);
    }
    Ok(formats)
}

/// The formats that these switches let through, each at most once.
fn keep(kinds: Kinds, mut formats: Vec<Format>) -> Vec<Format> {
    KNOWN
        .into_iter()
        .filter(|&(_, kind)| kinds.holds(kind))
        .filter_map(|(name, _)| {
            let at = formats.iter().position(|f| f.name == name)?;
            Some(formats.swap_remove(at))
        })
        .collect()
}

fn read_files(formats: &[Format], stopped: &dyn Fn() -> bool) -> Result<Vec<Format>, WhyNot> {
    let list = formats.iter().find(|f| f.name == FILE_LIST);
    let list = list.and_then(|f| std::str::from_utf8(&f.data).ok());
    let uris = list
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    // Each file is one format.
    if uris.clone().count() > MAX_FORMATS {
        return Err(WhyNot::TooManyFiles);
    }
    let mut files = Vec::new();
    let mut left = MAX_BYTES;
    for uri in uris {
        let path = to_path(uri).ok_or(WhyNot::Unreadable)?;
        // macOS can name a file by a number, as `/.file/id=1.2`. Only the system's own URL type
        // turns that into a path, and without one the file would arrive under a wrong name.
        if path.starts_with("/.file") {
            return Err(WhyNot::Unreadable);
        }
        let name = path.file_name().and_then(OsStr::to_str);
        let name = name.ok_or(WhyNot::Unreadable)?;
        if acts_when_seen(name) {
            return Err(WhyNot::FileKind);
        }
        let name = format!("{FILE}{name}");
        let data = read_file(&path, left + 1, stopped).map_err(|_| WhyNot::Unreadable)?;
        left = left
            .checked_sub(data.len() as u64)
            .ok_or(WhyNot::TooLarge)?;
        files.push(Format { name, data });
    }
    if files.is_empty() {
        return Err(WhyNot::Unreadable);
    }
    Ok(files)
}

fn read_file(path: &Path, most: u64, stopped: &dyn Fn() -> bool) -> io::Result<Vec<u8>> {
    // Opening a pipe would wait for someone to write to it.
    if !fs::metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut data = Vec::new();
    let mut file = fs::File::open(path)?.take(most);
    // In parts, because a network share can be slow.
    while !stopped() {
        if file.by_ref().take(PART).read_to_end(&mut data)? == 0 {
            return Ok(data);
        }
    }
    Err(io::Error::other("stopped"))
}

/// Listens for clips from paired machines until the listener is stopped or dropped. Received
/// files are saved in `folder`, which is made when the first one comes. If it is there already, it
/// is made private before the first connection is taken.
///
/// `on` is called on other threads, for one clip at a time. It has to return soon, because the
/// sender waits for it, and so do `Listener::stop`, `Peers::remove` and `Peers::set_switches`.
/// It may call these itself, but it must never wait for another thread that does.
///
/// While Hoardling runs as administrator this fails with `PermissionDenied`, and so does
/// `offer_pair`. `send` and `join_pair` hand `WhyNot::Elevated` to `done` then.
pub fn start(
    peers: Peers,
    folder: PathBuf,
    on: impl Fn(Received) + Send + 'static,
) -> io::Result<Listener> {
    listen(PORT, peers, folder, on)
}

/// `start` on another port, where 0 means any that is free.
pub fn listen(
    port: u16,
    peers: Peers,
    folder: PathBuf,
    on: impl Fn(Received) + Send + 'static,
) -> io::Result<Listener> {
    let inbox = Arc::new(Inbox {
        // The addresses of received files need the whole path.
        folder: std::path::absolute(folder)?,
        private: AtomicBool::new(false),
    });
    let on = Arc::new(Mutex::new(on));
    open(port, &peers.clone(), move |socket, shared| {
        // Nobody waits for a clip yet. If it fails, the first file that arrives tries it again.
        if inbox.folder.is_dir() {
            let _ = private_folder(&inbox.folder, &inbox.private);
        }
        while let Some((stream, from)) = shared.next(&socket) {
            let guest = shared.admit(from.ip());
            let (peers, inbox, on) = (peers.clone(), inbox.clone(), on.clone());
            // Without a thread for it the connection is closed.
            let _ = thread::Builder::new().spawn(move || {
                take_clip(stream, &guest, &peers, &inbox, &on);
            });
            // Others queue in the system meanwhile.
            while Arc::strong_count(&shared) > MAX_THREADS && !shared.stopped() {
                thread::sleep(LONGEST_PAUSE);
            }
        }
    })
}

fn take_clip(
    stream: TcpStream,
    guest: &Guest,
    peers: &Peers,
    inbox: &Inbox,
    on: &Mutex<impl Fn(Received)>,
) -> Option<()> {
    let known: Vec<Peer> = peers.list().iter().map(|m| m.peer()).collect();
    let receives = |id: &PeerId| peers.switches(id).receive;
    // It also ends when the machine is removed, or when nothing it sends is accepted any more.
    let stopped = || {
        let id = guest.id();
        guest.put_out() || id.is_some_and(|id| receives(id) == Kinds::default())
    };
    let mut wire = Held {
        stream: Wire::new(stream, &stopped, STRANGER, SILENCE).ok()?,
        held: Vec::new(),
    };
    let mut wanted = false;
    let mut refused = None;
    let accept = |sender: usize, what: Announced<'_>| {
        let Some(from) = known.get(sender).map(PeerId::from) else {
            return false;
        };
        let kinds = receives(&from);
        match what {
            Announced::Clip(_) => kinds != Kinds::default() && guest.take_place(from),
            Announced::Format { name, size } => {
                let fits = fits(kinds, wanted, name, size);
                wanted |= kind_of(name).is_some_and(|kind| kinds.holds(kind));
                if !fits {
                    refused = kind_of(name).map(Refusal::KindOff);
                }
                fits
            }
        }
    };
    let received =
        hoardling_sync::receive_if(&mut wire, peers.identity(), &known, MAX_BYTES, accept);
    // Nobody hears of a connection that has not shown whose it is.
    let from = *guest.id()?;
    let formats = match refused {
        Some(why) => Err(why),
        None => Ok(received.ok()?.1),
    };
    peers.hand_over(|| {
        // The switches may have changed after the connection was opened.
        let kinds = receives(&from);
        if kinds == Kinds::default() || stopped() {
            return None;
        }
        let clip = match formats {
            Ok(formats) => incoming(kinds, inbox, formats, &stopped)?,
            Err(why) => Err(why),
        };
        let kept = clip.is_ok();
        on.lock().unwrap_or_else(PoisonError::into_inner)(Received { from, clip });
        if !kept {
            return None;
        }
        // This goes past `Wire`, which writes nothing after a stop. The app has the clip, so the
        // sender has to hear that even if the app stopped us just now.
        wire.stream.stream.write_all(&wire.held).ok()
    })
}

/// Whether a format that has been announced can belong to a clip that these switches let in.
/// `wanted` says that an earlier format of the same clip did.
fn fits(kinds: Kinds, wanted: bool, format: &str, size: u64) -> bool {
    match kind_of(format) {
        Some(kind) if kinds.holds(kind) => true,
        // Text beside a picture is left out later. But more than a few characters of plain text
        // make it a clip of text.
        Some(Kind::Text) => kinds.images && (format != "text/plain" || size <= 1024),
        Some(Kind::Image) => wanted,
        Some(_) => false,
        None => true,
    }
}

fn kind_of(format: &str) -> Option<Kind> {
    if format.starts_with(FILE) {
        return Some(Kind::Files);
    }
    let known = KNOWN.into_iter().find(|(name, _)| *name == format);
    known.map(|(_, kind)| kind)
}

/// What is kept of a clip from another machine. Nothing if it is of no kind that can be sent, or if
/// we are told to stop.
fn incoming(
    kinds: Kinds,
    inbox: &Inbox,
    formats: Vec<Format>,
    stopped: &dyn Fn() -> bool,
) -> Option<Result<Capture, Refusal>> {
    let mut clip = Capture {
        formats,
        source_app: None,
        at: since_1970().as_millis() as i64,
        origin: Origin::default(),
    };
    let files = clip.formats.iter().any(|f| f.name.starts_with(FILE));
    let kind = if files { Kind::Files } else { clip.kind() };
    // A list of paths without files would name places on this machine, or on a network share.
    if kind == Kind::Other || (kind == Kind::Files) != files {
        return None;
    }
    if !kinds.holds(kind) {
        return Some(Err(Refusal::KindOff(kind)));
    }
    clip.formats = if files {
        match save_files(inbox, &clip.formats, stopped) {
            Ok(list) => vec![list],
            Err(_) if stopped() => return None,
            Err(why) => return Some(Err(why)),
        }
    } else {
        keep(kinds, clip.formats)
    };
    Some(Ok(clip))
}

fn since_1970() -> Duration {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default()
}

/// Where received files are saved.
struct Inbox {
    folder: PathBuf,
    /// It was made private since we began to listen.
    private: AtomicBool,
}

/// Saves all files or none, and gives the list of where they are now.
fn save_files(
    inbox: &Inbox,
    formats: &[Format],
    stopped: &dyn Fn() -> bool,
) -> Result<Format, Refusal> {
    let files: Vec<(&str, &[u8])> = formats
        .iter()
        .filter_map(|f| Some((f.name.strip_prefix(FILE)?, &f.data[..])))
        .collect();
    if files.iter().any(|(name, _)| acts_when_seen(name)) {
        return Err(Refusal::FileKind);
    }
    let folder = &inbox.folder;
    let not_saved = |e| Refusal::of(&e, Refusal::NotSaved);
    private_folder(folder, &inbox.private).map_err(|why| match why {
        NotPrivate::Link => Refusal::Link,
        NotPrivate::Drive => Refusal::NotPrivate,
        NotPrivate::Os(e) => not_saved(e),
    })?;
    let held = held_by(folder, stopped).map_err(not_saved)?;
    let more: u64 = files.iter().map(|(_, data)| space(data.len() as u64)).sum();
    if held.saturating_add(more) > MAX_FOLDER {
        return Err(Refusal::FolderFull);
    }
    let mut saved: Vec<PathBuf> = Vec::new();
    // The next number to try for each name, or many files of one name would take very long.
    let mut numbers: HashMap<String, u32> = HashMap::new();
    for (name, data) in files {
        let name = safe_name(name);
        let number = numbers.entry(name.to_lowercase()).or_insert(1);
        match save_file(folder, &name, data, number, stopped) {
            Ok(path) => saved.push(path),
            Err(why) => {
                for path in saved {
                    let _ = fs::remove_file(path);
                }
                return Err(why);
            }
        }
    }
    let uris: Vec<String> = saved.iter().map(|path| to_uri(path)).collect();
    Ok(Format {
        name: FILE_LIST.to_string(),
        data: uris.join("\r\n").into_bytes(),
    })
}

/// The space that is taken by the files directly in a folder.
fn held_by(folder: &Path, stopped: &dyn Fn() -> bool) -> io::Result<u64> {
    let mut held: u64 = 0;
    for entry in fs::read_dir(folder)? {
        if stopped() {
            return Err(io::Error::other("stopped"));
        }
        match entry.and_then(|entry| entry.metadata()) {
            Ok(about) if about.is_file() => held = held.saturating_add(space(about.len())),
            Ok(_) => {}
            // It was deleted a moment ago.
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(held)
}

/// Empty files take space too, and without a limit there could be millions.
fn space(size: u64) -> u64 {
    size.max(BLOCK)
}

/// Never writes over a file that is there already.
fn save_file(
    folder: &Path,
    name: &str,
    data: &[u8],
    number: &mut u32,
    stopped: &dyn Fn() -> bool,
) -> Result<PathBuf, Refusal> {
    let (stem, ending) = split_ending(name);
    while *number <= MAX_SAME_NAME && !stopped() {
        let path = folder.join(match *number {
            1 => name.to_string(),
            n => format!("{stem} ({n}){ending}"),
        });
        *number += 1;
        let mut options = fs::OpenOptions::new();
        match options.write(true).create_new(true).open(&path) {
            Ok(file) => {
                let filled = fill(file, &path, data, stopped);
                if filled.is_err() {
                    let _ = fs::remove_file(&path);
                }
                return filled.map(|()| path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(Refusal::of(&e, Refusal::NotSaved)),
        }
    }
    Err(Refusal::NotSaved)
}

fn fill(
    mut file: fs::File,
    path: &Path,
    data: &[u8],
    stopped: &dyn Fn() -> bool,
) -> Result<(), Refusal> {
    mark(&file, path).map_err(|e| not_marked(&e))?;
    for part in data.chunks(PART as usize) {
        if stopped() {
            return Err(Refusal::NotSaved);
        }
        let written = file.write_all(part);
        written.map_err(|e| Refusal::of(&e, Refusal::NotSaved))?;
    }
    Ok(())
}

/// The error of a drive that cannot store a mark: a name that is not valid, or no support.
#[cfg(windows)]
const NO_PLACE_FOR_MARKS: i32 = 123;
#[cfg(unix)]
const NO_PLACE_FOR_MARKS: i32 = libc::ENOTSUP;

fn not_marked(e: &io::Error) -> Refusal {
    let no_place = e.raw_os_error() == Some(NO_PLACE_FOR_MARKS);
    let why = if no_place {
        Refusal::NoMark
    } else {
        Refusal::NotSaved
    };
    Refusal::of(e, why)
}

/// Marks a file as coming from another computer, so that the system asks before it runs it. Zone
/// 3 is the internet.
#[cfg(windows)]
fn mark(_: &fs::File, path: &Path) -> io::Result<()> {
    let mut zone = path.as_os_str().to_owned();
    zone.push(":Zone.Identifier");
    fs::write(zone, "[ZoneTransfer]\r\nZoneId=3\r\n")
}

/// Marks a file as coming from another computer, so that the system asks before it runs it. The
/// flags are the ones that a browser sets on a download.
#[cfg(target_os = "macos")]
fn mark(file: &fs::File, _: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let value = format!("0083;{:x};Hoardling;", since_1970().as_secs());
    // SAFETY: the file is open, the name ends with a zero, and the value is only read for as
    // many bytes as it has.
    let set = unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if set != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos")))]
fn mark(_: &fs::File, _: &Path) -> io::Result<()> {
    Ok(())
}

/// Makes a name from another machine into one that stays in the folder and means an ordinary
/// file on every system.
fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = last
        .chars()
        .filter(|&c| !c.is_control() && !turns_text(c))
        .map(|c| if "<>:\"|?*".contains(c) { '_' } else { c })
        .collect();
    // Windows drops dots and spaces at the end. One at the start would hide the file, and some
    // hidden files are run by a shell.
    let (stem, ending) = split_ending(cleaned.trim_matches(['.', ' ']));
    let mut stem = stem.to_string();
    while stem.len() + ending.len() > MAX_FILE_NAME
        || ending.is_empty() && stem.ends_with(['.', ' '])
    {
        stem.pop();
    }
    if stem.is_empty() {
        stem.push_str("file");
    }
    if is_device(&stem) {
        stem.insert(0, '_');
    }
    stem + ending
}

/// Whether Windows may follow what is in the file to a network share while its folder is only
/// looked at, which gives the user's login away, or whether the file stands for another place.
/// Such files are refused on every system, since the next one they go to can be Windows. The name
/// is taken as Windows would, without a stream and without dots and spaces at the end.
fn acts_when_seen(name: &str) -> bool {
    const ENDINGS: [&str; 15] = [
        ".appref-ms",
        ".deskthemepack",
        ".library-ms",
        ".lnk",
        ".pif",
        ".scf",
        ".search-ms",
        ".searchconnector-ms",
        ".settingcontent-ms",
        ".shb",
        ".theme",
        ".themepack",
        ".url",
        ".website",
        ".xnk",
    ];
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let file = last.split(':').next().unwrap_or_default();
    [file, &safe_name(name)].iter().any(|name| {
        // Both ways, because a few letters are the same in only one of them.
        let name = name.to_uppercase().to_lowercase();
        let name = name.trim_end_matches(['.', ' ']);
        ["autorun.inf", "desktop.ini"].contains(&name)
            || ENDINGS.iter().any(|ending| name.ends_with(ending))
    })
}

fn split_ending(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(at) if at > 0 && name.len() - at <= 20 => name.split_at(at),
        _ => (name, ""),
    }
}

/// Characters that change the reading direction can make `exe` at the end look like `txt`.
fn turns_text(c: char) -> bool {
    matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Windows opens a device for these names, in any folder and with any ending.
fn is_device(name: &str) -> bool {
    let first = name.split('.').next().unwrap_or_default();
    let first = first.trim_end().to_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&first.as_str()) {
        return true;
    }
    let number = first
        .strip_prefix("COM")
        .or_else(|| first.strip_prefix("LPT"));
    number.is_some_and(|n| n.chars().count() == 1 && n.contains(|c| "0123456789¹²³".contains(c)))
}

fn to_uri(path: &Path) -> String {
    #[cfg(unix)]
    let bytes = std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str());
    #[cfg(not(unix))]
    let slashed = path.to_string_lossy().replace('\\', "/");
    #[cfg(not(unix))]
    let bytes = slashed.as_bytes();

    // A share already starts with the two slashes that come before a host.
    let mut uri = String::from(match bytes {
        [b'/', b'/', ..] => "file:",
        [b'/', ..] => "file://",
        _ => "file:///",
    });
    for (i, &b) in bytes.iter().enumerate() {
        let drive = cfg!(windows) && i == 1 && b == b':';
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) || drive {
            uri.push(char::from(b));
        } else {
            let _ = write!(uri, "%{b:02X}");
        }
    }
    uri
}

/// The file that a line of a `text/uri-list` stands for. If the app does not keep a clip with
/// received files, it has to delete them, and this tells which they are.
pub fn to_path(uri: &str) -> Option<PathBuf> {
    let (scheme, rest) = uri.split_at_checked(7)?;
    if !scheme.eq_ignore_ascii_case("file://") {
        return None;
    }
    let (host, path) = rest.split_at(rest.find('/')?);
    let host = if host.eq_ignore_ascii_case("localhost") {
        ""
    } else {
        host
    };
    let path = percent_decode(path)?;
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStringExt;
        host.is_empty()
            .then(|| std::ffi::OsString::from_vec(path))?
    };
    #[cfg(not(unix))]
    let path = {
        let path = String::from_utf8(path).ok()?;
        match path.as_bytes() {
            _ if !host.is_empty() => format!("//{host}{path}"),
            [b'/', _, b':', ..] => path[1..].to_string(),
            _ => path,
        }
        .replace('/', "\\")
    };
    Some(path.into())
}

fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut parts = text.split('%');
    out.extend_from_slice(parts.next()?.as_bytes());
    for part in parts {
        let (hex, rest) = part.split_at_checked(2)?;
        out.push(u8::from_str_radix(hex, 16).ok()?);
        out.extend_from_slice(rest.as_bytes());
    }
    Some(out)
}

/// Waits for one machine to pair with, on a port of its own. It ends after one attempt, whatever
/// comes of it, and `done` gets the result. If it is stopped before anyone connects, neither
/// `connected` nor `done` is called. The caller saves the list.
///
/// `connected` is called once somebody has connected and the port is closed. The code is of no
/// more use then, and it is not known yet who it is. It has to return soon.
///
/// `done` can get `Ok` even after a stop, if the exchange was over just before. The two are paired
/// then.
pub fn offer_pair(
    peers: &Peers,
    my_name: &str,
    code: &str,
    connected: impl FnOnce() + Send + 'static,
    done: impl FnOnce(Result<PeerId, PairError>) + Send + 'static,
) -> io::Result<Listener> {
    let (theirs, my_name, code) = (peers.clone(), my_name.to_string(), code.to_string());
    open(0, peers, move |socket, shared| {
        let Some((stream, from)) = shared.next(&socket) else {
            return;
        };
        drop(socket);
        connected();
        let work = move || {
            let stop = || shared.stopped();
            let wire = Wire::new(stream, &stop, SILENCE, SILENCE);
            let wire = wire.map_err(|_| PairError::Net(SendError::CutOff))?;
            pair(wire, from.ip(), &theirs, |s| {
                offer_pairing(s, theirs.identity(), &my_name, &code)
            })
        };
        in_background(work, Err(PairError::Net(SendError::CutOff)), done);
    })
}

/// Pairs with a machine that shows a code. The caller saves the list.
pub fn join_pair(
    peers: &Peers,
    my_name: &str,
    code: &str,
    to: SocketAddr,
    cancel: Arc<AtomicBool>,
    done: impl FnOnce(Result<PeerId, PairError>) + Send + 'static,
) {
    let (peers, my_name, code) = (peers.clone(), my_name.to_string(), code.to_string());
    let may = not_elevated().map_err(SendError::NotAllowed);
    let work = move || {
        may.map_err(PairError::Net)?;
        let stop = || cancel.load(Ordering::Relaxed);
        let wire = connect(to, &stop).map_err(PairError::Net)?;
        pair(wire, to.ip(), &peers, |s| {
            accept_pairing(s, peers.identity(), &my_name, &code)
        })
    };
    in_background(work, Err(PairError::Net(SendError::CutOff)), done);
}

fn pair<'a>(
    mut wire: Wire<'a>,
    with: IpAddr,
    peers: &Peers,
    exchange: impl FnOnce(&mut Wire<'a>) -> Result<Peer, SyncError>,
) -> Result<PeerId, PairError> {
    match exchange(&mut wire) {
        // The port it used for pairing is gone after this.
        Ok(peer) => Ok(peers.add(peer, SocketAddr::new(with, PORT))),
        Err(_) if wire.stopped() => Err(PairError::Net(SendError::Cancelled)),
        Err(e) => Err(PairError::Sync(e)),
    }
}

/// Calls `done` with the result of `work` on a new thread, or with `otherwise` right here if the
/// system has no thread to give.
fn in_background<T: Send + 'static, F: FnOnce(T) + Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
    otherwise: T,
    done: F,
) {
    let (hand_over, waiting) = mpsc::channel::<F>();
    let thread = thread::Builder::new().spawn(move || {
        if let Ok(done) = waiting.recv() {
            done(work());
        }
    });
    match thread {
        Ok(_) => {
            let _ = hand_over.send(done);
        }
        Err(_) => done(otherwise),
    }
}

/// Private, link-local and loopback addresses, and the shared range 100.64.0.0/10. Tailscale and
/// others use that one for a network between the computers of one person.
pub(crate) fn is_local(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [first, second, ..] = ip.octets();
            let shared = first == 100 && second & 0xc0 == 64;
            ip.is_private() || ip.is_link_local() || ip.is_loopback() || shared
        }
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_loopback(),
    }
}

fn connect(to: SocketAddr, stop: &dyn Fn() -> bool) -> Result<Wire<'_>, SendError> {
    if !is_local(to.ip()) {
        return Err(SendError::NotAllowed(WhyNot::PublicAddress));
    }
    // A connect under way cannot be interrupted. After a cancel it runs out on its own thread.
    let (tell, connected) = mpsc::channel();
    in_background(
        move || TcpStream::connect_timeout(&to, CONNECT),
        Err(io::ErrorKind::Other.into()),
        move |stream| {
            let _ = tell.send(stream);
        },
    );
    loop {
        if stop() {
            return Err(SendError::Cancelled);
        }
        match connected.recv_timeout(LONGEST_PAUSE) {
            Ok(Ok(stream)) => {
                return Wire::new(stream, stop, SILENCE, ANSWER).map_err(|_| SendError::CutOff);
            }
            Ok(Err(e)) => return Err(unreached(e.kind())),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(SendError::CutOff),
        }
    }
}

fn unreached(e: io::ErrorKind) -> SendError {
    match e {
        io::ErrorKind::ConnectionRefused => SendError::Refused,
        io::ErrorKind::TimedOut => SendError::NoAnswer,
        _ => SendError::NotFound,
    }
}

/// A connection that ends when nothing moves for too long, or as soon as it is told to stop.
/// The socket does not block, because no way to wake a blocked call works on every system, and
/// because Windows does not promise that a socket still works after a timeout of its own.
struct Wire<'a> {
    stream: TcpStream,
    stop: &'a dyn Fn() -> bool,
    opened: Instant,
    /// How long the other side has in all until we first write to it.
    first: Duration,
    /// How long a read may wait once something has been read.
    answer: Duration,
    wrote: bool,
    heard: bool,
}

impl<'a> Wire<'a> {
    fn new(
        stream: TcpStream,
        stop: &'a dyn Fn() -> bool,
        first: Duration,
        answer: Duration,
    ) -> io::Result<Wire<'a>> {
        stream.set_nonblocking(true)?;
        stream.set_nodelay(true)?;
        Ok(Wire {
            stream,
            stop,
            opened: Instant::now(),
            first,
            answer,
            wrote: false,
            heard: false,
        })
    }

    fn stopped(&self) -> bool {
        (self.stop)()
    }

    fn wait(
        &mut self,
        most: Duration,
        mut step: impl FnMut(&mut TcpStream) -> io::Result<usize>,
    ) -> io::Result<usize> {
        let until = if self.wrote {
            Instant::now() + most
        } else {
            self.opened + self.first
        };
        let mut pause = Duration::from_millis(1);
        loop {
            if self.stopped() {
                return Err(io::Error::other("stopped"));
            }
            match step(&mut self.stream) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                done => return done,
            }
            if Instant::now() >= until {
                return Err(io::ErrorKind::TimedOut.into());
            }
            thread::sleep(pause);
            pause = (pause * 2).min(LONGEST_PAUSE);
        }
    }

    /// The other machine never says why it ended a connection, so this goes by how far we got.
    fn why(&self, e: &SyncError) -> SendError {
        if self.stopped() {
            return SendError::Cancelled;
        }
        match e {
            SyncError::TimedOut if !self.heard => SendError::NoAnswer,
            // It closes without a word when it cannot read our first message or does not know us.
            SyncError::Closed if !self.heard => SendError::WrongKey,
            SyncError::Rejected | SyncError::UnknownPeer => SendError::WrongKey,
            // A refusal can also come while the clip is under way.
            SyncError::Closed | SyncError::Version => SendError::Refused,
            _ => SendError::CutOff,
        }
    }
}

impl Read for Wire<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = if self.heard { self.answer } else { SILENCE };
        let count = self.wait(most, |s| s.read(buf))?;
        self.heard |= count > 0;
        Ok(count)
    }
}

impl Write for Wire<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let count = self.wait(SILENCE, |s| s.write(buf))?;
        self.wrote = true;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Keeps back what was written last until something is read. The library's last word is that the
/// clip has arrived, and the sender should only hear that once the clip was accepted and saved.
struct Held<S> {
    stream: S,
    held: Vec<u8>,
}

impl<S: Write> Held<S> {
    fn release(&mut self) -> io::Result<()> {
        self.stream.write_all(&self.held)?;
        self.held.clear();
        Ok(())
    }
}

impl<S: Read + Write> Read for Held<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.release()?;
        self.stream.read(buf)
    }
}

impl<S> Write for Held<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.held.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// An open port. It is closed when this is stopped or dropped.
pub struct Listener {
    port: u16,
    peers: Peers,
    shared: Arc<Shared>,
    thread: JoinHandle<()>,
}

impl Listener {
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The addresses of this computer on its local networks. Each has the name of its connection,
    /// fit to be shown, or an empty one if there is none.
    pub fn addresses(&self) -> Vec<Address> {
        to_show(network::addresses())
    }

    /// Connections that are open end, and no clip arrives any more once this has returned. It
    /// waits for a clip that is being handed over. If this computer lets no connection to itself
    /// through, it takes a second, and the port stays open until the next one from outside. So
    /// this and dropping do not belong on the thread that draws the window.
    ///
    /// Right after `start`, the folder for received files may still be made private, which can take
    /// a while on Windows if it holds much. The port is only free once that is done, even if this
    /// has returned. A `start` that finds the port taken should therefore be tried again for a few
    /// seconds.
    pub fn stop(self) {}
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        // Only a connection wakes a thread that waits for one. Should none get through, the
        // thread ends with the next that does.
        let give_up = Instant::now() + Duration::from_secs(1);
        while !self.thread.is_finished() && Instant::now() < give_up {
            let own = SocketAddr::from((Ipv4Addr::LOCALHOST, self.port));
            let _ = TcpStream::connect_timeout(&own, Duration::from_millis(100));
            thread::sleep(Duration::from_millis(5));
        }
        self.peers.settle();
    }
}

fn to_show(mut all: Vec<Address>) -> Vec<Address> {
    all.retain(|one| is_local(one.ip.into()) && !one.ip.is_loopback());
    for one in &mut all {
        one.name = plain_name(&one.name).unwrap_or_default();
    }
    all
}

// Only IPv4, so that one socket is enough. A home network always has it.
fn open(
    port: u16,
    peers: &Peers,
    accept: impl FnOnce(TcpListener, Arc<Shared>) + Send + 'static,
) -> io::Result<Listener> {
    not_elevated()
        .map_err(|why| io::Error::new(io::ErrorKind::PermissionDenied, why.to_string()))?;
    let socket = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port))?;
    let port = socket.local_addr()?.port();
    let shared = Arc::new(Shared::default());
    let theirs = shared.clone();
    let thread = thread::Builder::new().spawn(move || accept(socket, theirs))?;
    Ok(Listener {
        port,
        peers: peers.clone(),
        shared,
        thread,
    })
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// Who is connected, the oldest connection first.
    guests: Mutex<Vec<Arc<Who>>>,
}

struct Who {
    from: IpAddr,
    gone: AtomicBool,
    /// Known once the machine has shown that it holds the key of a paired one. Until then it is
    /// a stranger.
    id: OnceLock<PeerId>,
    sends: AtomicBool,
}

impl Shared {
    /// The next connection from the local network, or nothing after a stop.
    fn next(&self, socket: &TcpListener) -> Option<(TcpStream, SocketAddr)> {
        loop {
            let accepted = socket.accept();
            if self.stopped() {
                return None;
            }
            match accepted {
                Ok((stream, from)) if is_local(from.ip()) => return Some((stream, from)),
                Ok(_) => {}
                // An error can last, for example while no more sockets are to be had.
                Err(_) => thread::sleep(Duration::from_millis(200)),
            }
        }
    }

    /// Lets everyone in. A paired machine shows itself within moments, so if there are too many
    /// strangers, the one that has been silent for the longest time has to go.
    fn admit(self: &Arc<Self>, from: IpAddr) -> Guest {
        let mut guests = self.guests();
        let stranger = |who: &Who| who.id.get().is_none();
        let same = |who: &Who| stranger(who) && who.from == from;
        let count = |which: &dyn Fn(&Who) -> bool| guests.iter().filter(|who| which(who)).count();
        let out = if count(&same) >= MAX_STRANGERS_EACH {
            guests.iter().position(|who| same(who))
        } else if count(&stranger) >= MAX_STRANGERS {
            guests.iter().position(|who| stranger(who))
        } else {
            None
        };
        if let Some(at) = out {
            guests.remove(at).gone.store(true, Ordering::Relaxed);
        }
        let who = Arc::new(Who {
            from,
            gone: AtomicBool::new(false),
            id: OnceLock::new(),
            sends: AtomicBool::new(false),
        });
        guests.push(who.clone());
        Guest {
            who,
            shared: self.clone(),
        }
    }

    fn guests(&self) -> MutexGuard<'_, Vec<Arc<Who>>> {
        self.guests.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

/// One open connection. Its place is free again when this is dropped.
struct Guest {
    who: Arc<Who>,
    shared: Arc<Shared>,
}

impl Guest {
    fn id(&self) -> Option<&PeerId> {
        self.who.id.get()
    }

    fn put_out(&self) -> bool {
        self.shared.stopped() || self.who.gone.load(Ordering::Relaxed)
    }

    /// Says whose connection this is, so that no stranger can put it out. If an earlier one of
    /// the same machine still sends, this waits a while for its end. A third one may not wait.
    fn take_place(&self, id: PeerId) -> bool {
        let same = |who: &&Arc<Who>| who.id.get() == Some(&id);
        {
            let guests = self.shared.guests();
            if guests.iter().filter(same).count() >= 2 || self.who.id.set(id).is_err() {
                return false;
            }
        }
        let until = Instant::now() + PLACE;
        while !self.put_out() && Instant::now() < until {
            let guests = self.shared.guests();
            let senders = || {
                guests
                    .iter()
                    .filter(|who| who.sends.load(Ordering::Relaxed))
            };
            if senders().count() < MAX_SENDERS && !senders().any(|who| same(&who)) {
                self.who.sends.store(true, Ordering::Relaxed);
                return true;
            }
            drop(guests);
            thread::sleep(LONGEST_PAUSE);
        }
        false
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        self.shared
            .guests()
            .retain(|who| !Arc::ptr_eq(who, &self.who));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::peers::app_in_history;
    use hoardling_sync::new_code;
    use std::sync::atomic::AtomicUsize;
    use tempfile::TempDir;

    const LONG: Duration = Duration::from_secs(40);

    thread_local! {
        static ELEVATED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Whatever rights the tests have, so that all others can run.
    pub(super) fn lends_rights() -> bool {
        ELEVATED.get()
    }

    struct Machine {
        dir: TempDir,
        peers: Peers,
    }

    fn machine() -> Machine {
        let dir = tempfile::tempdir().unwrap();
        let peers = Peers::load(dir.path(), Some(&["keepass*".to_string()])).unwrap();
        Machine { dir, peers }
    }

    impl Machine {
        /// Adds the other machine as one that listens on this port here.
        fn knows(&self, other: &Machine, port: u16) -> PeerId {
            let peer = Peer {
                name: "other".to_string(),
                public: other.peers.identity().public(),
            };
            self.peers.add(peer, here(port))
        }

        fn folder(&self) -> PathBuf {
            self.dir.path().join("från andra")
        }

        fn listen(&self) -> (Listener, mpsc::Receiver<Received>) {
            let (tell, got) = mpsc::channel();
            let on = move |r| tell.send(r).unwrap();
            let listener = listen(0, self.peers.clone(), self.folder(), on);
            (listener.unwrap(), got)
        }

        fn send(&self, to: &PeerId, clip: Outgoing) -> Result<(), SendError> {
            self.start_send(to, clip, Arc::default())
                .recv_timeout(LONG)
                .unwrap()
        }

        fn start_send(
            &self,
            to: &PeerId,
            clip: Outgoing,
            cancel: Arc<AtomicBool>,
        ) -> mpsc::Receiver<Result<(), SendError>> {
            let (tell, told) = mpsc::channel();
            send(&self.peers, to, clip, cancel, move |r| {
                tell.send(r).unwrap();
            });
            told
        }

        /// Sends formats as they are, without any of our own rules.
        fn send_raw(&self, to: &Machine, port: u16, formats: &[Format]) -> Result<(), SyncError> {
            self.send_over(TcpStream::connect(here(port)).unwrap(), to, formats)
        }

        fn send_over(
            &self,
            stream: impl Read + Write,
            to: &Machine,
            formats: &[Format],
        ) -> Result<(), SyncError> {
            let to = Peer {
                name: "other".to_string(),
                public: to.peers.identity().public(),
            };
            hoardling_sync::send(stream, self.peers.identity(), &to, formats)
        }
    }

    /// Two machines that know each other, the second one listening.
    fn pair_of() -> (
        Machine,
        PeerId,
        Machine,
        PeerId,
        Listener,
        mpsc::Receiver<Received>,
    ) {
        let (desk, laptop) = (machine(), machine());
        let (listener, got) = laptop.listen();
        let to = desk.knows(&laptop, listener.port());
        let from = laptop.knows(&desk, 1);
        (desk, to, laptop, from, listener, got)
    }

    fn here(port: u16) -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, port))
    }

    fn format(name: &str, data: &[u8]) -> Format {
        Format {
            name: name.to_string(),
            data: data.to_vec(),
        }
    }

    fn inbox(folder: &Path) -> Inbox {
        Inbox {
            folder: folder.to_path_buf(),
            private: AtomicBool::new(false),
        }
    }

    fn clip(formats: &[Format]) -> Outgoing {
        Outgoing {
            clip: Capture {
                formats: formats.to_vec(),
                source_app: None,
                at: 0,
                origin: Origin::default(),
            },
            apps: vec![app_in_history(Some("notes.exe"))],
            wipe: false,
            received: false,
            by_hand: true,
        }
    }

    fn clip_of_files(paths: &[&Path]) -> Outgoing {
        let uris: Vec<String> = paths.iter().map(|path| to_uri(path)).collect();
        clip(&[format(FILE_LIST, uris.join("\r\n").as_bytes())])
    }

    fn text(text: &str) -> Outgoing {
        clip(&[format("text/plain", text.as_bytes())])
    }

    fn all() -> Kinds {
        Kinds {
            text: true,
            images: true,
            files: true,
        }
    }

    fn send_kinds(m: &Machine, id: &PeerId, send: Kinds) {
        let mut switches = m.peers.switches(id);
        switches.send = send;
        m.peers.set_switches(id, switches);
    }

    fn receive_kinds(m: &Machine, id: &PeerId, receive: Kinds) {
        let mut switches = m.peers.switches(id);
        switches.receive = receive;
        m.peers.set_switches(id, switches);
    }

    /// Why clips were refused since the last look, none of which was taken.
    fn refusals(got: &mpsc::Receiver<Received>) -> Vec<Refusal> {
        got.try_iter().map(|r| r.clip.err().unwrap()).collect()
    }

    fn free_port() -> u16 {
        let socket = TcpListener::bind(here(0)).unwrap();
        socket.local_addr().unwrap().port()
    }

    fn refuses(port: u16) -> bool {
        matches!(
            TcpStream::connect(here(port)),
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused
        )
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn nothing_listens_before_start_or_after_stop() {
        let m = machine();
        let port = free_port();
        assert!(refuses(port));
        let listener = listen(port, m.peers.clone(), m.folder(), |_| {}).unwrap();
        assert_eq!(listener.port(), port);
        let mut open = TcpStream::connect(here(port)).unwrap();
        assert!(listen(port, m.peers.clone(), m.folder(), |_| {}).is_err());

        let started = Instant::now();
        listener.stop();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(refuses(port));
        open.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        match open.read(&mut [0]) {
            Ok(count) => assert_eq!(count, 0),
            Err(e) => assert_eq!(e.kind(), io::ErrorKind::ConnectionReset),
        }
        drop(listen(port, m.peers.clone(), m.folder(), |_| {}).unwrap());
        assert!(refuses(port));
    }

    #[test]
    fn stop_does_not_wait_for_busy_places() {
        let m = machine();
        let (listener, _got) = m.listen();
        let _busy: Vec<TcpStream> = (0..10)
            .map(|_| TcpStream::connect(here(listener.port())).unwrap())
            .collect();
        thread::sleep(Duration::from_millis(200));
        let (port, started) = (listener.port(), Instant::now());
        listener.stop();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(refuses(port));
    }

    #[test]
    fn paired_machine_gets_the_clip() {
        let (desk, to, _laptop, from, _listener, got) = pair_of();
        let sent = clip(&[
            format("text/html", b"<b>hej</b>"),
            format("private-format", b"C:\\secret"),
            format("text/plain", "hej 日本".as_bytes()),
        ]);
        assert_eq!(desk.send(&to, sent), Ok(()));
        let received = got.recv_timeout(LONG).unwrap();
        assert_eq!(received.from, from);
        let clip = received.clip.unwrap();
        assert_eq!(clip.source_app, None);
        assert!(clip.at > 1_700_000_000_000);
        assert_eq!(
            clip.formats,
            [
                format("text/plain", "hej 日本".as_bytes()),
                format("text/html", b"<b>hej</b>"),
            ]
        );
    }

    #[test]
    fn unpaired_machine_is_refused() {
        let (desk, to, laptop, from, _listener, got) = pair_of();
        laptop.peers.remove(&from);
        assert_eq!(desk.send(&to, text("hello")), Err(SendError::WrongKey));
        assert!(got.try_recv().is_err());

        desk.peers.remove(&to);
        assert_eq!(
            desk.send(&to, text("hello")),
            Err(SendError::NotAllowed(WhyNot::NotPaired))
        );
    }

    #[test]
    fn excluded_app_opens_no_connection() {
        let (desk, laptop) = (machine(), machine());
        let socket = TcpListener::bind(here(0)).unwrap();
        socket.set_nonblocking(true).unwrap();
        let to = desk.knows(&laptop, socket.local_addr().unwrap().port());

        let mut from_app = text("hunter2");
        from_app.apps = vec![app_in_history(Some("KeePass.exe"))];
        let mut wiped = text("hunter2");
        wiped.wipe = true;
        let other = clip(&[format("private-format", b"x")]);
        let gone = clip(&[format(FILE_LIST, b"file:///no/such/file")]);
        for (clip, why) in [
            (from_app, WhyNot::App),
            (wiped, WhyNot::Wipe),
            (other, WhyNot::Kind(Kind::Other)),
            (gone, WhyNot::Unreadable),
        ] {
            assert_eq!(desk.send(&to, clip), Err(SendError::NotAllowed(why)));
        }
        let accepted = socket.accept();
        assert!(matches!(accepted, Err(e) if e.kind() == io::ErrorKind::WouldBlock));

        // The same listener does see a clip that may go.
        let cancel = Arc::new(AtomicBool::new(false));
        let told = desk.start_send(&to, text("hello"), cancel.clone());
        thread::sleep(Duration::from_millis(300));
        // Kept open, or the send could end by itself before it is cancelled.
        let _open = socket.accept().unwrap();
        cancel.store(true, Ordering::Relaxed);
        assert_eq!(told.recv_timeout(LONG), Ok(Err(SendError::Cancelled)));
    }

    #[test]
    fn unreachable_refused_and_wrong_key_read_differently() {
        let (desk, laptop, stranger) = (machine(), machine(), machine());
        let to = desk.knows(&laptop, free_port());
        assert_eq!(desk.send(&to, text("hello")), Err(SendError::Refused));

        let (listener, _got) = stranger.listen();
        desk.knows(&laptop, listener.port());
        assert_eq!(desk.send(&to, text("hello")), Err(SendError::WrongKey));

        // The system takes the connection, and then nobody says anything.
        let silent = TcpListener::bind(here(0)).unwrap();
        desk.knows(&laptop, silent.local_addr().unwrap().port());
        assert_eq!(desk.send(&to, text("hello")), Err(SendError::NoAnswer));

        assert_eq!(
            unreached(io::ErrorKind::HostUnreachable),
            SendError::NotFound
        );
        assert_eq!(
            unreached(io::ErrorKind::NetworkUnreachable),
            SendError::NotFound
        );
        assert_eq!(unreached(io::ErrorKind::TimedOut), SendError::NoAnswer);
    }

    #[test]
    fn cancel_ends_a_send() {
        let (desk, laptop) = (machine(), machine());
        let silent = TcpListener::bind(here(0)).unwrap();
        let to = desk.knows(&laptop, silent.local_addr().unwrap().port());
        let cancel = Arc::new(AtomicBool::new(false));
        let told = desk.start_send(&to, text("hello"), cancel.clone());
        assert!(told.recv_timeout(Duration::from_millis(300)).is_err());
        cancel.store(true, Ordering::Relaxed);
        let result = told.recv_timeout(Duration::from_secs(1));
        assert_eq!(result, Ok(Err(SendError::Cancelled)));
    }

    /// Counts the bytes that pass in both directions. After `most` of them it waits until the
    /// other end of the channel is gone.
    struct Stalls {
        stream: TcpStream,
        passed: Arc<AtomicUsize>,
        most: usize,
        until: mpsc::Receiver<()>,
    }

    impl Stalls {
        fn pass(
            &mut self,
            step: impl FnOnce(&mut TcpStream) -> io::Result<usize>,
        ) -> io::Result<usize> {
            if self.passed.load(Ordering::Relaxed) >= self.most {
                let _ = self.until.recv();
            }
            let count = step(&mut self.stream)?;
            self.passed.fetch_add(count, Ordering::Relaxed);
            Ok(count)
        }
    }

    impl Read for Stalls {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.pass(|s| s.read(buf))
        }
    }

    impl Write for Stalls {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.pass(|s| s.write(buf))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Ends a send while the other machine no longer reads, and gives its result.
    fn end_half_way(end: impl FnOnce(&Machine, &PeerId, &AtomicBool)) -> Result<(), SendError> {
        let (desk, laptop) = (machine(), machine());
        let socket = TcpListener::bind(here(0)).unwrap();
        let to = desk.knows(&laptop, socket.local_addr().unwrap().port());
        let known = [Peer {
            name: "desk".to_string(),
            public: desk.peers.identity().public(),
        }];
        let (go_on, until) = mpsc::channel();
        let receiving = thread::spawn(move || {
            let stream = Stalls {
                stream: socket.accept().unwrap().0,
                passed: Arc::default(),
                most: 200_000,
                until,
            };
            hoardling_sync::receive(stream, laptop.peers.identity(), &known, MAX_BYTES).is_ok()
        });
        let cancel = Arc::new(AtomicBool::new(false));
        let large = "x".repeat(32 << 20);
        let told = desk.start_send(&to, text(&large), cancel.clone());
        assert!(told.recv_timeout(Duration::from_secs(1)).is_err());
        end(&desk, &to, &cancel);
        let result = told.recv_timeout(Duration::from_secs(1));
        drop(go_on);
        assert!(!receiving.join().unwrap());
        result.unwrap()
    }

    #[test]
    fn cancel_ends_a_send_that_is_half_done() {
        let result = end_half_way(|_, _, cancel| cancel.store(true, Ordering::Relaxed));
        assert_eq!(result, Err(SendError::Cancelled));
    }

    #[test]
    fn cancel_ends_reading_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        fs::write(&path, vec![b'x'; 3 * PART as usize]).unwrap();
        for (least, whole) in [(1, false), (2, false), (9, true)] {
            let asked = AtomicUsize::new(0);
            let stopped = || asked.fetch_add(1, Ordering::Relaxed) >= least;
            assert_eq!(read_file(&path, MAX_BYTES, &stopped).is_ok(), whole);
        }
        let (desk, laptop) = (machine(), machine());
        let to = desk.knows(&laptop, 1);
        let cancel = Arc::new(AtomicBool::new(true));
        let told = desk.start_send(&to, clip_of_files(&[&path]), cancel);
        assert_eq!(told.recv_timeout(LONG), Ok(Err(SendError::Cancelled)));
    }

    #[test]
    fn removing_a_machine_ends_what_is_sent_to_it() {
        let result = end_half_way(|desk, to, _| desk.peers.remove(to));
        assert_eq!(result, Err(SendError::NotAllowed(WhyNot::NotPaired)));
    }

    #[test]
    fn sender_waits_while_the_clip_is_taken_in() {
        let (desk, laptop) = (machine(), machine());
        laptop.knows(&desk, 1);
        let on = |_: Received| thread::sleep(SILENCE + Duration::from_secs(1));
        let listener = listen(0, laptop.peers.clone(), laptop.folder(), on).unwrap();
        let to = desk.knows(&laptop, listener.port());
        assert_eq!(desk.send(&to, text("hello")), Ok(()));
    }

    #[test]
    fn public_address_is_refused() {
        for (ip, local) in [
            ("10.1.2.3", true),
            ("172.16.0.1", true),
            ("172.32.0.1", false),
            ("192.168.255.1", true),
            ("169.254.7.7", true),
            ("127.0.0.1", true),
            ("100.63.255.255", false),
            ("100.64.0.1", true),
            ("100.127.255.255", true),
            ("100.128.0.0", false),
            ("8.8.8.8", false),
            ("0.0.0.0", false),
            ("255.255.255.255", false),
            ("::1", true),
            ("fe80::1", true),
            ("fd00::1", true),
            ("2001:db8::1", false),
            ("::ffff:192.168.1.1", true),
            ("::ffff:8.8.8.8", false),
        ] {
            assert_eq!(is_local(ip.parse().unwrap()), local, "{ip}");
        }

        let (desk, laptop) = (machine(), machine());
        let to = desk.knows(&laptop, 1);
        let public: SocketAddr = "203.0.113.1:80".parse().unwrap();
        let laptop = desk.peers.find(&to).unwrap().peer();
        desk.peers.add(laptop, public);
        let refused = SendError::NotAllowed(WhyNot::PublicAddress);
        assert_eq!(desk.send(&to, text("hello")), Err(refused));

        let (tell, told) = mpsc::channel();
        let done = move |r| tell.send(r).unwrap();
        join_pair(
            &desk.peers,
            "desk",
            &new_code(),
            public,
            Arc::default(),
            done,
        );
        let result = told.recv_timeout(LONG).unwrap();
        assert!(matches!(result, Err(PairError::Net(e)) if e == refused));
    }

    #[test]
    fn strangers_do_not_keep_a_paired_machine_out() {
        let (desk, to, _laptop, _, listener, got) = pair_of();
        let silent = || TcpStream::connect(here(listener.port())).unwrap();
        let mut open: Vec<TcpStream> = Vec::new();
        for _ in 0..3 {
            open.extend((0..30).map(|_| silent()));
            let started = Instant::now();
            assert_eq!(desk.send(&to, text("hello")), Ok(()));
            assert!(started.elapsed() < Duration::from_secs(2));
        }
        assert_eq!(got.try_iter().count(), 3);
    }

    #[test]
    fn oldest_stranger_has_to_go() {
        let shared = Arc::new(Shared::default());
        let ip = |n: u8| IpAddr::from([10, 0, 0, n]);
        let here =
            |guests: &[Guest]| -> Vec<bool> { guests.iter().map(|g| !g.put_out()).collect() };

        let same: Vec<Guest> = (0..3).map(|_| shared.admit(ip(1))).collect();
        assert_eq!(here(&same), [false, true, true]);
        // The others have an address each, so that all places are taken.
        let mut all: Vec<Guest> = (2..8).map(|n| shared.admit(ip(n))).collect();
        assert!(here(&same)[1] && here(&all).iter().all(|here| *here));
        all.push(shared.admit(ip(8)));
        assert_eq!(here(&same), [false, false, true]);

        // One that has shown who it is does not count, and stays.
        let id = PeerId::from(&Peer {
            name: String::new(),
            public: [7; 32],
        });
        assert!(same[2].take_place(id));
        all.push(shared.admit(ip(9)));
        assert!(here(&all).iter().all(|here| *here));
        all.push(shared.admit(ip(10)));
        assert!(here(&same)[2] && !here(&all)[0]);
    }

    #[test]
    fn paired_machine_that_waits_is_no_stranger() {
        let shared = Arc::new(Shared::default());
        let ip = |n: u8| IpAddr::from([10, 0, 0, n]);
        let id = PeerId::from(&Peer {
            name: String::new(),
            public: [7; 32],
        });
        let first = shared.admit(ip(1));
        assert!(first.take_place(id));
        thread::scope(|s| {
            let second = shared.admit(ip(1));
            let waiting = s.spawn(move || second.take_place(id));
            thread::sleep(Duration::from_millis(100));
            let _strangers: Vec<Guest> = (0..30).map(|n| shared.admit(ip(n / 3))).collect();
            // Only one of them waits, so that a machine cannot fill the memory with them.
            let started = Instant::now();
            assert!(!shared.admit(ip(1)).take_place(id));
            assert!(started.elapsed() < Duration::from_secs(1));
            assert!(!waiting.is_finished());
            drop(first);
            assert!(waiting.join().unwrap());
        });
    }

    /// Two machines send. While the first clip is in the callback, the second is complete and
    /// waits. `end` gets the second machine, and nothing may arrive once it has returned.
    fn end_while_one_waits(end: impl FnOnce(&Peers, &PeerId, Listener) + Send) {
        let (desk, tower, laptop) = (machine(), machine(), machine());
        let (tell, got) = mpsc::channel();
        let (go_on, until) = mpsc::channel::<()>();
        let on = move |r: Received| {
            if r.clip.is_ok() {
                tell.send(r.from).unwrap();
                let _ = until.recv();
            }
        };
        let listener = listen(0, laptop.peers.clone(), laptop.folder(), on).unwrap();
        let port = listener.port();
        let ids = [&desk, &tower].map(|m| laptop.knows(m, 1));

        let _first = desk.start_send(&desk.knows(&laptop, port), text("one"), Arc::default());
        assert!(got.recv_timeout(LONG).unwrap() == ids[0]);
        let to = tower.knows(&laptop, port);
        let second = tower.start_send(&to, text("two"), Arc::default());
        assert!(second.recv_timeout(Duration::from_millis(500)).is_err());

        thread::scope(|s| {
            let ending = s.spawn(|| end(&laptop.peers, &ids[1], listener));
            thread::sleep(Duration::from_millis(300));
            drop(go_on);
            ending.join().unwrap();
        });
        assert!(got.recv_timeout(Duration::from_millis(500)).is_err());
        assert!(second.recv_timeout(LONG).unwrap().is_err());
    }

    #[test]
    fn nothing_arrives_after_stop() {
        end_while_one_waits(|_, _, listener| listener.stop());
    }

    #[test]
    fn nothing_arrives_from_a_removed_machine() {
        let mut kept = None;
        end_while_one_waits(|peers, id, listener| {
            peers.remove(id);
            kept = Some(listener);
        });
    }

    #[test]
    fn nothing_arrives_once_its_switch_is_off() {
        let mut kept = None;
        end_while_one_waits(|peers, id, listener| {
            let mut switches = peers.switches(id);
            switches.receive.text = false;
            peers.set_switches(id, switches);
            kept = Some(listener);
        });
    }

    #[test]
    fn a_callback_can_remove_its_machine_and_stop() {
        let (desk, laptop) = (machine(), machine());
        let from = laptop.knows(&desk, 1);
        let (hand_over, listener) = mpsc::channel::<Listener>();
        let (tell, told) = mpsc::channel();
        let peers = laptop.peers.clone();
        let on = move |r: Received| {
            peers.set_switches(&r.from, peers.switches(&r.from));
            peers.remove(&r.from);
            listener.recv().unwrap().stop();
            tell.send(r.from).unwrap();
        };
        let listener = listen(0, laptop.peers.clone(), laptop.folder(), on).unwrap();
        let to = desk.knows(&laptop, listener.port());
        hand_over.send(listener).unwrap();
        let sending = desk.start_send(&to, text("hello"), Arc::default());
        assert!(told.recv_timeout(Duration::from_secs(5)).unwrap() == from);
        // The clip was kept, so sending it again would give it twice.
        assert_eq!(sending.recv_timeout(LONG), Ok(Ok(())));
    }

    #[test]
    fn paired_machine_has_one_place_until_it_is_removed() {
        let (desk, to, laptop, from, listener, got) = pair_of();
        let tower = machine();
        laptop.knows(&tower, 1);
        let removed = || laptop.peers.remove(&from);
        let turned_off = || receive_kinds(&laptop, &from, Kinds::default());
        for end in [&removed as &(dyn Fn() + Sync), &turned_off] {
            laptop.knows(&desk, 1);
            receive_kinds(&laptop, &from, all());
            let stream = TcpStream::connect(here(listener.port())).unwrap();
            let mut same = stream.try_clone().unwrap();
            let (go_on, until) = mpsc::channel();
            let passed = Arc::new(AtomicUsize::new(0));
            let half = Stalls {
                stream,
                passed: passed.clone(),
                most: 200_000,
                until,
            };
            thread::scope(|s| {
                let clip = [format("text/plain", &[b'x'; 500_000])];
                let (desk, laptop) = (&desk, &laptop);
                let holding = s.spawn(move || desk.send_over(half, laptop, &clip));
                while passed.load(Ordering::Relaxed) < 200_000 {
                    thread::sleep(Duration::from_millis(5));
                }
                let to_laptop = tower.knows(laptop, listener.port());
                assert_eq!(tower.send(&to_laptop, text("tower")), Ok(()));
                assert_eq!(desk.send(&to, text("desk")), Err(SendError::Refused));

                end();
                let wait = Some(Duration::from_secs(1));
                same.set_read_timeout(wait).unwrap();
                match same.read(&mut [0]) {
                    Ok(count) => assert_eq!(count, 0),
                    Err(e) => assert_eq!(e.kind(), io::ErrorKind::ConnectionReset),
                }
                drop(go_on);
                assert!(holding.join().unwrap().is_err());
            });
            assert_eq!(got.try_iter().count(), 1);
        }
        laptop.knows(&desk, 1);
        receive_kinds(&laptop, &from, all());
        assert_eq!(desk.send(&to, text("again")), Ok(()));
    }

    #[test]
    fn switches_are_looked_at_before_a_clip_is_read() {
        let (desk, _, laptop, from, listener, got) = pair_of();
        let large = vec![b'x'; 32 << 20];
        let only = |text, images, files| Kinds {
            text,
            images,
            files,
        };
        for (name, receive, most, kind) in [
            ("text/plain", only(false, false, false), 1000, None),
            (
                "text/plain",
                only(false, true, true),
                16 << 20,
                Some(Kind::Text),
            ),
            (
                "text/html",
                only(false, false, true),
                16 << 20,
                Some(Kind::Text),
            ),
            (
                "image/png",
                only(true, false, true),
                16 << 20,
                Some(Kind::Image),
            ),
            (
                "file:a",
                only(true, true, false),
                16 << 20,
                Some(Kind::Files),
            ),
        ] {
            receive_kinds(&laptop, &from, receive);
            let passed = Arc::new(AtomicUsize::new(0));
            let stream = Stalls {
                stream: TcpStream::connect(here(listener.port())).unwrap(),
                passed: passed.clone(),
                most: usize::MAX,
                until: mpsc::channel().1,
            };
            let sent = desk.send_over(stream, &laptop, &[format(name, &large)]);
            assert!(matches!(sent, Err(SyncError::Closed)), "{sent:?}");
            let passed = passed.load(Ordering::Relaxed);
            assert!(passed < most, "{name}: {passed}");
            assert_eq!(
                refusals(&got),
                kind.map(Refusal::KindOff).as_slice(),
                "{name}"
            );
        }
        // Text without plain text travels beside many pictures from a browser.
        receive_kinds(&laptop, &from, only(false, true, false));
        let picture = [format("text/html", b"<img>"), format("image/png", b"dots")];
        desk.send_raw(&laptop, listener.port(), &picture).unwrap();
        assert_eq!(got.try_iter().count(), 1);
    }

    #[test]
    fn clip_of_no_known_kind_is_refused_without_a_word() {
        let (desk, _, laptop, from, listener, got) = pair_of();
        receive_kinds(&laptop, &from, all());
        let sent = desk.send_raw(&laptop, listener.port(), &[format("private", b"x")]);
        assert!(matches!(sent, Err(SyncError::Closed)), "{sent:?}");
        assert_eq!(refusals(&got), []);
    }

    #[test]
    fn stranger_who_sends_byte_by_byte_is_put_out() {
        let (_desk, _, _laptop, _, listener, _got) = pair_of();
        let mut slow = TcpStream::connect(here(listener.port())).unwrap();
        slow.set_nodelay(true).unwrap();
        let started = Instant::now();
        slow.write_all(&[1, 0]).unwrap();
        while slow.write_all(&[1]).is_ok() {
            assert!(started.elapsed() < Duration::from_secs(8));
            thread::sleep(Duration::from_millis(100));
        }
        assert!(started.elapsed() > Duration::from_secs(4));
    }

    #[test]
    fn switches_apply_to_the_next_clip() {
        let (desk, to, laptop, from, _listener, got) = pair_of();
        assert_eq!(desk.send(&to, text("one")), Ok(()));
        assert_eq!(got.try_iter().count(), 1);

        let no_text = Kinds {
            text: false,
            ..all()
        };
        receive_kinds(&laptop, &from, no_text);
        assert_eq!(desk.send(&to, text("two")), Err(SendError::Refused));
        assert_eq!(refusals(&got), [Refusal::KindOff(Kind::Text)]);
        receive_kinds(&laptop, &from, Kinds::default());
        assert_eq!(desk.send(&to, text("three")), Err(SendError::Refused));
        assert_eq!(got.try_iter().count(), 0);

        receive_kinds(&laptop, &from, all());
        assert_eq!(desk.send(&to, text("four")), Ok(()));
        assert_eq!(got.try_iter().count(), 1);

        send_kinds(&desk, &to, no_text);
        assert_eq!(
            desk.send(&to, text("five")),
            Err(SendError::NotAllowed(WhyNot::Kind(Kind::Text)))
        );
    }

    #[test]
    fn picture_beside_text_follows_its_own_switch() {
        let (desk, to, laptop, from, _listener, got) = pair_of();
        let both = [format("text/plain", b"cells"), format("image/png", b"dots")];
        let only_text = Kinds {
            text: true,
            ..Kinds::default()
        };
        let sent = |formats: &[Format]| {
            assert_eq!(desk.send(&to, clip(formats)), Ok(()));
            got.recv_timeout(LONG).unwrap().clip.unwrap().formats
        };
        assert_eq!(sent(&both), both);
        receive_kinds(&laptop, &from, only_text);
        assert_eq!(sent(&both), both[..1]);
        receive_kinds(&laptop, &from, all());
        send_kinds(&desk, &to, only_text);
        assert_eq!(sent(&both), both[..1]);
    }

    #[test]
    fn what_is_turned_off_meanwhile_stays_here() {
        let (desk, to, _laptop, ..) = pair_of();
        let both = [format("text/plain", b"cells"), format("image/png", b"dots")];
        let c = clip(&[]);
        let now = |send| {
            send_kinds(&desk, &to, send);
            still_allowed(&desk.peers.switches(&to), Kind::Text, &c, both.to_vec())
        };
        assert_eq!(now(all()), Ok(both.to_vec()));
        let mut kinds = all();
        kinds.images = false;
        assert_eq!(now(kinds), Ok(both[..1].to_vec()));
        kinds.text = false;
        assert_eq!(now(kinds), Err(WhyNot::Kind(Kind::Text)));

        let file = vec![format("file:a", b"1")];
        let sw = desk.peers.switches(&to);
        assert_eq!(still_allowed(&sw, Kind::Files, &c, file.clone()), Ok(file));
    }

    #[test]
    fn files_arrive_in_the_folder() {
        let (desk, to, laptop, from, _listener, got) = pair_of();
        let (one, two) = (desk.dir.path().join("a b"), desk.dir.path().join("å#"));
        for (dir, data) in [(&one, b"first"), (&two, b"other")] {
            fs::create_dir(dir).unwrap();
            fs::write(dir.join("rapport 100%.tar.gz"), data).unwrap();
        }
        let uris = [&one, &two].map(|dir| to_uri(&dir.join("rapport 100%.tar.gz")));
        let list = format!("# copied\r\n{}\r\n{}\r\n", uris[0], uris[1]);
        let files = || {
            clip(&[
                format(FILE_LIST, list.as_bytes()),
                format("text/plain", b"where it was"),
            ])
        };

        let folder = laptop.folder();
        assert_eq!(desk.send(&to, files()), Err(SendError::Refused));
        assert_eq!(refusals(&got), [Refusal::KindOff(Kind::Files)]);
        receive_kinds(&laptop, &from, all());
        assert_eq!(desk.send(&to, text("hello")), Ok(()));
        got.recv_timeout(LONG).unwrap();
        assert!(!folder.exists());

        assert_eq!(desk.send(&to, files()), Ok(()));
        let formats = got.recv_timeout(LONG).unwrap().clip.unwrap().formats;
        assert_eq!(formats.len(), 1);
        assert_eq!(formats[0].name, FILE_LIST);
        let list = String::from_utf8(formats[0].data.clone()).unwrap();
        let paths: Vec<PathBuf> = list.lines().map(|uri| to_path(uri).unwrap()).collect();
        assert_eq!(
            paths,
            [
                folder.join("rapport 100%.tar.gz"),
                folder.join("rapport 100%.tar (2).gz"),
            ]
        );
        assert_eq!(fs::read(&paths[0]).unwrap(), b"first");
        assert_eq!(fs::read(&paths[1]).unwrap(), b"other");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        #[cfg(windows)]
        for path in [&folder, &paths[0]] {
            let (count, shown) = crate::peers::tests::entries(path);
            assert_eq!(count, 1, "{shown}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn file_named_by_a_number_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("my notes.txt");
        fs::write(&path, "hello").unwrap();
        let script = format!(
            "ObjC.import('Foundation'); $.NSURL.fileURLWithPath('{}').fileReferenceURL.absoluteString.js",
            path.display()
        );
        let out = std::process::Command::new("osascript")
            .args(["-l", "JavaScript", "-e", &script])
            .output()
            .unwrap();
        let uri = String::from_utf8(out.stdout).unwrap();
        assert!(uri.starts_with("file:///.file/id="), "{uri}");
        let files = read_files(&[format(FILE_LIST, uri.as_bytes())], &|| false);
        assert_eq!(files, Err(WhyNot::Unreadable));
    }

    #[test]
    fn folders_and_huge_files_stay_here() {
        let (desk, to, _laptop, _, _listener, _got) = pair_of();
        let send = |path: &Path| desk.send(&to, clip_of_files(&[path]));
        let why = |why| Err(SendError::NotAllowed(why));
        assert_eq!(send(desk.dir.path()), why(WhyNot::Unreadable));
        let huge = desk.dir.path().join("huge");
        fs::File::create(&huge)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert_eq!(send(&huge), why(WhyNot::TooLarge));
        let large = text(&"x".repeat(MAX_BYTES as usize));
        assert_eq!(desk.send(&to, large), why(WhyNot::TooLarge));
    }

    #[test]
    fn number_of_files_has_a_limit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        fs::write(&file, "x").unwrap();
        let read = |count| {
            let c = clip_of_files(&vec![file.as_path(); count]);
            read_files(&c.clip.formats, &|| false)
        };
        assert_eq!(read(1000).unwrap().len(), 1000);
        assert_eq!(read(1001), Err(WhyNot::TooManyFiles));
    }

    #[test]
    fn received_name_cannot_leave_the_folder() {
        for (name, safe) in [
            ("notes.txt", "notes.txt"),
            ("../../evil.txt", "evil.txt"),
            ("..\\..\\evil.txt", "evil.txt"),
            ("/etc/passwd", "passwd"),
            ("C:\\Windows\\evil.dll", "evil.dll"),
            ("C:evil.dll", "C_evil.dll"),
            ("notes.txt:hidden", "notes.txt_hidden"),
            ("..", "file"),
            ("", "file"),
            ("a/", "file"),
            (" . ", "file"),
            (".zshenv", "zshenv"),
            ("evil.exe. . ", "evil.exe"),
            ("a\0b\nc\u{7f}.txt", "abc.txt"),
            ("fdp\u{202e}txt.exe", "fdptxt.exe"),
            ("fdp\u{61c}txt.exe", "fdptxt.exe"),
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("aux .tar.gz", "_aux .tar.gz"),
            ("com1.txt", "_com1.txt"),
            ("LPT².txt", "_LPT².txt"),
            ("COM10.txt", "COM10.txt"),
            ("console.txt", "console.txt"),
            ("naïve 日本.txt", "naïve 日本.txt"),
        ] {
            assert_eq!(safe_name(name), safe, "{name:?}");
        }
        for long in [
            "日".repeat(300) + ".txt",
            [".", "x"].map(|c| c.repeat(300)).concat(),
        ] {
            assert!(safe_name(&long).len() <= MAX_FILE_NAME);
        }
        assert!(safe_name(&("日".repeat(300) + ".txt")).ends_with("日.txt"));
        let cut_at_a_dot = format!("{}. .{}", "x".repeat(198), "y".repeat(40));
        assert_eq!(safe_name(&cut_at_a_dot), "x".repeat(198));

        let (desk, _, laptop, from, listener, got) = pair_of();
        receive_kinds(&laptop, &from, all());
        let folder = laptop.folder();
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("passwd"), "mine").unwrap();
        let before = names_in(laptop.dir.path());
        let absolute = laptop.dir.path().join("absolute").display().to_string();
        let hostile = [
            "file:../up",
            "file:..\\down",
            "file:/etc/passwd",
            &format!("file:{absolute}"),
            "file:..",
        ]
        .map(|name| format(name, b"theirs"));
        desk.send_raw(&laptop, listener.port(), &hostile).unwrap();
        let formats = got.recv_timeout(LONG).unwrap().clip.unwrap().formats;
        assert_eq!(formats[0].data.split(|&b| b == b'\n').count(), 5);
        assert_eq!(names_in(laptop.dir.path()), before);
        let expect = ["absolute", "down", "file", "passwd", "passwd (2)", "up"];
        assert_eq!(names_in(&folder), expect);
        assert_eq!(fs::read(folder.join("passwd")).unwrap(), b"mine");
    }

    #[test]
    fn paths_from_another_machine_are_refused() {
        let (desk, _, laptop, from, listener, got) = pair_of();
        receive_kinds(&laptop, &from, all());
        let share = format(FILE_LIST, b"file://evil.example/share/x");
        let plain = format("text/plain", b"hello");
        for formats in [vec![share.clone()], vec![share.clone(), plain.clone()]] {
            let sent = desk.send_raw(&laptop, listener.port(), &formats);
            assert!(matches!(sent, Err(SyncError::Closed)), "{sent:?}");
        }
        assert!(got.try_recv().is_err());

        let shell = format("Shell IDList Array", b"\\\\evil.example\\share");
        let formats = [plain.clone(), shell, plain.clone()];
        desk.send_raw(&laptop, listener.port(), &formats).unwrap();
        assert_eq!(
            got.recv_timeout(LONG).unwrap().clip.unwrap().formats,
            [plain]
        );
    }

    #[test]
    fn half_saved_files_are_removed_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("taken");
        for n in 1..=MAX_SAME_NAME {
            let name = match n {
                1 => path.clone(),
                _ => dir.path().join(format!("taken ({n})")),
            };
            fs::write(name, "").unwrap();
        }
        let files = [format("file:new", b"1"), format("file:taken", b"2")];
        let saved = save_files(&inbox(dir.path()), &files, &|| false);
        assert_eq!(saved, Err(Refusal::NotSaved));
        assert_eq!(names_in(dir.path()).len(), MAX_SAME_NAME as usize);
    }

    #[test]
    fn stop_ends_saving_and_leaves_nothing() {
        let large = vec![b'x'; 5 << 20];
        for files in [
            vec![format("file:a", b""); 9],
            vec![format("file:a", &large), format("file:b", &large)],
        ] {
            let dir = tempfile::tempdir().unwrap();
            let asked = AtomicUsize::new(0);
            let stopped = || asked.fetch_add(1, Ordering::Relaxed) >= 5;
            assert!(save_files(&inbox(dir.path()), &files, &stopped).is_err());
            assert!(names_in(dir.path()).is_empty());
            assert!(asked.into_inner() < 8);
        }
    }

    #[test]
    fn many_files_of_one_name_are_numbered() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a (3).txt"), "mine").unwrap();
        let mut files = vec![format("file:a.txt", b""); 3];
        files.push(format("file:A.TXT", b""));
        save_files(&inbox(dir.path()), &files, &|| false).unwrap();
        let expect = ["A (5).TXT", "a (2).txt", "a (3).txt", "a (4).txt", "a.txt"];
        assert_eq!(names_in(dir.path()), expect);
        assert_eq!(fs::read(dir.path().join("a (3).txt")).unwrap(), b"mine");
    }

    #[test]
    fn folder_for_files_has_a_limit() {
        let (desk, _, laptop, from, listener, got) = pair_of();
        receive_kinds(&laptop, &from, all());
        let folder = laptop.folder();
        fs::create_dir(&folder).unwrap();
        let old = fs::File::create(folder.join("old")).unwrap();
        old.set_len(MAX_FOLDER - 3 * BLOCK).unwrap();
        drop(old);
        let send = |files: &[Format]| desk.send_raw(&laptop, listener.port(), files);
        let (small, large) = (format("file:small", b"x"), format("file:large", &[1; 9000]));
        send(&[small.clone(), small.clone()]).unwrap();
        assert!(got.recv_timeout(LONG).unwrap().clip.is_ok());

        let before = names_in(&folder);
        for files in [vec![large], vec![small.clone(), small.clone()]] {
            assert!(matches!(send(&files), Err(SyncError::Closed)));
            let refused = got.recv_timeout(LONG).unwrap().clip.err().unwrap();
            assert_eq!(refused, Refusal::FolderFull);
            assert!(refused.to_string().contains("2 GB"));
            assert_eq!(names_in(&folder), before);
        }
        send(std::slice::from_ref(&small)).unwrap();
        assert!(matches!(send(&[small]), Err(SyncError::Closed)));
    }

    #[test]
    fn folder_can_be_given_from_where_the_app_was_started() {
        let (desk, laptop) = (machine(), machine());
        let from = laptop.knows(&desk, 1);
        receive_kinds(&laptop, &from, all());
        let dir = tempfile::tempdir_in(".").unwrap();
        let folder = Path::new(dir.path().file_name().unwrap()).join("received");
        let (tell, got) = mpsc::channel();
        let on = move |r| tell.send(r).unwrap();
        let listener = listen(0, laptop.peers.clone(), folder.clone(), on).unwrap();
        desk.send_raw(&laptop, listener.port(), &[format("file:a", b"1")])
            .unwrap();
        let clip = got.recv_timeout(LONG).unwrap().clip.unwrap();
        let path = to_path(std::str::from_utf8(&clip.formats[0].data).unwrap()).unwrap();
        assert_eq!(path, std::path::absolute(folder.join("a")).unwrap());
        assert_eq!(fs::read(path).unwrap(), b"1");
    }

    #[test]
    fn folder_is_counted_in_full_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        for (name, size) in [("a", 0), ("b", 9000)] {
            fs::write(dir.path().join(name), vec![0; size]).unwrap();
        }
        fs::create_dir(dir.path().join("c")).unwrap();
        assert_eq!(held_by(dir.path(), &|| false).unwrap(), BLOCK + 9000);
        assert!(held_by(dir.path(), &|| true).is_err());
        assert!(held_by(&dir.path().join("a"), &|| false).is_err());

        // Without the right to enter it, the names can be listed but not looked at.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let rights = |mode| fs::Permissions::from_mode(mode);
            fs::set_permissions(dir.path(), rights(0o600)).unwrap();
            let held = held_by(dir.path(), &|| false);
            let root = fs::metadata(dir.path().join("a")).is_ok();
            fs::set_permissions(dir.path(), rights(0o700)).unwrap();
            assert_eq!(held.is_ok(), root);
        }
    }

    #[test]
    fn refusal_names_the_cause() {
        let no_place = io::Error::from_raw_os_error(NO_PLACE_FOR_MARKS);
        for (e, refusal) in [
            (io::ErrorKind::StorageFull.into(), Refusal::DriveFull),
            (io::ErrorKind::QuotaExceeded.into(), Refusal::DriveFull),
            (io::ErrorKind::PermissionDenied.into(), Refusal::NotSaved),
            (io::ErrorKind::NotFound.into(), Refusal::NotSaved),
            (no_place, Refusal::NoMark),
        ] {
            assert_eq!(not_marked(&e), refusal, "{e}");
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs a drive with exFAT, and its path in HOARDLING_EXFAT"]
    fn drive_without_access_lists_takes_no_files() {
        let drive = std::env::var("HOARDLING_EXFAT").unwrap();
        let dir = tempfile::tempdir_in(drive).unwrap();
        let saved = save_files(&inbox(dir.path()), &[format("file:a", b"1")], &|| false);
        assert_eq!(saved, Err(Refusal::NotPrivate));
        assert!(names_in(dir.path()).is_empty());
    }

    #[test]
    fn folder_that_is_there_already_is_made_private() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        crate::peers::tests::icacls(dir.path(), &["/grant", "*S-1-1-0:(OI)(CI)R"]);
        let folder = dir.path().join("in");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("old"), "mine").unwrap();
        #[cfg(unix)]
        let private = {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
            || fs::metadata(&folder).unwrap().permissions().mode() & 0o777 == 0o700
        };
        #[cfg(windows)]
        let private = || {
            let paths = [folder.clone(), folder.join("old")];
            paths
                .iter()
                .all(|path| crate::peers::tests::entries(path).0 == 1)
        };
        assert!(!private());
        // Windows goes through every file for this, so it must not happen while a clip waits.
        let laptop = machine();
        let (tell, got) = mpsc::channel();
        let on = move |r| tell.send(r).unwrap();
        let listener = listen(0, laptop.peers.clone(), folder.clone(), on).unwrap();
        let desk = machine();
        laptop.knows(&desk, 1);
        let to = desk.knows(&laptop, listener.port());
        assert_eq!(desk.send(&to, text("hello")), Ok(()));
        got.recv_timeout(LONG).unwrap();
        assert!(private());
        assert_eq!(names_in(&folder), ["old"]);
    }

    // The person may have linked it to a folder that others use too.
    #[test]
    fn a_link_in_place_of_the_folder_takes_no_files() {
        let dir = tempfile::tempdir().unwrap();
        let (other, link) = (dir.path().join("other"), dir.path().join("received"));
        fs::create_dir(&other).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&other, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&other, &link).unwrap();
        #[cfg(unix)]
        let rights = || {
            std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&other).unwrap().permissions())
        };
        #[cfg(windows)]
        let rights = || crate::peers::tests::icacls(&other, &[]);
        let before = rights();
        let saved = save_files(&inbox(&link), &[format("file:a", b"1")], &|| false);
        assert_eq!(saved, Err(Refusal::Link));
        assert!(names_in(&other).is_empty());
        assert_eq!(rights(), before);
    }

    // Another program can put it there between two files.
    #[test]
    fn a_link_that_comes_after_the_first_file_takes_none_either() {
        let dir = tempfile::tempdir().unwrap();
        let (other, received) = (dir.path().join("other"), dir.path().join("received"));
        fs::create_dir(&other).unwrap();
        let inbox = inbox(&received);
        save_files(&inbox, &[format("file:a", b"1")], &|| false).unwrap();
        fs::rename(&received, dir.path().join("away")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&other, &received).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&other, &received).unwrap();
        let saved = save_files(&inbox, &[format("file:x.dll", b"2")], &|| false);
        assert_eq!(saved, Err(Refusal::Link));
        assert!(names_in(&other).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_on_a_drive_that_ignores_owners_takes_no_files() {
        let drive = crate::peers::tests::Image::new("ExFAT", "off");
        let saved = save_files(&inbox(&drive.path()), &[format("file:a", b"1")], &|| false);
        assert_eq!(saved, Err(Refusal::NotPrivate));
    }

    #[test]
    fn files_that_act_when_seen_are_refused() {
        for (name, refused) in [
            ("evil.lnk", true),
            ("evil.LNK", true),
            ("evil.url", true),
            ("evil.scf", true),
            ("evil.pif", true),
            ("evil.library-ms", true),
            ("evil.searchConnector-ms", true),
            ("evil.search-ms", true),
            ("evil.theme", true),
            ("evil.themepack", true),
            ("evil.deskthemepack", true),
            ("evil.website", true),
            ("evil.appref-ms", true),
            ("evil.settingcontent-ms", true),
            ("evil.shb", true),
            ("evil.xnk", true),
            ("desktop.ini", true),
            ("Autorun.inf", true),
            ("evil.lnk. . ", true),
            ("evil.lnk:", true),
            ("evil.lnk::$DATA", true),
            ("desktop.ini:x:$DATA", true),
            ("desktop.ini .:x", true),
            (" desktop.ini", true),
            ("..\\evil.lnk", true),
            ("C:evil.lnk", true),
            ("evil.l\u{200e}nk", true),
            ("evil.ln\u{212a}", true),
            (&format!("{}.lnk{}", "x".repeat(196), "y".repeat(40)), true),
            (&format!("{}.lnk.{}", "x".repeat(195), "y".repeat(40)), true),
            ("evil.lnk.txt", false),
            ("my desktop.ini", false),
            ("autorun.inf.txt", false),
            ("lnk", false),
            ("notes.txt:evil.lnk:x", false),
            ("rapport.pdf", false),
        ] {
            assert_eq!(acts_when_seen(name), refused, "{name:?}");
        }

        let (desk, to, laptop, from, listener, got) = pair_of();
        receive_kinds(&laptop, &from, all());
        let files = [
            format("file:good.txt", b"1"),
            format("file:Evil.Lnk ", b"2"),
        ];
        let sent = desk.send_raw(&laptop, listener.port(), &files);
        assert!(matches!(sent, Err(SyncError::Closed)), "{sent:?}");
        let clip = got.recv_timeout(LONG).unwrap().clip;
        assert_eq!(clip.err(), Some(Refusal::FileKind));
        assert!(!laptop.folder().exists());

        let link = desk.dir.path().join("Evil.Lnk");
        fs::write(&link, "").unwrap();
        let sent = desk.send(&to, clip_of_files(&[&link]));
        assert_eq!(sent, Err(SendError::NotAllowed(WhyNot::FileKind)));
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn received_files_are_marked() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("in här");
        let files = [format("file:setup å.exe", b"MZ"), format("file:empty", b"")];
        save_files(&inbox(&folder), &files, &|| false).unwrap();
        assert_eq!(fs::read(folder.join("setup å.exe")).unwrap(), b"MZ");
        for name in names_in(&folder) {
            let path = folder.join(name);
            #[cfg(windows)]
            {
                let mut zone = path.into_os_string();
                zone.push(":Zone.Identifier");
                let zone = fs::read_to_string(zone).unwrap();
                assert_eq!(zone, "[ZoneTransfer]\r\nZoneId=3\r\n");
            }
            #[cfg(target_os = "macos")]
            {
                let read = ["-p", "com.apple.quarantine"];
                let out = std::process::Command::new("xattr")
                    .args(read)
                    .arg(&path)
                    .output()
                    .unwrap();
                let mark = String::from_utf8(out.stdout).unwrap();
                assert!(mark.starts_with("0083;"), "{mark:?} {:?}", out.stderr);
                assert!(mark.contains(";Hoardling;"), "{mark:?}");
            }
        }
    }

    #[test]
    fn paths_and_uris_match() {
        let path = if cfg!(windows) {
            "C:\\a b\\é#%.txt"
        } else {
            "/a b/é#%.txt"
        };
        let uri = to_uri(Path::new(path));
        assert!(uri.starts_with("file:///"), "{uri}");
        assert!(uri.ends_with("a%20b/%C3%A9%23%25.txt"), "{uri}");
        assert_eq!(to_path(&uri), Some(path.into()));
        assert_eq!(
            to_path(&uri.replace("file:///", "FILE://localhost/")),
            Some(path.into())
        );
        for bad in [
            "",
            "file:",
            "file://",
            "http://a/b",
            "file:///%",
            "file:///%zz",
            "é",
        ] {
            assert_eq!(to_path(bad), None, "{bad}");
        }
        let share = to_path("file://server/share/a%20b");
        if cfg!(windows) {
            assert_eq!(share, Some("\\\\server\\share\\a b".into()));
            let uri = to_uri(Path::new("\\\\server\\share\\a b"));
            assert_eq!(uri, "file://server/share/a%20b");
        } else {
            assert_eq!(share, None);
        }
    }

    type Paired = Result<PeerId, PairError>;

    /// Offers with one code and joins with the other.
    fn try_pairing(desk: &Machine, laptop: &Machine, codes: [&str; 2]) -> (Paired, Paired) {
        let (tell, offered) = mpsc::channel();
        let done = move |r| tell.send(r).unwrap();
        let listener = offer_pair(&desk.peers, "desk", codes[0], || {}, done).unwrap();
        let (tell, joined) = mpsc::channel();
        let done = move |r| tell.send(r).unwrap();
        let to = here(listener.port());
        join_pair(&laptop.peers, "laptop", codes[1], to, Arc::default(), done);
        let results = (
            offered.recv_timeout(LONG).unwrap(),
            joined.recv_timeout(LONG).unwrap(),
        );
        assert!(refuses(listener.port()));
        results
    }

    #[test]
    fn pairing_adds_each_machine_to_the_other() {
        let (desk, laptop) = (machine(), machine());
        let code = new_code();
        let (offered, joined) = try_pairing(&desk, &laptop, [&code, &code]);
        for (m, other, id, name) in [
            (&desk, &laptop, offered.unwrap(), "laptop"),
            (&laptop, &desk, joined.unwrap(), "desk"),
        ] {
            let found = m.peers.find(&id).unwrap();
            assert_eq!(found.name, name);
            assert_eq!(found.peer().public, other.peers.identity().public());
            assert!(found.address == here(PORT));
        }
    }

    #[test]
    fn nothing_works_as_administrator() {
        let (desk, to_laptop, laptop, _, _listener, got) = pair_of();
        let code = new_code();
        let waiting = offer_pair(&desk.peers, "desk", &code, || {}, |_| {}).unwrap();

        ELEVATED.set(true);
        let elevated = SendError::NotAllowed(WhyNot::Elevated);
        assert_eq!(desk.send(&to_laptop, text("x")), Err(elevated));
        let (tell, joined) = mpsc::channel();
        let done = move |r: Paired| tell.send(r).unwrap();
        let to = here(waiting.port());
        join_pair(&laptop.peers, "laptop", &code, to, Arc::default(), done);
        let joined = joined.recv_timeout(LONG).unwrap();
        assert!(matches!(joined, Err(PairError::Net(why)) if why == elevated));
        let offered = offer_pair(&desk.peers, "desk", &code, || {}, |_| {});
        let started = listen(0, desk.peers.clone(), desk.folder(), |_| {});
        for refused in [offered.err(), started.err()] {
            assert_eq!(refused.unwrap().kind(), io::ErrorKind::PermissionDenied);
        }
        assert!(got.try_recv().is_err());

        ELEVATED.set(false);
        assert_eq!(desk.send(&to_laptop, text("x")), Ok(()));
    }

    #[test]
    fn one_wrong_code_ends_pairing() {
        let (desk, laptop) = (machine(), machine());
        let codes = ["12345678", "12345679"];
        let (offered, joined) = try_pairing(&desk, &laptop, codes);
        let closed = matches!(offered, Err(PairError::Sync(SyncError::Closed)));
        assert!(closed, "{offered:?}");
        let wrong = matches!(joined, Err(PairError::Sync(SyncError::WrongCode)));
        assert!(wrong, "{joined:?}");
        assert!(desk.peers.list().is_empty() && laptop.peers.list().is_empty());
    }

    #[test]
    fn pairing_can_be_called_off() {
        let m = machine();
        let (tell, told) = mpsc::channel();
        let again = tell.clone();
        let done = move |r: Paired| tell.send(r).unwrap();
        let listener = offer_pair(&m.peers, "desk", &new_code(), || {}, done).unwrap();
        let port = listener.port();
        listener.stop();
        assert!(refuses(port));
        assert!(told.try_recv().is_err());

        let done = move |r: Paired| again.send(r).unwrap();
        let listener = offer_pair(&m.peers, "desk", &new_code(), || {}, done).unwrap();
        let _silent = TcpStream::connect(here(listener.port())).unwrap();
        thread::sleep(Duration::from_millis(300));
        listener.stop();
        let result = told.recv_timeout(Duration::from_secs(1)).unwrap();
        let cancelled = matches!(result, Err(PairError::Net(SendError::Cancelled)));
        assert!(cancelled, "{result:?}");
    }

    #[test]
    fn code_can_be_hidden_once_somebody_has_connected() {
        let m = machine();
        let (tell, told) = mpsc::channel();
        let (give, port) = mpsc::channel();
        let end = tell.clone();
        let connected = move || tell.send(Some(refuses(port.recv().unwrap()))).unwrap();
        let done = move |_: Paired| end.send(None).unwrap();
        let listener = offer_pair(&m.peers, "desk", &new_code(), connected, done).unwrap();
        give.send(listener.port()).unwrap();
        assert!(told.recv_timeout(Duration::from_millis(200)).is_err());

        let somebody = TcpStream::connect(here(listener.port())).unwrap();
        let closed = told.recv_timeout(Duration::from_secs(5));
        assert_eq!(closed, Ok(Some(true)));
        drop(somebody);
        assert_eq!(told.recv_timeout(Duration::from_secs(5)), Ok(None));
    }

    // The interface drops the listener as soon as it hears the result.
    #[test]
    fn listener_can_be_stopped_from_its_own_callback() {
        let m = machine();
        let (hand_over, listener) = mpsc::channel::<Listener>();
        let (tell, told) = mpsc::channel();
        let done = move |_: Paired| {
            listener.recv().unwrap().stop();
            tell.send(()).unwrap();
        };
        let listener = offer_pair(&m.peers, "desk", "bad code", || {}, done).unwrap();
        let _stream = TcpStream::connect(here(listener.port())).unwrap();
        hand_over.send(listener).unwrap();
        told.recv_timeout(Duration::from_secs(3)).unwrap();
    }

    #[test]
    fn names_of_connections_are_made_fit_to_show() {
        let long = "x".repeat(500);
        let all = [
            ([192, 168, 1, 23], "Wi-Fi"),
            ([10, 0, 0, 14], " Ether\u{202e}net\r\n2 "),
            ([172, 16, 0, 1], &long),
            ([169, 254, 0, 1], "\u{200b} - "),
            ([127, 0, 0, 1], "lo"),
            ([203, 0, 113, 5], "Fibre"),
        ];
        let all = all.map(|(ip, name)| Address {
            ip: ip.into(),
            name: name.to_string(),
        });
        let shown = to_show(all.to_vec());
        let names: Vec<&str> = shown.iter().map(|one| &*one.name).collect();
        let cut = format!("{}\u{2026}", "x".repeat(39));
        assert_eq!(names, ["Wi-Fi", "Ethernet2", &cut, ""]);
        assert_eq!(shown[0].ip, all[0].ip);
    }

    #[test]
    fn own_addresses_are_local_ones() {
        let (listener, _got) = machine().listen();
        let own: Vec<IpAddr> = listener.addresses().iter().map(|a| a.ip.into()).collect();
        assert!(own.iter().all(|ip| is_local(*ip) && !ip.is_loopback()));
        // Choosing a route sends nothing.
        let probe = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        if probe.connect("192.0.2.1:9").is_ok() {
            let ip = probe.local_addr().unwrap().ip();
            assert_eq!(own.contains(&ip), is_local(ip));
        }
    }
}
