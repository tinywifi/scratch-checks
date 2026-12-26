use crate::cli::{self, Command, MAX_TEXT};
use crate::data_folder::{self, told};
use crate::health::OpenFolder;
use crate::startup::acts_elevated;
use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

const PROTOCOL: u8 = 1;

// Leaves room for the name of the command in front of the longest text.
const MAX_MESSAGE: usize = MAX_TEXT + 1024;

const RETRY: Duration = Duration::from_millis(20);

/// How long one message may take to send or to arrive.
const MESSAGE_LIMIT: Duration = Duration::from_secs(2);

/// How long a client waits for its turn. A stuck client can take two message
/// limits, and the one after it should still be served.
const TURN_LIMIT: Duration = Duration::from_secs(6);

const ANSWER_LIMIT: Duration = Duration::from_secs(10);

/// For commands that go through a whole file.
const FILE_ANSWER_LIMIT: Duration = Duration::from_secs(10 * 60);

/// What a command has to say, or why it failed.
pub type Answer = Result<Vec<u8>, String>;

pub enum Claim {
    First(Server),
    Running(Client),
}

pub struct Server(os::Server);

pub struct Client(os::Client);

/// What the callback of `listen` does after `quit`: whoever sent it learns that this process has
/// ended when the channel closes, and a start that comes meanwhile waits for that too.
pub fn wait_for_the_end() -> ! {
    loop {
        thread::park();
    }
}

/// Whether this process has more rights than the person's other programs. `acts_elevated` says what
/// it does not do then. Windows is asked once, so that everybody hears the same.
pub(crate) fn elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| counts_as_elevated(os::elevated(), env::args_os()))
}

fn counts_as_elevated(windows_says: bool, args: impl Iterator<Item = OsString>) -> bool {
    let restarted = matches!(cli::parse(args.skip(1)), Ok(Command::Elevated(..)));
    acts_elevated(windows_says, restarted)
}

/// Finds out whether a Hoardling with this data folder is already running, and
/// takes its place if not. The place is free again when the server is dropped
/// or the process ends. A folder has one instance even if its user is signed in
/// twice, on the screen and over remote desktop.
///
/// This makes the data folder and closes it to other accounts, so call it before anything
/// is read from there or written to it. An error means that nothing in it may be used. What
/// others could do is for the person, also if another Hoardling is running or the start fails later:
/// it may be told only this once. Do not call it for a folder that `history_place` refused.
///
/// The path is that of the folder without links. Use only this one from then on. Another
/// program could let a link lead elsewhere, and an elevated Hoardling would write there.
pub fn claim(dir: &Path) -> io::Result<(Claim, PathBuf, Option<OpenFolder>)> {
    let (dir, notice) = data_folder::prepare(dir)?;
    match os::claim(&dir) {
        Ok(claim) => Ok((claim, dir, notice)),
        Err(e) => Err(match &notice {
            Some(notice) => io::Error::new(e.kind(), format!("{e}. {}", told(notice))),
            None => e,
        }),
    }
}

/// The Hoardling that already runs with this data folder. Unlike `claim` it makes nothing, changes
/// nothing and refuses no folder. One that is only just starting may be missed.
pub fn running(dir: &Path) -> io::Result<Option<Client>> {
    // Written as `claim` does it.
    let dir = data_folder::resolve(dir).or_else(|_| std::path::absolute(dir))?;
    let client = os::client(&dir)?;
    match client.connect(Instant::now() + TURN_LIMIT) {
        Err(e) if os::nobody(&e) => Ok(None),
        // If it is busy, `send` waits for its turn.
        _ => Ok(Some(Client(client))),
    }
}

impl Server {
    /// Answers commands on a thread of its own, one after the other, for as
    /// long as the process runs. `control_on` is asked for every command, and
    /// `on` only sees the ones that are allowed. `on` holds up every later
    /// command, and since release builds abort on a panic, it must not panic.
    pub fn listen(
        self,
        control_on: impl Fn() -> bool + Send + 'static,
        on: impl Fn(Command) -> Answer + Send + 'static,
    ) -> io::Result<()> {
        let elevated = elevated();
        self.serve(move |command| {
            if allowed(&command, control_on(), elevated) {
                on(command)
            } else if elevated {
                Err("Hoardling runs as administrator and only takes show, hide and quit".into())
            } else {
                Err("Command line control is turned off in the settings of Hoardling".into())
            }
        })
    }

    fn serve(mut self, on: impl Fn(Command) -> Answer + Send + 'static) -> io::Result<()> {
        thread::Builder::new()
            .name("commands".into())
            .spawn(move || {
                loop {
                    let served = self.0.next(|stream| {
                        let _ = converse(stream, &on);
                    });
                    if served.is_err() {
                        thread::sleep(RETRY);
                    }
                }
            })
            .map(drop)
    }
}

/// A second start and the installer need the window and `quit`. Everything else
/// is open to any program of this user, so the user has to want that, and an
/// elevated Hoardling would lend those programs its rights.
fn allowed(command: &Command, control_on: bool, elevated: bool) -> bool {
    match command {
        Command::Start { .. } | Command::Show | Command::Hide => true,
        command if command.quits() => true,
        _ => control_on && !elevated,
    }
}

fn converse(stream: &mut os::Stream, on: &impl Fn(Command) -> Answer) -> io::Result<()> {
    stream.until = Instant::now() + MESSAGE_LIMIT;
    // Clients send nothing before they see this. One that gave up waiting has
    // left no command behind that would run later.
    stream.write_all(&[PROTOCOL])?;
    let answer = match read_message(stream) {
        Ok((name, argument)) => match String::from_utf8(argument) {
            Ok(argument) => run(&name, argument, on),
            Err(_) => Err(nonsense().to_string()),
        },
        Err(e) if e.kind() == io::ErrorKind::InvalidData => Err(e.to_string()),
        Err(e) => return Err(e),
    };
    stream.until = Instant::now() + MESSAGE_LIMIT;
    let answer = answer.and_then(|bytes| {
        if fits("ok", &bytes) {
            Ok(bytes)
        } else {
            Err("this is longer than 64 MB, which is too long to print. \
                 Write the clip to a file with hoardling export --id <id> <file>"
                .into())
        }
    });
    match &answer {
        Ok(bytes) => write_message(stream, "ok", bytes),
        Err(text) => write_message(stream, "error", text.as_bytes()),
    }
}

fn run(name: &str, argument: String, on: &impl Fn(Command) -> Answer) -> Answer {
    let command = Command::from_parts(name, argument)?;
    catch_unwind(AssertUnwindSafe(|| on(command)))
        .unwrap_or_else(|_| Err("Hoardling could not finish this command".into()))
}

impl Client {
    /// Hands a command to the Hoardling that is running and waits for its
    /// answer.
    pub fn send(&self, command: &Command) -> io::Result<Answer> {
        match self.exchange(command) {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Err(io::Error::new(
                e.kind(),
                "Hoardling ended before it could answer",
            )),
            done => done,
        }
    }

    fn exchange(&self, command: &Command) -> io::Result<Answer> {
        let argument = command.argument().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "the name of the file is not valid text",
            )
        })?;
        let mut stream = self.connect()?;
        // Its window would open where the person who asked cannot see it.
        if matches!(command, Command::Start { .. } | Command::Show) && self.0.is_elsewhere(&stream)
        {
            return Ok(Err(
                "Hoardling is already running in another session of this user".into(),
            ));
        }
        let mut version = [0];
        stream.read_exact(&mut version)?;
        if version != [PROTOCOL] {
            return Err(io::Error::other("another version of Hoardling is running"));
        }
        stream.until = Instant::now() + MESSAGE_LIMIT;
        write_message(&mut stream, command.name(), argument.as_bytes())?;

        stream.until = Instant::now()
            + match command {
                Command::Compact
                | Command::ExportClip(..)
                | Command::Export(_)
                | Command::Import(_)
                | Command::Backup(_) => FILE_ANSWER_LIMIT,
                _ => ANSWER_LIMIT,
            };
        match read_message(&mut stream) {
            Ok((word, bytes)) if word == "ok" => Ok(Ok(bytes)),
            Ok((_, bytes)) => Ok(Err(String::from_utf8_lossy(&bytes).into_owned())),
            // It may be gone before its answer is out.
            Err(e) if command.quits() && e.kind() == io::ErrorKind::UnexpectedEof => {
                Ok(Ok(Vec::new()))
            }
            Err(e) => Err(e),
        }
    }

    fn connect(&self) -> io::Result<os::Stream> {
        let until = Instant::now() + TURN_LIMIT;
        loop {
            match self.0.connect(until) {
                Err(e) if os::not_ready(&e) => {
                    time_left(until)?;
                    thread::sleep(RETRY);
                }
                done => return done,
            }
        }
    }
}

// A message is its length in four bytes, a word, a line break and the rest.
// The word is the name of the command, or "ok" or "error" in an answer.
fn write_message(to: &mut impl Write, word: &str, rest: &[u8]) -> io::Result<()> {
    if !fits(word, rest) {
        return Err(too_long());
    }
    let length = word.len() + 1 + rest.len();
    let mut start = (length as u32).to_le_bytes().to_vec();
    start.extend_from_slice(word.as_bytes());
    start.push(b'\n');
    to.write_all(&start)?;
    to.write_all(rest)
}

fn fits(word: &str, rest: &[u8]) -> bool {
    word.len() + 1 + rest.len() <= MAX_MESSAGE
}

/// The rest is read into a buffer of its own, so that a large answer is in
/// memory only once.
fn read_message(from: &mut impl Read) -> io::Result<(String, Vec<u8>)> {
    let mut length = [0; 4];
    from.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_MESSAGE {
        return Err(too_long());
    }
    let mut from = from.take(length as u64);
    let mut word = String::new();
    loop {
        // No word is longer than this.
        if from.limit() == 0 || word.len() > 16 {
            return Err(nonsense());
        }
        let mut byte = [0];
        from.read_exact(&mut byte)?;
        match byte[0] {
            b'\n' => break,
            byte if byte.is_ascii() => word.push(byte.into()),
            _ => return Err(nonsense()),
        }
    }
    // Grows with what arrives, not with what was announced.
    let mut rest = Vec::new();
    let announced = from.limit();
    from.read_to_end(&mut rest)?;
    if (rest.len() as u64) < announced {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok((word, rest))
}

fn nonsense() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the message makes no sense")
}

fn too_long() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the message is too long")
}

fn timed_out() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "Hoardling did not answer in time, it may be busy",
    )
}

/// In milliseconds and never 0, or an error once the time is up.
fn time_left(until: Instant) -> io::Result<u32> {
    match until.checked_duration_since(Instant::now()) {
        Some(left) if !left.is_zero() => Ok(left.as_millis() as u32 + 1),
        _ => Err(timed_out()),
    }
}

#[cfg(unix)]
#[path = "instance/unix.rs"]
mod os;

#[cfg(windows)]
#[path = "instance/windows.rs"]
mod os;

#[cfg(test)]
mod tests {
    use super::*;
    use hoardling_core::ClipId;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::sync::{Arc, Barrier, mpsc};

    pub fn first(dir: &Path) -> Server {
        match claim(dir).unwrap().0 {
            Claim::First(server) => server,
            Claim::Running(_) => panic!("somebody else was first"),
        }
    }

    pub fn running(dir: &Path) -> Client {
        match claim(dir).unwrap().0 {
            Claim::First(_) => panic!("nobody was first"),
            Claim::Running(client) => client,
        }
    }

    pub fn echo(command: Command) -> Answer {
        Ok(format!("{command:?}").into_bytes())
    }

    // A connection whose other side has said hello, for messages that
    // `Client::send` would never write.
    fn greeted(client: &Client) -> os::Stream {
        let mut stream = client.connect().unwrap();
        let mut version = [0];
        stream.read_exact(&mut version).unwrap();
        assert_eq!(version, [PROTOCOL]);
        stream
    }

    #[test]
    fn second_start_reaches_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let (tell, told) = mpsc::channel();
        first(dir.path())
            .serve(move |command| {
                let answer = match command {
                    Command::Search(_) => Err("nothing found".to_string()),
                    _ => Ok("line\nline".into()),
                };
                tell.send(command).unwrap();
                answer
            })
            .unwrap();

        let second = running(dir.path());
        let start = Command::Start { hidden: false };
        assert_eq!(second.send(&start).unwrap(), Ok("line\nline".into()));
        assert_eq!(told.recv().unwrap(), start);

        let add = Command::Add("a\nb\0c \u{1f980}".repeat(100_000));
        assert!(second.send(&add).unwrap().is_ok());
        assert!(told.recv().unwrap() == add);

        let search = Command::Search("x".into());
        let answer = running(dir.path()).send(&search).unwrap();
        assert_eq!(answer, Err("nothing found".into()));
    }

    #[test]
    fn only_the_window_and_quit_are_always_allowed() {
        let file = || std::env::temp_dir().join("clips");
        let always = [
            Command::Start { hidden: false },
            Command::Start { hidden: true },
            Command::Show,
            Command::Hide,
            Command::Quit,
            Command::QuitForUpdate,
        ];
        let controlled = [
            Command::Pause,
            Command::Resume,
            Command::Copy(1),
            Command::Paste(1),
            Command::Add("x".into()),
            Command::Search("x".into()),
            Command::List,
            Command::Print(ClipId(1)),
            Command::Compact,
            Command::ExportClip(ClipId(1), file()),
            Command::Export(file()),
            Command::Import(file()),
            Command::Backup(file()),
        ];
        for control_on in [false, true] {
            for elevated in [false, true] {
                for command in &always {
                    assert!(allowed(command, control_on, elevated), "{command:?}");
                }
                for command in &controlled {
                    let want = control_on && !elevated;
                    assert_eq!(allowed(command, control_on, elevated), want, "{command:?}");
                }
            }
        }
    }

    #[test]
    fn a_restarted_copy_counts_as_elevated_whatever_windows_says() {
        let folder = std::env::temp_dir().into_os_string();
        let args = |args: &[&str]| {
            let program = OsString::from("hoardling");
            let args = args.iter().map(OsString::from);
            [program].into_iter().chain(args).collect::<Vec<_>>()
        };
        let restarted = args(&["--elevated", folder.to_str().unwrap(), "42"]);
        assert!(counts_as_elevated(false, restarted.into_iter()));
        assert!(!counts_as_elevated(false, args(&["--hidden"]).into_iter()));
        assert!(counts_as_elevated(true, args(&[]).into_iter()));
    }

    #[test]
    fn a_command_that_is_not_allowed_never_reaches_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let (tell, told) = mpsc::channel();
        let control = Arc::new(AtomicBool::new(false));
        let control_on = Arc::clone(&control);
        first(dir.path())
            .listen(
                move || control_on.load(Relaxed),
                move |command| {
                    tell.send(command).unwrap();
                    Ok(Vec::new())
                },
            )
            .unwrap();
        let client = running(dir.path());

        assert!(client.send(&Command::Paste(1)).unwrap().is_err());
        assert!(client.send(&Command::Quit).unwrap().is_ok());
        // Turning it on counts at once, but never for an elevated copy, which
        // is what the Windows runner tests.
        control.store(true, Relaxed);
        let answer = client.send(&Command::Paste(2)).unwrap();
        assert_eq!(answer.is_err(), elevated());

        let mut want = vec![Command::Quit];
        want.extend(answer.is_ok().then_some(Command::Paste(2)));
        assert_eq!(told.try_iter().collect::<Vec<_>>(), want);
    }

    #[test]
    fn a_start_during_the_first_ones_start_waits_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let server = first(dir.path());
        let client = running(dir.path());
        let sent = thread::spawn(move || client.send(&Command::Show));
        thread::sleep(Duration::from_millis(300));
        server.serve(echo).unwrap();
        assert_eq!(sent.join().unwrap().unwrap(), Ok("show".into()));
    }

    #[test]
    fn only_one_of_many_starts_is_first() {
        let dir = tempfile::tempdir().unwrap();
        for _ in 0..20 {
            let gate = Barrier::new(8);
            let claims: Vec<Claim> = thread::scope(|scope| {
                let starts: Vec<_> = (0..8)
                    .map(|_| {
                        scope.spawn(|| {
                            gate.wait();
                            claim(dir.path()).unwrap().0
                        })
                    })
                    .collect();
                starts.into_iter().map(|s| s.join().unwrap()).collect()
            });
            let firsts = claims.iter().filter(|c| matches!(c, Claim::First(_)));
            assert_eq!(firsts.count(), 1);
        }
    }

    #[test]
    fn each_folder_has_its_own_instance() {
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join("one");
        let _one = first(&one);
        let _two = first(&dir.path().join("two"));
        // The same folder, written another way.
        running(&one.join("..").join("one"));
    }

    #[test]
    fn a_first_that_ended_makes_room() {
        let dir = tempfile::tempdir().unwrap();
        drop(first(dir.path()));
        first(dir.path()).serve(echo).unwrap();
        let answer = running(dir.path()).send(&Command::Hide).unwrap();
        assert_eq!(answer, Ok("hide".into()));
    }

    // Setup sends `quit` and waits until Hoardling has ended.
    #[test]
    fn a_running_one_is_found_whatever_became_of_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        assert!(super::running(&data).unwrap().is_none());
        assert!(!data.exists());
        let server = first(&data);
        server.serve(echo).unwrap();
        let quit = || {
            let client = super::running(&data).unwrap().expect("nobody was found");
            assert_eq!(client.send(&Command::Quit).unwrap(), Ok("quit".into()));
        };
        quit();

        crate::data_folder::tests::open_up(&data);
        // As in a folder that others share, so every start is refused.
        std::fs::write(data.join("holiday.jpg"), "sea").unwrap();
        assert!(claim(&data).is_err());
        quit();
        let access = crate::data_folder::tests::of(&data);
        assert_eq!(access, hoardling_sys::volume::Access::Open);
    }

    #[test]
    fn oversized_message_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        first(dir.path()).serve(echo).unwrap();
        let client = running(dir.path());

        let error = client
            .send(&Command::Add("a".repeat(MAX_MESSAGE)))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);

        let mut stream = greeted(&client);
        let length = MAX_MESSAGE as u32 + 1;
        stream.write_all(&length.to_le_bytes()).unwrap();
        let (word, text) = read_message(&mut stream).unwrap();
        assert_eq!(word, "error");
        let text = String::from_utf8(text).unwrap();
        assert!(text.contains("too long"), "{text}");
        drop(stream);

        assert!(client.send(&Command::Show).unwrap().is_ok());
    }

    #[test]
    fn nonsense_does_not_reach_the_app() {
        let dir = tempfile::tempdir().unwrap();
        first(dir.path())
            .serve(|command| panic!("{command:?} got through"))
            .unwrap();
        let client = running(dir.path());
        for message in [
            &b"show"[..],
            b"\xff\xfe\n",
            b"later\n",
            b"copy\n0",
            b"export\nrelative",
        ] {
            let mut stream = greeted(&client);
            let length = message.len() as u32;
            stream.write_all(&length.to_le_bytes()).unwrap();
            stream.write_all(message).unwrap();
            let (word, text) = read_message(&mut stream).unwrap();
            assert_eq!(word, "error", "{message:?}");
            let text = String::from_utf8(text).unwrap();
            assert!(!text.contains("could not finish"), "{message:?}");
        }
        let mut stream = greeted(&client);
        stream.write_all(&[0xff; 100]).unwrap();
        let (word, _) = read_message(&mut stream).unwrap();
        assert_eq!(word, "error");
    }

    #[test]
    fn a_slow_client_does_not_shut_out_the_next() {
        let dir = tempfile::tempdir().unwrap();
        first(dir.path()).serve(echo).unwrap();
        let client = running(dir.path());
        let mut slow = greeted(&client);
        // One byte at a time, so no single wait is ever long.
        thread::spawn(move || {
            while slow.write_all(&[1]).is_ok() {
                thread::sleep(Duration::from_millis(400));
            }
        });
        assert_eq!(client.send(&Command::Show).unwrap(), Ok("show".into()));
    }

    #[test]
    fn a_client_that_gave_up_is_not_obeyed_later() {
        let dir = tempfile::tempdir().unwrap();
        let server = first(dir.path());
        let client = running(dir.path());
        let started = Instant::now();
        let error = client.send(&Command::Paste(1)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < TURN_LIMIT + Duration::from_secs(2));

        let (tell, told) = mpsc::channel();
        server
            .serve(move |command| {
                tell.send(command).unwrap();
                Ok(Vec::new())
            })
            .unwrap();
        client.send(&Command::Show).unwrap().unwrap();
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [Command::Show]);
    }

    #[test]
    fn a_late_turn_leaves_time_to_send() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = first(dir.path());
        let client = running(dir.path());
        thread::spawn(move || {
            server.0.next(|stream| {
                thread::sleep(TURN_LIMIT - Duration::from_millis(500));
                stream.until = Instant::now() + TURN_LIMIT;
                stream.write_all(&[PROTOCOL]).unwrap();
                thread::sleep(Duration::from_secs(1));
                read_message(stream).unwrap();
                write_message(stream, "ok", b"").unwrap();
            })
        });
        // More than the system keeps for a reader that is not there yet.
        let add = Command::Add("x".repeat(8 * 1024 * 1024));
        assert!(client.send(&add).unwrap().is_ok());
    }

    // A clip that is printed to a program which stops reading, or ends.
    #[test]
    fn a_large_answer_nobody_reads_is_given_up() {
        let dir = tempfile::tempdir().unwrap();
        first(dir.path())
            .serve(|command| match command {
                Command::Print(_) => Ok(vec![7; 8 * 1024 * 1024]),
                command => echo(command),
            })
            .unwrap();
        let client = running(dir.path());
        let print = b"print\n1";
        for hang_up in [true, false] {
            let mut stream = greeted(&client);
            let length = print.len() as u32;
            stream.write_all(&length.to_le_bytes()).unwrap();
            stream.write_all(print).unwrap();
            let held = (!hang_up).then_some(stream);
            assert_eq!(client.send(&Command::Show).unwrap(), Ok("show".into()));
            drop(held);
        }
        let answer = client.send(&Command::Print(ClipId(1))).unwrap().unwrap();
        assert_eq!(answer.len(), 8 * 1024 * 1024);
    }

    #[test]
    fn an_answer_too_long_to_send_says_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        first(dir.path())
            .serve(|_| Ok(vec![0; MAX_MESSAGE]))
            .unwrap();
        let answer = running(dir.path()).send(&Command::Print(ClipId(1)));
        let message = answer.unwrap().unwrap_err();
        assert!(message.contains("export --id"), "{message}");
    }

    #[test]
    fn a_panic_in_one_command_does_not_end_the_server() {
        let dir = tempfile::tempdir().unwrap();
        first(dir.path())
            .serve(|command| match command {
                Command::Pause => panic!("a bug in one command"),
                command => echo(command),
            })
            .unwrap();
        let client = running(dir.path());
        assert!(client.send(&Command::Pause).unwrap().is_err());
        assert_eq!(client.send(&Command::Show).unwrap(), Ok("show".into()));
    }

    #[test]
    fn quitting_before_the_answer_is_no_error() {
        let dir = tempfile::tempdir().unwrap();
        let mut server = first(dir.path());
        let client = running(dir.path());
        thread::spawn(move || {
            for _ in 0..2 {
                let _ = server.0.next(|stream| {
                    stream.until = Instant::now() + Duration::from_millis(500);
                    stream.write_all(&[PROTOCOL]).unwrap();
                    read_message(stream).unwrap();
                });
            }
        });
        assert_eq!(client.send(&Command::Quit).unwrap(), Ok(Vec::new()));
        let error = client.send(&Command::Show).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }
}
