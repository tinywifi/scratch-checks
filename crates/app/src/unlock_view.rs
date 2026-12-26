//! What the screen for unlocking and encryption shows, without a window.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use hoardling_core::lock::{self, DbKey, Found, LockError};
use hoardling_core::{Error, Store};

use crate::lang::Lang;

/// The same as `UnlockPage` in the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Locked,
    Shut,
    Readable,
    Aside,
    Home,
    KeyLost,
    On,
    Change,
    Off,
    Running,
    Message,
}

/// What asks for the person instead of the password.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reader {
    TouchId,
    WindowsHello,
}

impl Reader {
    /// How the system calls it, in every language.
    pub fn name(self) -> &'static str {
        match self {
            Reader::TouchId => "Touch ID",
            Reader::WindowsHello => "Windows Hello",
        }
    }

    fn say(self, lang: &Lang, key: &str) -> String {
        let part = match self {
            Reader::TouchId => "touch-id",
            Reader::WindowsHello => "windows-hello",
        };
        lang.say(&format!("unlock.presence.{part}.{key}"), &[])
    }
}

/// Why it did not work without the password. If the person said no, there is nothing to tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Login,
    ReaderNotNow,
    /// What it kept does not open the history any more.
    ReaderGone,
    Reader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenedBy {
    Password,
    Login,
    Reader,
}

/// Why no password opens the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shut {
    KeyMissing,
    KeyDamaged,
    KeyDoesNotFit,
    Newer,
    InUse,
    Full,
    Damaged,
    Unreadable,
}

impl Shut {
    /// `None` if only the password or the kept key was wrong, so that the page stays. No arm for all
    /// the others, here and below: a new error cannot go without words.
    pub fn after(error: &LockError) -> Option<Self> {
        Some(match error {
            LockError::WrongPassword | LockError::WrongKey => return None,
            LockError::KeyDoesNotFit => Self::KeyDoesNotFit,
            LockError::KeyFileMissing => Self::KeyMissing,
            LockError::KeyFileDamaged => Self::KeyDamaged,
            LockError::InUse | LockError::Busy => Self::InUse,
            LockError::DriveFull => Self::Full,
            LockError::Damaged => Self::Damaged,
            LockError::Db(_) | LockError::Io(_) | LockError::CopyFailed | LockError::OnlyALink => {
                Self::Unreadable
            }
        })
    }

    /// After `clean_up`. Never one that offers a new history: the only copy of
    /// the old one may still wait under another name, and beside a new one the next `clean_up` would
    /// delete it.
    fn after_clean_up(error: &LockError) -> Self {
        match error {
            LockError::InUse | LockError::Busy => Self::InUse,
            LockError::DriveFull => Self::Full,
            _ => Self::Unreadable,
        }
    }

    /// After `use_readable_copy`. `None` if the copy is unfinished or damaged, so that the page stays,
    /// with `Facts::copy_failed`.
    pub fn after_copy(error: &LockError) -> Option<Self> {
        match error {
            LockError::CopyFailed | LockError::Damaged => None,
            error => Some(Self::after_clean_up(error)),
        }
    }

    /// Only where the history itself or its key is broken. An error while reading proves neither.
    pub fn offers_new(self) -> bool {
        matches!(
            self,
            Self::KeyMissing | Self::KeyDamaged | Self::KeyDoesNotFit | Self::Damaged
        )
    }

    fn key(self) -> &'static str {
        match self {
            Self::KeyMissing => "shut.key-missing",
            Self::KeyDamaged => "shut.key-damaged",
            Self::KeyDoesNotFit => "shut.key-does-not-fit",
            Self::Newer => "shut.newer",
            Self::InUse => "shut.in-use",
            Self::Full => "shut.full",
            Self::Damaged => "shut.damaged",
            Self::Unreadable => "shut.unreadable",
        }
    }
}

/// What is known about a history that a new one would replace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Old {
    Unknown,
    Readable,
    /// It is encrypted and its key is at hand, so the new one is encrypted with it too.
    SameKey,
}

/// How a failure left the history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Left {
    pub is_open: bool,
    /// The key file is lost, or its password is damaged and nothing else in it opens the history. While
    /// this is true the store must not be dropped, and quitting has to be asked about.
    pub last_key: bool,
    /// The history itself is not there, as after its drive was pulled out.
    pub is_away: bool,
}

impl Left {
    const OPEN: Self = Self {
        is_open: true,
        last_key: false,
        is_away: false,
    };

    /// `key` is the one of the store, which has it also while the history did not open again. If
    /// nobody can tell, it counts as the last. To be asked again directly before a store is dropped,
    /// because the page can have been there for hours.
    pub fn of(history: &Path, key: Option<&DbKey>, is_open: bool) -> Self {
        let has_line = |line| matches!(line, Ok(Some(_)));
        let opens = |key: &DbKey| {
            lock::unlock_with_login(history, key.bytes()).is_ok()
                && (lock::check_key_file(history).is_ok()
                    || has_line(lock::login_blob(history))
                    || has_line(lock::presence_blob(history)))
        };
        Self {
            is_open,
            last_key: key.is_some_and(|key| !opens(key)),
            is_away: is_away(history),
        }
    }
}

fn is_away(history: &Path) -> bool {
    !history.try_exists().unwrap_or(false)
}

/// Why the encryption or the password was not changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failed {
    InUse,
    /// The drive has no room for a second history.
    NoRoom,
    /// The drive has no room for anything.
    Full,
    Damaged(Old),
    Copy,
    Link,
    Unexpected,
}

impl Failed {
    fn after(error: &LockError, old: Old) -> Self {
        match error {
            LockError::InUse | LockError::Busy => Self::InUse,
            LockError::DriveFull => Self::NoRoom,
            LockError::Damaged => Self::Damaged(old),
            LockError::CopyFailed => Self::Copy,
            LockError::OnlyALink => Self::Link,
            LockError::Db(_)
            | LockError::Io(_)
            | LockError::WrongPassword
            | LockError::WrongKey
            | LockError::KeyDoesNotFit
            | LockError::KeyFileMissing
            | LockError::KeyFileDamaged => Self::Unexpected,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::InUse => "fail.in-use",
            Self::NoRoom => "fail.full",
            Self::Full => "shut.full",
            Self::Damaged(_) => "fail.damaged",
            Self::Copy => "fail.copy",
            Self::Link => "fail.link",
            Self::Unexpected => "fail.unexpected",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Locked,
    /// The history is lost, and its key file is there.
    Gone,
    /// Both are lost.
    AllGone,
    Shut(Shut),
    /// Not encrypted although it was, as after a backup was put back.
    Readable,
    /// The question before a new history.
    Aside(Old),
    AsideFailed {
        /// The old one is open again.
        open: bool,
    },
    Home,
    /// The history is open, and after the program quits nobody can open it again.
    KeyLost,
    On,
    Change,
    Off,
    Encrypting,
    Decrypting,
    Encrypted,
    Decrypted {
        has_backups: bool,
    },
    PasswordChanged,
    PasswordUnsure,
    BackupsDeleted,
    /// How many could not be deleted.
    BackupsKept(u64),
    Failed(Failed, Left),
}

impl State {
    /// The question that a click on "Start a new history" leads to from here.
    pub fn question(self) -> Self {
        Self::Aside(match self {
            Self::Shut(Shut::KeyDoesNotFit) => Old::SameKey,
            Self::Failed(Failed::Damaged(old), _) => old,
            _ => Old::Unknown,
        })
    }
}

pub fn key_file(history: &Path) -> PathBuf {
    let mut name = history.as_os_str().to_owned();
    name.push(".key");
    name.into()
}

/// Whether this program has seen an encrypted history, so that one that lost its key file on the way is
/// not opened without a word. One value for as long as the program runs. Only the calls in which the
/// person chooses a history change it, so nobody has to remember to.
#[derive(Debug, Default)]
pub struct WasEncrypted(bool);

impl WasEncrypted {
    /// What there is to open now, and the error for the log if there was one. `None`: nothing has to
    /// be asked, open the history. For the start, for "Try again", and before anything that a click on
    /// the page of a locked or lost history does, because a backup can be back by then. This program
    /// must not have the history open, nor a closed store that has its last key.
    pub fn look(&mut self, history: &Path) -> (Option<State>, Option<LockError>) {
        let found = match lock::clean_up(history) {
            Ok(found) => found,
            Err(e) => return (Some(State::Shut(Shut::after_clean_up(&e))), Some(e)),
        };
        // If nobody can tell, better one question too many than clips that anyone can read.
        let has_key_file = || key_file(history).try_exists().unwrap_or(true);
        if found == Found::Plain && !self.0 && !has_key_file() {
            return (None, None);
        }
        self.0 = true;
        let state = match found {
            Found::Plain => match begins_readable(history) {
                Some(true) => return (Some(State::Readable), None),
                None => return (Some(State::AllGone), None),
                // Damaged, and what is missing below is the key file.
                Some(false) => State::Locked,
            },
            Found::Encrypted => State::Locked,
            Found::KeyOnly => State::Gone,
        };
        // No key is like this one, so `WrongKey` says that the file is whole. The line of the login may
        // be damaged in it: the password opens the history all the same.
        match lock::unlock_with_login(history, &[0; 32]) {
            Ok(_) | Err(LockError::WrongKey) => (Some(state), None),
            Err(e) => {
                // There is no password to ask for.
                let why = Shut::after(&e).unwrap_or(Shut::Unreadable);
                (Some(State::Shut(why)), Some(e))
            }
        }
    }

    /// `Store::set_aside`, for a new history that anyone can read. Returns the name of the old one.
    pub fn set_aside(&mut self, history: &Path) -> Result<PathBuf, Error> {
        let kept = Store::set_aside(history)?;
        self.0 = false;
        Ok(kept)
    }

    /// After every `encrypt` or `decrypt`. `None` if it was done and the history did not open again:
    /// `look` tells what comes next. With the last key there is no next, only another try.
    pub fn after_switch(
        &mut self,
        encrypts: bool,
        refused: Option<&LockError>,
        left: Left,
        has_backups: bool,
    ) -> Option<State> {
        // `start_anew` keeps an encrypted history that opens, and this one is damaged further inside.
        let old = if encrypts {
            Old::Readable
        } else {
            Old::Unknown
        };
        if let Some(error) = refused {
            return Some(State::Failed(Failed::after(error, old), left));
        }
        self.0 = encrypts;
        match left {
            Left { is_open: true, .. } if encrypts => Some(State::Encrypted),
            Left { is_open: true, .. } => Some(State::Decrypted { has_backups }),
            Left { last_key: true, .. } => Some(State::Failed(Failed::Unexpected, left)),
            _ => None,
        }
    }
}

/// `None` if there is nothing.
fn begins_readable(history: &Path) -> Option<bool> {
    let mut start = [0; 16];
    match File::open(history).and_then(|mut file| file.read_exact(&mut start)) {
        Ok(()) => Some(start == *b"SQLite format 3\0"),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::UnexpectedEof) => None,
        Err(_) => Some(true),
    }
}

/// Whether the password or the reader may open what `look` found. A lost history is replaced by a new
/// one then, so the page must have said before that it is lost, and only the password starts one.
pub fn may_open(shown: State, found: State, by: OpenedBy) -> bool {
    match found {
        State::Locked => true,
        State::Gone => shown == State::Gone && by == OpenedBy::Password,
        _ => false,
    }
}

/// After `Store::open` and its kin.
pub fn after_opening(error: Error) -> State {
    State::Shut(match error {
        Error::NewerSchema { .. } => Shut::Newer,
        Error::Db(e) => Shut::after(&e.into()).unwrap_or(Shut::Unreadable),
        Error::Io(e) | Error::NotCopied(e) => Shut::after(&e.into()).unwrap_or(Shut::Unreadable),
        Error::Lock(e) => Shut::after(&e).unwrap_or(Shut::Unreadable),
        Error::NotPlain => Shut::Damaged,
        Error::Query(_)
        | Error::Missing
        | Error::EmptyName
        | Error::GroupLoop
        | Error::HotkeyTaken(_)
        | Error::TooLarge
        | Error::NoSuchBuffer(_)
        | Error::EmptyText
        | Error::NotSetAside
        | Error::NeedsPassword
        | Error::NotOurs
        | Error::NotEncrypted
        | Error::StillOpen
        | Error::NotClosed
        | Error::HoldsDeletedText => Shut::Unreadable,
    })
}

/// Home, or that the key file beside the open history is lost, or that both are away with their drive.
/// `key` is the one of the open store.
pub fn home(history: &Path, key: &DbKey) -> State {
    if is_away(history) {
        return State::Shut(Shut::Unreadable);
    }
    match lock::unlock_with_login(history, key.bytes()) {
        Err(LockError::KeyFileMissing | LockError::KeyFileDamaged | LockError::WrongKey) => {
            State::KeyLost
        }
        // An error of the drive says nothing about the file.
        _ => State::Home,
    }
}

/// What became of the present password.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    Right,
    Wrong,
    /// It was not looked at. This is to be shown.
    Stopped(State),
}

/// On the pages for changing the password and for turning the encryption off. `key` is the one of the
/// open store, because a key file from elsewhere has a password of its own.
pub fn check(history: &Path, key: &DbKey, password: &str) -> Check {
    let state = home(history, key);
    if state != State::Home {
        return Check::Stopped(state);
    }
    match lock::unlock(history, password) {
        // Only the line of the password can be damaged now, and nothing can check it any more. The
        // history is open, so a new password needs none.
        Ok(_) | Err(LockError::KeyFileDamaged) => Check::Right,
        Err(LockError::WrongPassword) => Check::Wrong,
        Err(e) => Check::Stopped(State::Failed(Failed::after(&e, Old::Unknown), Left::OPEN)),
    }
}

/// After `change_password` failed. Trying the new password tells which one holds.
pub fn after_failed_change(history: &Path, key: &DbKey, new: &str, error: &LockError) -> State {
    let state = home(history, key);
    if state != State::Home {
        return state;
    }
    match lock::unlock(history, new) {
        Ok(_) => State::PasswordChanged,
        // Damaged as it was before.
        Err(LockError::WrongPassword | LockError::KeyFileDamaged) => {
            let why = match error {
                // No second history is needed here.
                LockError::DriveFull => Failed::Full,
                error => Failed::after(error, Old::Unknown),
            };
            State::Failed(why, Left::of(history, Some(key), true))
        }
        Err(_) => State::PasswordUnsure,
    }
}

/// Whether an answer of the system still counts. It can come long after the person went on.
#[derive(Debug, Default)]
pub struct Questions {
    is_open: bool,
    /// The system has not answered yet, also if nobody waits for it any more.
    is_out: bool,
}

impl Questions {
    /// Whether the system has to be asked now. If not, an older question still stands there, and its
    /// answer counts for this one: the system refuses a second question beside it.
    #[must_use]
    pub fn ask(&mut self) -> bool {
        self.is_open = true;
        !std::mem::replace(&mut self.is_out, true)
    }

    /// The same as `asking` in the window.
    pub fn is_open(&self) -> bool {
        self.is_open
    }

    /// The person went back or was faster with the password.
    pub fn end(&mut self) {
        self.is_open = false;
    }

    /// For every answer, also an error. Whether it counts.
    #[must_use]
    pub fn answer(&mut self) -> bool {
        self.is_out = false;
        std::mem::take(&mut self.is_open)
    }
}

/// What the sentences name, and what is turned on.
#[derive(Clone, Copy, Debug)]
pub struct Facts<'a> {
    pub history: &'a Path,
    /// From `lock::plain_copy`.
    pub plain_copy: Option<&'a Path>,
    /// `lock::complete_copy` has one. An unfinished one is of no use, and it does not go along when its
    /// history is set aside.
    pub complete_copy: bool,
    /// The person wanted to go on with it, and it cannot be read completely.
    pub copy_failed: bool,
    /// How many can be read without a password.
    pub backups: u64,
    pub backup_folder: &'a Path,
    /// How many readable histories were set aside as damaged. They go when the history is encrypted.
    pub damaged: u64,
    pub opened_by: OpenedBy,
    /// `lock::check_key_file` says `KeyFileDamaged`, and `home` that the key fits. Backups wait for a
    /// new password then.
    pub password_damaged: bool,
    pub login_on: bool,
    /// The one of this computer, also while it cannot be used, if it is turned on.
    pub reader: Option<Reader>,
    /// False after `Refused::ReaderGone` until the program starts again, although what it kept is still
    /// there: on a stick that two computers share, it can be right for the other one.
    pub reader_on: bool,
    /// A PC without the part that limits how often somebody can guess the PIN.
    pub no_tpm: bool,
    /// What the login or the reader said on this page. Nobody asked yet on a page that is new.
    pub refused: Option<Refused>,
}

/// A control. Without a label it is not there.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Words {
    pub label: String,
    pub about: String,
}

/// One field for each property of `Unlock` that does not change while a page is worked with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub page: Page,
    pub notice: String,
    pub lines: Vec<String>,
    /// The first line says what went wrong.
    pub failed: bool,
    /// Stands for the first line while the reader asks. Empty on a page that has nothing to do with it.
    pub waiting: String,

    pub back: Words,
    pub more: Words,
    pub again: Words,
    pub folder: Words,
    /// Comes first, because it brings clips back.
    pub use_copy: Words,
    /// Not while something else may open the history itself, which has the newer clips.
    pub copy_is_best: bool,
    /// With it, a new history begins without a question, because there is nothing to keep.
    pub backup: Words,
    pub aside: Words,
    pub aside_yes: Words,

    pub password: Words,
    pub show: Words,
    pub unlock: Words,
    pub forgot: Words,
    pub use_reader: Words,

    pub login: Words,
    pub login_on: bool,
    pub login_problem: String,
    pub reader: Words,
    pub reader_on: bool,
    pub reader_problem: String,
    pub change: Words,
    pub off: Words,

    pub old_needed: bool,
    pub old: Words,
    pub new: Words,
    pub repeat: Words,
    pub encrypt: Words,
    pub change_yes: Words,
    pub off_yes: Words,

    pub checking: String,
    pub empty: String,
    pub differ: String,
    pub forget: String,
}

/// What to say about a readable copy beside a history that opens without it.
pub fn left_copy(lang: &Lang, copy: &Path) -> String {
    // Nobody tries to delete one that was set aside with its history.
    let key = if is_aside(copy) {
        "unlock.aside-copy"
    } else {
        "unlock.plain-copy"
    };
    lang.say(key, &[("file", &copy.to_string_lossy())])
}

fn is_aside(copy: &Path) -> bool {
    copy.extension().is_some_and(|ending| ending == "readable")
}

pub fn view(lang: &Lang, state: State, facts: &Facts) -> View {
    let key_file = key_file(facts.history);
    let key_file = key_file.file_name().unwrap_or_default().to_string_lossy();
    let folder = facts.backup_folder.to_string_lossy();
    let reader = facts.reader.map_or("", Reader::name);
    let values = [("file", &*key_file), ("folder", &*folder), ("name", reader)];
    let say = |key: &str| lang.say(&format!("unlock.{key}"), &values);
    let count = |key: &str, n: u64| lang.count(&format!("unlock.{key}"), n, &values);
    let named = |key: &str, path: &Path| {
        lang.say(
            &format!("unlock.{key}"),
            &[("file", &path.to_string_lossy())],
        )
    };
    let words = |label: &str, about: &str| Words {
        label: say(label),
        about: if about.is_empty() {
            String::new()
        } else {
            say(about)
        },
    };
    let words_if = |is_there: bool, label: &str| {
        if is_there {
            words(label, "")
        } else {
            Words::default()
        }
    };
    let not_now = |reader: Reader| {
        let mut why = reader.say(lang, "not-now");
        if !facts.password_damaged {
            why = format!("{why} {}", say("presence.password-works"));
        }
        why
    };
    // Before a password is asked for: why it is.
    let refused = facts.refused.map(|refused| match (refused, facts.reader) {
        (Refused::Login, _) => say("login-refused"),
        // It has no name here.
        (_, None) => say("home.login-failed"),
        (Refused::ReaderNotNow, Some(reader)) => not_now(reader),
        (Refused::ReaderGone, Some(reader)) => reader.say(lang, "gone"),
        (Refused::Reader, _) => say("presence.failed"),
    });
    // Once it is turned off, it has nothing to ask with.
    let opened_by = match facts.opened_by {
        OpenedBy::Reader if !facts.reader_on => OpenedBy::Password,
        opened_by => opened_by,
    };
    let lost_key = matches!(
        state,
        State::Shut(Shut::KeyMissing | Shut::KeyDamaged | Shut::KeyDoesNotFit)
    );
    let offers_copy = lost_key && facts.complete_copy && !facts.copy_failed;
    // With a line of its own that can be read, only the password is damaged.
    let may_open = state == State::Shut(Shut::KeyDamaged) && (facts.reader_on || facts.login_on);

    let page = match state {
        State::Locked | State::Gone => Page::Locked,
        State::Shut(_) | State::AllGone => Page::Shut,
        State::Readable => Page::Readable,
        State::Aside(_) => Page::Aside,
        State::Home => Page::Home,
        State::KeyLost => Page::KeyLost,
        State::On => Page::On,
        State::Change => Page::Change,
        State::Off => Page::Off,
        State::Encrypting | State::Decrypting => Page::Running,
        State::AsideFailed { .. }
        | State::Encrypted
        | State::Decrypted { .. }
        | State::PasswordChanged
        | State::PasswordUnsure
        | State::BackupsDeleted
        | State::BackupsKept(_)
        | State::Failed(..) => Page::Message,
    };

    let lines = match state {
        State::Locked => vec![
            refused.unwrap_or_else(|| say("locked")),
            say("not-recording"),
        ],
        State::Gone => vec![
            say("gone"),
            named("gone-backup", facts.history),
            say("gone-new"),
            say("not-recording"),
        ],
        State::AllGone => vec![
            named("all-gone", facts.history),
            say("all-gone-new"),
            say("not-recording"),
        ],
        State::Shut(why) => {
            let mut lines = vec![say(why.key())];
            if facts.copy_failed {
                lines.insert(0, say("shut.copy-failed"));
            }
            if may_open {
                lines.push(say(if facts.reader_on {
                    "shut.presence-may-open"
                } else {
                    "shut.login-may-open"
                }));
            }
            lines.push(say("not-recording"));
            // Directly above its button.
            if offers_copy {
                lines.push(say("shut.copy-is-older"));
            }
            lines
        }
        State::Readable => vec![say("readable.about"), say("readable.choose")],
        State::Aside(old) => {
            let (old, new) = match old {
                Old::Unknown => ("aside.needs-password", "aside.plain"),
                Old::Readable => ("aside.readable", "aside.plain"),
                Old::SameKey => ("aside.needs-password", "aside.same-key"),
            };
            let mut lines = vec![say("aside.question"), say(old), say(new)];
            if facts.complete_copy {
                lines.insert(1, say("aside.copy"));
            }
            lines
        }
        State::AsideFailed { open } => vec![
            say("aside.failed"),
            say(if open {
                "fail.unchanged"
            } else {
                "not-recording"
            }),
        ],
        State::Home => {
            let mut lines = vec![say("home.is-on")];
            if facts.password_damaged {
                lines.insert(0, say("home.password-damaged"));
            }
            if facts.reader.is_some() {
                lines.push(say("home.one-way"));
            }
            lines
        }
        State::KeyLost => vec![say("home.key-lost"), say("home.key-lost-way-out")],
        State::On => {
            let mut lines = vec![say("on.about"), say("on.not-protected")];
            if facts.damaged > 0 {
                lines.push(count("on.damaged", facts.damaged));
            }
            lines
        }
        State::Change => {
            let mut lines: Vec<_> = refused.into_iter().collect();
            match opened_by {
                _ if facts.password_damaged => lines.push(say("change.password-damaged")),
                OpenedBy::Password => {}
                OpenedBy::Login => lines.push(say("change.login-is-enough")),
                OpenedBy::Reader => lines.push(say("change.presence-is-enough")),
            }
            lines.push(say("change.old-copies"));
            lines
        }
        State::Off => {
            let mut lines: Vec<_> = refused.into_iter().collect();
            if facts.password_damaged {
                lines.push(say("change.password-damaged"));
            } else if opened_by == OpenedBy::Reader {
                lines.push(say("change.presence-is-enough"));
            }
            lines.push(say("off.about"));
            if opened_by == OpenedBy::Login && !facts.password_damaged {
                lines.push(say("off.login"));
            }
            lines
        }
        State::Encrypting => vec![say("running.encrypting"), say("running.later")],
        State::Decrypting => vec![say("running.decrypting"), say("running.later")],
        State::Encrypted => {
            let mut lines = vec![say("message.encrypted")];
            if facts.backups > 0 {
                lines.push(count("message.backups", facts.backups));
            }
            lines
        }
        State::Decrypted { has_backups } => {
            let mut lines = vec![say("message.decrypted")];
            if has_backups {
                lines.push(say("message.decrypted-backups"));
            }
            lines
        }
        State::PasswordChanged => vec![say("message.changed")],
        State::PasswordUnsure => vec![say("fail.password-unsure")],
        State::BackupsDeleted => vec![say("message.backups-deleted")],
        State::BackupsKept(kept) => vec![count("message.backups-kept", kept)],
        State::Failed(why, left) => {
            let why = match why {
                // Whatever went wrong, and nobody knows about the key file.
                _ if left.is_away => Shut::Unreadable.key(),
                // Without its key, the old history would be lost beside a new one.
                Failed::Damaged(_) if left.last_key && facts.password_damaged => {
                    "fail.damaged-last-password"
                }
                Failed::Damaged(_) if left.last_key => "fail.damaged-last-key",
                why => why.key(),
            };
            let then: &[_] = match left {
                Left { is_away: true, .. } => &["not-recording"],
                Left {
                    is_open, last_key, ..
                } if last_key && facts.password_damaged => {
                    if is_open {
                        &["fail.still-damaged"]
                    } else {
                        &["fail.last-password", "not-recording"]
                    }
                }
                Left {
                    is_open: true,
                    last_key: true,
                    ..
                } => &["fail.still-lost"],
                Left { is_open: true, .. } => &["fail.unchanged"],
                Left { last_key: true, .. } => &["fail.last-key", "not-recording"],
                _ => &["not-recording"],
            };
            let mut lines = vec![say(why)];
            lines.extend(then.iter().map(|key| say(key)));
            lines
        }
    };

    // Then the copy may be the last thing that opens.
    let is_lost = facts.password_damaged
        || match state {
            State::Failed(_, left) => !left.is_open || left.last_key,
            State::AsideFailed { open } => !open,
            _ => matches!(page, Page::Locked | Page::Shut | Page::KeyLost),
        };
    let names_copy = matches!(
        page,
        Page::Locked | Page::Shut | Page::KeyLost | Page::Home | Page::Message
    );
    let copy = facts.plain_copy.filter(|_| names_copy).map(|copy| {
        if is_lost && !is_aside(copy) {
            named("shut.plain-copy", copy)
        } else {
            left_copy(lang, copy)
        }
    });
    let backups = (facts.backups > 0 && matches!(page, Page::Home | Page::On))
        .then(|| count("on.backups", facts.backups));
    let notice = copy.into_iter().chain(backups).collect::<Vec<_>>();

    let failed = matches!(
        state,
        State::KeyLost
            | State::AsideFailed { .. }
            | State::PasswordUnsure
            | State::BackupsKept(_)
            | State::Failed(..)
    ) || state == State::Home && facts.password_damaged
        || matches!(state, State::Shut(_)) && facts.copy_failed;
    let delete = |n: u64| Words {
        label: count("message.delete", n),
        about: String::new(),
    };
    let problem = say("home.login-failed");

    View {
        page,
        notice: notice.join(" "),
        lines,
        failed,
        waiting: match state {
            State::Locked | State::Home | State::Change | State::Off => say("presence.waiting"),
            _ => String::new(),
        },

        back: match state {
            State::Readable => words("readable.go-on", ""),
            State::KeyLost => words("shut.folder", ""),
            State::Failed(_, left) if !left.is_open && left.last_key => words("shut.again", ""),
            _ if page == Page::Message && !failed => words("done", ""),
            _ => words("back", ""),
        },
        more: match state {
            State::Readable => words("readable.encrypt", ""),
            State::KeyLost => words("off.start", ""),
            State::Encrypted if facts.backups > 0 => delete(facts.backups),
            State::BackupsKept(kept) => delete(kept),
            State::Failed(Failed::Damaged(_), left) if !left.last_key && !left.is_away => {
                words("shut.aside", "")
            }
            _ => Words::default(),
        },
        again: words_if(
            matches!(page, Page::Shut | Page::KeyLost) || state == State::Gone,
            "shut.again",
        ),
        folder: words_if(matches!(state, State::Shut(_) | State::Gone), "shut.folder"),
        use_copy: words_if(offers_copy, "shut.use-copy"),
        copy_is_best: offers_copy && !may_open,
        backup: words_if(state == State::AllGone, "shut.backup"),
        aside: words_if(
            matches!(state, State::Shut(why) if why.offers_new()),
            "shut.aside",
        ),
        aside_yes: words("aside.yes", ""),

        password: words("password", ""),
        show: words("show", "show-about"),
        unlock: words(
            if state == State::Gone {
                "aside.yes"
            } else {
                "unlock"
            },
            "",
        ),
        forgot: words("forgot", ""),
        // A lost history cannot be opened, and a new one needs the password.
        use_reader: words_if(state == State::Locked && facts.reader_on, "presence.use"),

        login: words("home.login", "home.login-about"),
        // Both can be there after a crash between turning one on and the other off.
        login_on: facts.login_on && !facts.reader_on,
        login_problem: if facts.refused == Some(Refused::Login) {
            problem.clone()
        } else {
            String::new()
        },
        reader: facts.reader.map_or_else(Words::default, |reader| {
            let mut about = vec![reader.say(lang, "about")];
            if !facts.password_damaged {
                about.push(reader.say(lang, "password"));
            }
            if reader == Reader::WindowsHello && facts.no_tpm {
                about.push(reader.say(lang, "no-tpm"));
            }
            Words {
                label: reader.say(lang, "label"),
                about: about.join(" "),
            }
        }),
        reader_on: facts.reader_on,
        reader_problem: match (facts.refused, facts.reader) {
            (Some(Refused::Login) | None, _) => String::new(),
            (Some(Refused::ReaderNotNow), Some(reader)) => not_now(reader),
            (Some(Refused::ReaderNotNow | Refused::ReaderGone | Refused::Reader), _) => problem,
        },
        change: words("change.start", ""),
        off: words("home.off", "home.off-about"),

        old_needed: !facts.password_damaged
            && match opened_by {
                OpenedBy::Password => true,
                // Setting a new password needs none, and that is enough to turn the encryption off.
                OpenedBy::Login => page != Page::Change,
                OpenedBy::Reader => false,
            },
        old: words("change.old", ""),
        new: words(
            if page == Page::Change {
                "change.new"
            } else {
                "password"
            },
            "on.hint",
        ),
        repeat: words("on.repeat", ""),
        encrypt: words("on.start", ""),
        change_yes: words("change.start", ""),
        off_yes: words("off.start", ""),

        checking: say("checking"),
        empty: say("empty"),
        differ: say("differ"),
        forget: say("on.forget"),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs::{self, File};
    use std::io;

    use super::*;

    const PASSWORD: &str = "correct horse battery";
    const OTHER: &str = "something else";
    const CLOSED: Left = Left {
        is_open: false,
        ..Left::OPEN
    };
    const LAST_KEY: Left = Left {
        last_key: true,
        ..CLOSED
    };
    const AWAY: Left = Left {
        is_away: true,
        ..LAST_KEY
    };

    const EVERY: [State; 40] = [
        State::Locked,
        State::Gone,
        State::AllGone,
        State::Shut(Shut::KeyMissing),
        State::Shut(Shut::KeyDamaged),
        State::Shut(Shut::KeyDoesNotFit),
        State::Shut(Shut::Newer),
        State::Shut(Shut::InUse),
        State::Shut(Shut::Full),
        State::Shut(Shut::Damaged),
        State::Shut(Shut::Unreadable),
        State::Readable,
        State::Aside(Old::Unknown),
        State::Aside(Old::Readable),
        State::Aside(Old::SameKey),
        State::AsideFailed { open: true },
        State::AsideFailed { open: false },
        State::Home,
        State::KeyLost,
        State::On,
        State::Change,
        State::Off,
        State::Encrypting,
        State::Decrypting,
        State::Encrypted,
        State::Decrypted { has_backups: true },
        State::PasswordChanged,
        State::PasswordUnsure,
        State::BackupsDeleted,
        State::BackupsKept(3),
        State::Failed(Failed::InUse, CLOSED),
        State::Failed(Failed::NoRoom, LAST_KEY),
        State::Failed(Failed::Full, Left::OPEN),
        State::Failed(Failed::Damaged(Old::Unknown), Left::OPEN),
        State::Failed(Failed::Damaged(Old::Unknown), LAST_KEY),
        State::Failed(Failed::Copy, Left::OPEN),
        State::Failed(Failed::Link, Left::OPEN),
        State::Failed(Failed::Unexpected, AWAY),
        State::Failed(
            Failed::Unexpected,
            Left {
                is_open: true,
                ..LAST_KEY
            },
        ),
        State::Failed(Failed::Unexpected, Left::OPEN),
    ];

    struct History {
        folder: tempfile::TempDir,
        /// For as long as the program runs.
        was_encrypted: RefCell<WasEncrypted>,
    }

    impl History {
        fn new() -> Self {
            let folder = tempfile::tempdir().unwrap();
            let history = Self {
                folder,
                was_encrypted: RefCell::default(),
            };
            drop(Store::open(&history.path()).unwrap());
            history
        }

        fn encrypted() -> Self {
            let history = Self::new();
            drop(lock::encrypt(&history.path(), PASSWORD).unwrap());
            history
        }

        /// Damaged in the middle, where opening it does not look.
        fn damaged() -> Self {
            let history = Self::new();
            let mut bytes = fs::read(history.path()).unwrap();
            let page = usize::from(u16::from_be_bytes([bytes[16], bytes[17]]));
            bytes[page..].fill(0xff);
            fs::write(history.path(), bytes).unwrap();
            history
        }

        /// Directly after the encryption, when the line of the password is the last one.
        fn damage_password(&self) {
            let whole = fs::read_to_string(self.key()).unwrap();
            // One digit of its checksum, at the end.
            let last = whole.trim_end().chars().next_back().unwrap();
            let other = if last == '0' { "1\n" } else { "0\n" };
            let damaged = whole.trim_end().strip_suffix(last).unwrap().to_owned() + other;
            fs::write(self.key(), damaged).unwrap();
        }

        fn path(&self) -> PathBuf {
            self.folder.path().join("history.db")
        }

        fn key(&self) -> PathBuf {
            key_file(&self.path())
        }

        /// As if another program changed the encryption.
        fn while_in_use<T>(&self, work: impl FnOnce(&Path) -> T) -> T {
            let file = File::create(self.folder.path().join("history.db.lock")).unwrap();
            let _held = lock::hold_lock(file).unwrap();
            work(&self.path())
        }

        /// As the program does it, which also remembers.
        fn look(&self) -> Option<State> {
            self.was_encrypted.borrow_mut().look(&self.path()).0
        }

        /// The program quits and starts.
        fn look_after_a_start(&self) -> Option<State> {
            self.was_encrypted.take();
            self.look()
        }

        /// After a change that was done or not, and both files are as this one left them.
        fn after_switch(&self, encrypts: bool, refused: Option<&LockError>) {
            let mut was_encrypted = self.was_encrypted.borrow_mut();
            was_encrypted.after_switch(encrypts, refused, CLOSED, false);
        }

        /// What `look` says while both files are away.
        fn look_without_files(&self) -> Option<State> {
            let away = |path: &Path| path.with_extension("away");
            let (path, key) = (self.path(), self.key());
            fs::rename(&path, away(&path)).unwrap();
            fs::rename(&key, away(&key)).unwrap();
            let state = self.look();
            fs::rename(away(&path), path).unwrap();
            fs::rename(away(&key), key).unwrap();
            state
        }
    }

    #[track_caller]
    fn error<T, E>(result: Result<T, E>) -> E {
        result.err().expect("it worked")
    }

    fn io(kind: io::ErrorKind) -> io::Error {
        kind.into()
    }

    fn after_switch(encrypts: bool, refused: Option<&LockError>, left: Left) -> Option<State> {
        WasEncrypted::default().after_switch(encrypts, refused, left, true)
    }

    fn english(state: State, facts: &Facts) -> View {
        view(&Lang::new("en", &[]), state, facts)
    }

    fn facts() -> Facts<'static> {
        Facts {
            history: Path::new("/data/history.db"),
            plain_copy: None,
            complete_copy: false,
            copy_failed: false,
            backups: 0,
            backup_folder: Path::new("/backups"),
            damaged: 0,
            opened_by: OpenedBy::Password,
            password_damaged: false,
            login_on: false,
            reader: None,
            reader_on: false,
            no_tpm: false,
            refused: None,
        }
    }

    /// A click on the page comes long after the page was filled.
    #[test]
    fn what_was_put_back_meanwhile_is_found_and_a_readable_backup_is_not_opened_unasked() {
        let history = History::encrypted();
        let encrypted_backup = fs::read(history.path()).unwrap();
        assert_eq!(history.look(), Some(State::Locked));

        fs::remove_file(history.path()).unwrap();
        assert_eq!(history.look(), Some(State::Gone));
        fs::write(history.path(), encrypted_backup).unwrap();
        assert_eq!(history.look(), Some(State::Locked));

        fs::copy(History::new().path(), history.path()).unwrap();
        assert_eq!(history.look(), Some(State::Readable));
        assert_eq!(history.look_after_a_start(), Some(State::Readable));
        // The key file goes when the person wants to go on without encryption.
        fs::remove_file(history.key()).unwrap();
        assert_eq!(history.look_after_a_start(), None);
    }

    /// Somebody tidied the folder, or brought back one from before the encryption.
    #[test]
    fn a_history_that_lost_its_key_file_on_the_way_is_not_opened_unasked() {
        for remembers in [true, false] {
            let history = History::encrypted();
            let look = || match remembers {
                true => history.look(),
                false => history.look_after_a_start(),
            };
            let encrypted = fs::read(history.path()).unwrap();
            let key = fs::read(history.key()).unwrap();
            assert_eq!(look(), Some(State::Locked));
            // What comes in between does not make the program forget.
            let in_use = history.while_in_use(|_| look());
            assert_eq!(in_use, Some(State::Shut(Shut::InUse)));

            fs::remove_file(history.path()).unwrap();
            fs::remove_file(history.key()).unwrap();
            assert_eq!(look(), remembers.then_some(State::AllGone));
            File::create(history.path()).unwrap();
            assert_eq!(look(), remembers.then_some(State::AllGone));
            fs::copy(History::new().path(), history.path()).unwrap();
            assert_eq!(look(), remembers.then_some(State::Readable));
            // Nobody can read this one, so the page may not say so.
            fs::write(history.path(), [0; 4096]).unwrap();
            let damaged = State::Shut(Shut::KeyMissing);
            assert_eq!(look(), remembers.then_some(damaged));

            fs::write(history.path(), encrypted).unwrap();
            fs::write(history.key(), key).unwrap();
            assert_eq!(look(), Some(State::Locked));
            // As when a drive is pulled out.
            fs::remove_dir_all(history.folder.path()).unwrap();
            assert_eq!(look(), remembers.then_some(State::AllGone));
        }
    }

    /// The folder is tidied, or the drive goes, in the same run in which the person chose.
    #[test]
    fn what_the_person_chose_in_this_run_is_known_without_a_restart() {
        let history = History::new();
        let path = history.path();
        assert_eq!(history.look(), None);
        let key = lock::encrypt(&path, PASSWORD).unwrap();
        history.after_switch(true, None);
        assert_eq!(history.look_without_files(), Some(State::AllGone));
        history.after_switch(false, Some(&LockError::InUse));
        assert_eq!(history.look_without_files(), Some(State::AllGone));

        lock::decrypt(&path, &key).unwrap();
        assert_eq!(history.look(), Some(State::Readable));
        history.after_switch(false, None);
        assert_eq!(history.look(), None);

        // The new one could not be made, and Hoardling itself has moved both files.
        drop(lock::encrypt(&path, PASSWORD).unwrap());
        assert_eq!(history.look(), Some(State::Locked));
        let kept = history.was_encrypted.borrow_mut().set_aside(&path).unwrap();
        assert!(lock::unlock(&kept, PASSWORD).is_ok());
        assert_eq!(history.look(), None);
    }

    /// Nobody can tell whether there is a key file.
    #[cfg(unix)]
    #[test]
    fn a_key_file_that_cannot_be_looked_for_counts_as_one() {
        let history = History::new();
        assert_eq!(history.look(), None);
        std::os::unix::fs::symlink(history.key(), history.key()).unwrap();
        assert!(history.key().try_exists().is_err());
        assert_eq!(history.look(), Some(State::Readable));
    }

    /// The locked page can stand there for hours, and a question of the system too.
    #[test]
    fn a_new_history_begins_only_with_the_password_and_after_the_page_said_so() {
        let history = History::encrypted();
        let file = fs::read(history.path()).unwrap();
        let by = [OpenedBy::Password, OpenedBy::Login, OpenedBy::Reader];
        let locked = history.look().unwrap();
        assert!(by.map(|by| may_open(locked, locked, by)) == [true; 3]);

        fs::remove_file(history.path()).unwrap();
        let gone = history.look().unwrap();
        assert!(by.map(|by| may_open(locked, gone, by)) == [false; 3]);
        assert_eq!(
            by.map(|by| may_open(gone, gone, by)),
            [true, false, false],
            "{by:?}"
        );
        // Put back in the last moment.
        fs::write(history.path(), file).unwrap();
        assert!(may_open(gone, history.look().unwrap(), OpenedBy::Password));

        fs::remove_file(history.path()).unwrap();
        fs::remove_file(history.key()).unwrap();
        let all_gone = history.look().unwrap();
        assert!(!may_open(all_gone, all_gone, OpenedBy::Password));
        fs::copy(History::new().path(), history.path()).unwrap();
        assert!(!may_open(gone, history.look().unwrap(), OpenedBy::Password));
    }

    #[test]
    fn a_damaged_line_of_the_login_leaves_the_password() {
        let history = History::encrypted();
        let path = history.path();
        lock::set_login_blob(&path, Some(&[0xab; 40])).unwrap();
        let whole = fs::read_to_string(history.key()).unwrap();
        let (start, _) = whole.rsplit_once("ab").unwrap();
        for damaged in [format!("{start}xb\n"), format!("{start}a")] {
            fs::write(history.key(), damaged).unwrap();
            let blob = error(lock::login_blob(&path));
            assert!(matches!(blob, LockError::KeyFileDamaged));
            assert_eq!(history.look(), Some(State::Locked));
            let key = lock::unlock(&path, PASSWORD).unwrap();
            assert_eq!(home(&path, &key), State::Home);
        }
    }

    #[test]
    fn no_password_is_asked_for_that_nothing_can_check() {
        let history = History::encrypted();
        fs::write(history.key(), "hoardling-key 2\n").unwrap();
        let (state, error) = WasEncrypted::default().look(&history.path());
        assert_eq!(state, Some(State::Shut(Shut::KeyDamaged)));
        assert!(matches!(error, Some(LockError::KeyFileDamaged)));
        fs::remove_file(history.key()).unwrap();
        assert_eq!(history.look(), Some(State::Shut(Shut::KeyMissing)));

        fs::write(history.key(), "hoardling-key 2\n").unwrap();
        fs::remove_file(history.path()).unwrap();
        assert_eq!(history.look(), Some(State::Shut(Shut::KeyDamaged)));
    }

    #[test]
    fn every_reason_that_keeps_a_history_shut_is_told_apart() {
        let (history, other) = (History::new(), History::encrypted());
        let path = history.path();
        let key = lock::encrypt(&path, PASSWORD).unwrap();
        for wrong in [
            error(lock::unlock(&path, OTHER)),
            error(lock::unlock_with_login(&other.path(), key.bytes())),
        ] {
            assert_eq!(Shut::after(&wrong), None);
        }
        fs::copy(other.key(), history.key()).unwrap();
        let other_key = lock::unlock(&path, PASSWORD).unwrap();
        let does_not_fit = error(lock::decrypt(&path, &other_key));
        assert_eq!(Shut::after(&does_not_fit), Some(Shut::KeyDoesNotFit));

        let newer = History::new();
        let mut bytes = fs::read(newer.path()).unwrap();
        // Where SQLite keeps `user_version`.
        bytes[60..64].copy_from_slice(&9999u32.to_be_bytes());
        fs::write(newer.path(), bytes).unwrap();
        let newer = error(Store::open(&newer.path()));
        assert_eq!(after_opening(newer), State::Shut(Shut::Newer));

        for (kind, why) in [
            (io::ErrorKind::PermissionDenied, Shut::Unreadable),
            (io::ErrorKind::NotFound, Shut::Unreadable),
            (io::ErrorKind::StorageFull, Shut::Full),
            (io::ErrorKind::QuotaExceeded, Shut::Full),
            (io::ErrorKind::FileTooLarge, Shut::Full),
        ] {
            assert_eq!(Shut::after(&io(kind).into()), Some(why), "{kind}");
            for error in [Error::Io(io(kind)), Error::NotCopied(io(kind))] {
                assert_eq!(after_opening(error), State::Shut(why), "{kind}");
            }
        }
        assert_eq!(Shut::after(&LockError::Damaged), Some(Shut::Damaged));
        assert_eq!(after_opening(Error::NotPlain), State::Shut(Shut::Damaged));
    }

    /// A drive that is full or not connected says nothing about the history on it.
    #[test]
    fn a_new_history_is_offered_only_if_the_old_one_or_its_key_is_broken() {
        for (why, offers) in [
            (Shut::KeyMissing, true),
            (Shut::KeyDamaged, true),
            (Shut::KeyDoesNotFit, true),
            (Shut::Damaged, true),
            (Shut::Newer, false),
            (Shut::InUse, false),
            (Shut::Full, false),
            (Shut::Unreadable, false),
        ] {
            let lang = Lang::new("en", &[]);
            let view = view(&lang, State::Shut(why), &facts());
            assert_eq!(!view.aside.label.is_empty(), offers, "{why:?}");
        }
    }

    /// Beside a new history, the next `clean_up` would delete the old one under its other name.
    #[test]
    fn no_new_history_is_offered_while_the_old_one_waits_under_another_name() {
        let history = History::new();
        // As after a crash on a drive without hard links, and something keeps it from coming back.
        let old = history.folder.path().join("history.db.old");
        fs::rename(history.path(), &old).unwrap();
        fs::create_dir(history.path()).unwrap();
        assert_eq!(history.look(), Some(State::Shut(Shut::Unreadable)));
        assert!(old.exists());
        // Not even if it looked like damage.
        for error in [LockError::Damaged, LockError::KeyFileMissing] {
            assert!(!Shut::after_clean_up(&error).offers_new());
        }

        fs::remove_dir(history.path()).unwrap();
        assert_eq!(history.look(), None);
        assert!(history.path().exists());
        let in_use = history.while_in_use(|_| history.look());
        assert_eq!(in_use, Some(State::Shut(Shut::InUse)));
    }

    #[test]
    fn a_change_that_failed_says_why() {
        let damaged = error(lock::encrypt(&History::damaged().path(), PASSWORD));
        let twice = error(lock::encrypt(&History::encrypted().path(), PASSWORD));

        let open = History::new();
        let store = Store::open(&open.path()).unwrap();
        let open = error(lock::encrypt(&open.path(), PASSWORD));
        drop(store);

        for (error, why) in [
            (damaged, Failed::Damaged(Old::Readable)),
            (twice, Failed::Unexpected),
            (open, Failed::InUse),
            (LockError::InUse, Failed::InUse),
            (LockError::DriveFull, Failed::NoRoom),
            (LockError::CopyFailed, Failed::Copy),
            (LockError::OnlyALink, Failed::Link),
        ] {
            let state = after_switch(true, Some(&error), Left::OPEN);
            assert_eq!(state, Some(State::Failed(why, Left::OPEN)));
        }
    }

    /// Or the page says that all is well while nothing is recorded.
    #[test]
    fn a_history_that_did_not_open_again_after_a_change_is_looked_for() {
        let has_backups = true;
        for (encrypts, done) in [
            (true, State::Encrypted),
            (false, State::Decrypted { has_backups }),
        ] {
            let after = |left| after_switch(encrypts, None, left);
            assert_eq!(after(Left::OPEN), Some(done));
            assert_eq!(after(CLOSED), None);
            let not_open = State::Failed(Failed::Unexpected, LAST_KEY);
            assert_eq!(after(LAST_KEY), Some(not_open));
        }
    }

    /// The person chose "Encrypt it…" for a readable backup, where no history is open.
    #[test]
    fn a_refusal_is_said_also_while_the_history_is_closed() {
        let lang = Lang::new("en", &[]);
        for (history, why) in [
            (History::new(), Failed::InUse),
            (History::damaged(), Failed::Damaged(Old::Readable)),
        ] {
            let path = history.path();
            fs::copy(History::encrypted().key(), history.key()).unwrap();
            assert_eq!(history.look(), Some(State::Readable));
            let encrypt = |path: &Path| error(lock::encrypt(path, PASSWORD));
            let refused = if why == Failed::InUse {
                history.while_in_use(encrypt)
            } else {
                encrypt(&path)
            };

            assert_eq!(Left::of(&path, None, false), CLOSED);
            let state = after_switch(true, Some(&refused), CLOSED).unwrap();
            assert_eq!(state, State::Failed(why, CLOSED));
            let lines = view(&lang, state, &facts()).lines;
            assert_eq!(lines.len(), 2, "{lines:?}");
            assert_eq!(
                lines[1],
                "Nothing you copy is recorded until the history is open."
            );
            // "Back" leads to the choice again, also if the old key file lost its name on the way.
            let _ = fs::remove_file(history.key());
            assert_eq!(history.look(), Some(State::Readable));
        }
    }

    /// Nothing else opens the history any more.
    #[test]
    fn the_last_key_is_not_given_up() {
        let history = History::new();
        let path = history.path();
        let key = lock::encrypt(&path, PASSWORD).unwrap();
        let left = || [true, false].map(|is_open| Left::of(&path, Some(&key), is_open));
        assert_eq!(left(), [Left::OPEN, CLOSED]);
        let last_key = [true, false].map(|is_open| Left {
            is_open,
            ..LAST_KEY
        });
        fs::copy(History::encrypted().key(), history.key()).unwrap();
        assert_eq!(left(), last_key);
        fs::remove_file(history.key()).unwrap();
        assert_eq!(left(), last_key);

        let damaged = Failed::Damaged(Old::Unknown);
        let with_copy = Facts {
            plain_copy: Some(Path::new("/data/history.db.new")),
            ..facts()
        };
        for left in last_key {
            for why in [Failed::InUse, Failed::NoRoom, Failed::Copy, damaged] {
                let view = english(State::Failed(why, left), &with_copy);
                // Beside a new one, nothing would open the old one any more.
                assert_eq!(view.more, Words::default());
                // Also while it is open: "Close it" can be read as this Hoardling.
                let warns = view.lines[1].contains("Do not quit");
                assert!(warns, "{:?}", view.lines);
                let back = if left.is_open { "Back" } else { "Try again" };
                assert_eq!(view.back.label, back);
                assert!(view.notice.contains("Do not delete it"), "{}", view.notice);
            }
            let said = &english(State::Failed(damaged, left), &facts()).lines[0];
            assert!(said.contains("export the clips"), "{said}");
        }
        for left in [Left::OPEN, CLOSED] {
            let view = english(State::Failed(damaged, left), &with_copy);
            assert_eq!(view.more.label, "Start a new history\u{2026}");
            // Only an opening deletes the copy, or tries to.
            let is_kept = view.notice.contains("Do not delete it");
            assert_eq!(is_kept, !left.is_open, "{}", view.notice);
        }
    }

    /// The key file is there and fits, so nothing may call it lost.
    #[test]
    fn a_damaged_password_leaves_the_last_key_unless_another_line_opens_the_history() {
        let history = History::new();
        let path = history.path();
        let key = lock::encrypt(&path, PASSWORD).unwrap();
        history.damage_password();
        let left = || [true, false].map(|is_open| Left::of(&path, Some(&key), is_open));
        let last_key = [true, false].map(|is_open| Left {
            is_open,
            ..LAST_KEY
        });
        for set_line in [lock::set_login_blob, lock::set_presence_blob] {
            assert_eq!(left(), last_key);
            set_line(&path, Some(b"what the system returned")).unwrap();
            assert_eq!(left(), [Left::OPEN, CLOSED]);
            set_line(&path, None).unwrap();
        }

        let facts = Facts {
            password_damaged: true,
            ..facts()
        };
        for left in last_key {
            for why in [Failed::InUse, Failed::NoRoom, Failed::Damaged(Old::Unknown)] {
                let lines = english(State::Failed(why, left), &facts).lines;
                let warning = if left.is_open {
                    "“Change the password” before you quit"
                } else {
                    "Do not quit this one"
                };
                assert!(lines[1].contains(warning), "{lines:?}");
                assert!(lines[1].contains("damaged"), "{lines:?}");
                let said = lines.join(" ");
                // The button to start one is not there.
                assert!(
                    !said.contains("lost") && !said.contains("new one"),
                    "{said}"
                );
            }
        }
    }

    /// With the history and the key file on it.
    #[test]
    fn a_drive_that_was_pulled_out_is_not_called_a_lost_key_file() {
        let history = History::new();
        let path = history.path();
        let key = lock::encrypt(&path, PASSWORD).unwrap();
        let away = history.folder.path().with_extension("away");
        fs::rename(history.folder.path(), &away).unwrap();
        let unreadable = State::Shut(Shut::Unreadable);
        let state = home(&path, &key);
        let checked = check(&path, &key, PASSWORD);
        let changed = after_failed_change(&path, &key, OTHER, &LockError::InUse);
        let left = [true, false].map(|is_open| Left::of(&path, Some(&key), is_open));
        let no_store = Left::of(&path, None, false);
        fs::rename(&away, history.folder.path()).unwrap();

        assert_eq!((state, changed), (unreadable, unreadable));
        assert_eq!(checked, Check::Stopped(unreadable));
        for left in left {
            // The key file may have been lost before, so the store has to stay.
            assert!(left.last_key && left.is_away);
            let view = english(State::Failed(Failed::NoRoom, left), &facts());
            assert!(view.lines[0].contains("Check that its drive is connected"));
            let said = view.lines.join(" ");
            assert!(!said.contains("key file") && !said.contains("Nothing was changed"));
            let back = if left.is_open { "Back" } else { "Try again" };
            assert_eq!(view.back.label, back);
        }
        assert!(no_store.is_away && !no_store.last_key);
        assert_eq!(home(&path, &key), State::Home);
        assert_eq!(Left::of(&path, Some(&key), true), Left::OPEN);
    }

    /// Whoever begins a new history has less than with the copy.
    #[test]
    fn a_readable_copy_is_offered_where_the_key_is_lost_and_named_where_it_goes() {
        let left = Path::new("/data/history.db.new");
        let aside = Path::new("/data/history.db.kept-1.readable");
        for (state, offers) in [
            (State::Shut(Shut::KeyMissing), true),
            (State::Shut(Shut::KeyDamaged), true),
            (State::Shut(Shut::KeyDoesNotFit), true),
            (State::Shut(Shut::Damaged), false),
            (State::Shut(Shut::InUse), false),
            (State::Locked, false),
            (State::AllGone, false),
        ] {
            for (copy, complete_copy) in [
                (None, false),
                (Some(left), true),
                // Named above, because it has readable clips too.
                (Some(left), false),
                (Some(aside), false),
            ] {
                let facts = Facts {
                    plain_copy: copy,
                    complete_copy,
                    ..facts()
                };
                let offers = offers && complete_copy;
                let view = english(state, &facts);
                assert_eq!(
                    (!view.use_copy.label.is_empty(), view.copy_is_best),
                    (offers, offers),
                    "{state:?} {copy:?}"
                );
                let last = view.lines.last().unwrap();
                for words in ["copied after that is missing", "nothing is deleted"] {
                    assert_eq!(last.contains(words), offers, "{state:?} {copy:?}");
                }
                assert_eq!(view.notice.is_empty(), copy.is_none(), "{state:?}");
            }
        }

        for (error, why) in [
            (LockError::CopyFailed, None),
            (LockError::Damaged, None),
            (LockError::InUse, Some(Shut::InUse)),
            (LockError::DriveFull, Some(Shut::Full)),
            (LockError::KeyFileMissing, Some(Shut::Unreadable)),
        ] {
            assert_eq!(Shut::after_copy(&error), why, "{error}");
        }
        let failed = Facts {
            plain_copy: Some(left),
            complete_copy: true,
            copy_failed: true,
            ..facts()
        };
        let view = english(State::Shut(Shut::KeyMissing), &failed);
        assert!(view.failed && view.lines[0].contains("not complete"));
        assert_eq!((view.lines.len(), view.use_copy), (3, Words::default()));

        for (copy, complete_copy, notice) in [
            (left, true, "could not be deleted"),
            (left, false, "could not be deleted"),
            (aside, false, "set aside with an earlier history"),
        ] {
            let facts = Facts {
                plain_copy: Some(copy),
                complete_copy,
                ..facts()
            };
            let question = english(State::Aside(Old::Unknown), &facts).lines;
            let lines = if complete_copy { 4 } else { 3 };
            assert_eq!(question.len(), lines, "{question:?}");
            assert_eq!(question[1].contains("“.readable”"), complete_copy);
            for state in [State::Home, State::Encrypted] {
                let said = english(state, &facts).notice;
                assert!(said.contains(notice), "{said}");
                assert!(said.contains(copy.to_str().unwrap()), "{said}");
            }
        }
    }

    /// The person must not have to guess which password holds.
    #[test]
    fn the_new_password_tells_how_a_failed_change_ended() {
        let history = History::new();
        let path = history.path();
        let key = lock::encrypt(&path, PASSWORD).unwrap();
        let after = |error: &LockError| after_failed_change(&path, &key, OTHER, error);

        let in_use = history.while_in_use(|path| error(lock::change_password(path, &key, OTHER)));
        let failed = |why| State::Failed(why, Left::OPEN);
        assert_eq!(after(&in_use), failed(Failed::InUse));
        assert_eq!(after(&LockError::DriveFull), failed(Failed::Full));

        // The file took its place, and flushing it once more failed.
        lock::change_password(&path, &key, OTHER).unwrap();
        let flush = LockError::Io(io(io::ErrorKind::Other));
        assert_eq!(after(&flush), State::PasswordChanged);

        fs::write(history.key(), "hoardling-key 2\n").unwrap();
        assert_eq!(after(&flush), State::KeyLost);
        fs::remove_file(history.key()).unwrap();
        assert_eq!(after(&flush), State::KeyLost);
        fs::create_dir(history.key()).unwrap();
        assert_eq!(after(&flush), State::PasswordUnsure);
    }

    #[test]
    fn a_key_file_that_is_lost_while_the_history_is_open_is_not_taken_for_a_failure() {
        let history = History::new();
        let path = history.path();
        let key = lock::encrypt(&path, PASSWORD).unwrap();
        assert_eq!(check(&path, &key, PASSWORD), Check::Right);
        assert_eq!(check(&path, &key, OTHER), Check::Wrong);
        assert_eq!(home(&path, &key), State::Home);

        fs::write(history.key(), "hoardling-key 2\n").unwrap();
        assert_eq!(home(&path, &key), State::KeyLost);
        let lost = Check::Stopped(State::KeyLost);
        assert_eq!(check(&path, &key, PASSWORD), lost);
        fs::remove_file(history.key()).unwrap();
        assert_eq!(home(&path, &key), State::KeyLost);
        assert_eq!(check(&path, &key, PASSWORD), lost);

        // The way out that the page offers.
        lock::decrypt(&path, &key).unwrap();
        assert_eq!(history.look(), None);
    }

    /// The page advises to put the key file back from a backup, and that one can be older than the
    /// encryption.
    #[test]
    fn a_key_file_of_an_earlier_encryption_does_not_pass_for_the_right_one() {
        let history = History::new();
        let path = history.path();
        let first = lock::encrypt(&path, OTHER).unwrap();
        let old_key_file = fs::read(history.key()).unwrap();
        lock::decrypt(&path, &first).unwrap();
        let key = lock::encrypt(&path, PASSWORD).unwrap();
        let right_key_file = fs::read(history.key()).unwrap();

        fs::write(history.key(), old_key_file).unwrap();
        assert_eq!(home(&path, &key), State::KeyLost);
        // Neither "The password is wrong" nor a password that this key file knows.
        for password in [PASSWORD, OTHER] {
            let checked = check(&path, &key, password);
            assert_eq!(checked, Check::Stopped(State::KeyLost));
            // Nor "The password was changed".
            let refused = error(lock::change_password(&path, &key, password));
            let after = after_failed_change(&path, &key, password, &refused);
            assert_eq!(after, State::KeyLost);
        }

        fs::write(history.key(), right_key_file).unwrap();
        assert_eq!(home(&path, &key), State::Home);
        // A drive that is gone for a moment says nothing about the key.
        fs::remove_file(history.key()).unwrap();
        fs::create_dir(history.key()).unwrap();
        assert_eq!(home(&path, &key), State::Home);
        let unreadable = Check::Stopped(State::Failed(Failed::Unexpected, Left::OPEN));
        assert_eq!(check(&path, &key, PASSWORD), unreadable);
    }

    /// A failed backup sends people to the page for changing it.
    #[test]
    fn a_damaged_password_can_be_set_again_without_it() {
        let history = History::new();
        let path = history.path();
        let key = lock::encrypt(&path, PASSWORD).unwrap();
        history.damage_password();
        let refused = error(lock::unlock(&path, PASSWORD));
        assert!(matches!(refused, LockError::KeyFileDamaged));
        let password_damaged =
            || matches!(lock::check_key_file(&path), Err(LockError::KeyFileDamaged));
        assert!(password_damaged());

        // The key file still belongs to this history.
        assert_eq!(home(&path, &key), State::Home);
        assert_eq!(check(&path, &key, PASSWORD), Check::Right);
        // Damaged before and after, and the reason is another one.
        let after = after_failed_change(&path, &key, OTHER, &LockError::DriveFull);
        let last_key = Left {
            is_open: true,
            ..LAST_KEY
        };
        assert_eq!(after, State::Failed(Failed::Full, last_key));
        lock::change_password(&path, &key, OTHER).unwrap();
        assert!(!password_damaged());
        assert_eq!(check(&path, &key, OTHER), Check::Right);
        assert_eq!(check(&path, &key, PASSWORD), Check::Wrong);

        let lang = Lang::new("en", &[]);
        for opened_by in [OpenedBy::Password, OpenedBy::Login, OpenedBy::Reader] {
            let facts = Facts {
                opened_by,
                password_damaged: true,
                reader: Some(Reader::TouchId),
                reader_on: opened_by == OpenedBy::Reader,
                ..facts()
            };
            let home = view(&lang, State::Home, &facts);
            assert!(home.failed);
            assert!(home.lines[0].contains("“Change the password” before you quit"));
            for state in [State::Change, State::Off] {
                let view = view(&lang, state, &facts);
                assert!(!view.old_needed, "{state:?} {opened_by:?}");
                assert_eq!(view.lines.len(), 2, "{:?}", view.lines);
                assert!(view.lines[0].contains("is damaged"), "{:?}", view.lines);
            }
        }
        assert!(!view(&lang, State::Home, &facts()).failed);
    }

    #[test]
    fn the_question_says_what_becomes_of_the_old_history() {
        let question = |state: State| state.question();
        for (state, old) in [
            (State::Locked, Old::Unknown),
            (State::Gone, Old::Unknown),
            (State::Shut(Shut::KeyMissing), Old::Unknown),
            (State::Shut(Shut::KeyDoesNotFit), Old::SameKey),
        ] {
            assert_eq!(question(state), State::Aside(old));
        }
        for (encrypts, old) in [(true, Old::Readable), (false, Old::Unknown)] {
            let damaged = after_switch(encrypts, Some(&LockError::Damaged), Left::OPEN);
            assert_eq!(question(damaged.unwrap()), State::Aside(old));
        }

        let lang = Lang::new("en", &[]);
        let plain = "The new history is not encrypted.";
        for (old, new) in [
            (Old::Unknown, plain),
            (Old::Readable, plain),
            (
                Old::SameKey,
                "The new history is encrypted with the password you have now.",
            ),
        ] {
            let lines = view(&lang, State::Aside(old), &facts()).lines;
            assert!(lines[2].starts_with(new), "{old:?}: {}", lines[2]);
        }
    }

    /// The person wanted the encryption to end, so the new one is readable, as the question says.
    #[test]
    fn a_history_too_damaged_to_be_decrypted_can_be_replaced() {
        let history = History::new();
        let path = history.path();
        let key = lock::encrypt(&path, PASSWORD).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        // Further inside, so that it still opens.
        let end = bytes.len();
        bytes[end - 4096..].fill(0xff);
        fs::write(&path, bytes).unwrap();
        let damaged = error(lock::decrypt(&path, &key));
        let failed = after_switch(false, Some(&damaged), Left::OPEN).unwrap();
        assert_eq!(failed.question(), State::Aside(Old::Unknown));

        assert_eq!(history.look(), Some(State::Locked));
        let kept = Store::set_aside(&path).unwrap();
        drop(Store::open(&path).unwrap());
        assert_eq!(history.look_after_a_start(), None);
        assert!(lock::unlock(&kept, PASSWORD).is_ok());
    }

    #[test]
    fn a_failed_new_history_says_whether_the_old_one_is_open() {
        let lang = Lang::new("en", &[]);
        for (open, then) in [
            (true, "Nothing was changed. The history is as it was."),
            (
                false,
                "Nothing you copy is recorded until the history is open.",
            ),
        ] {
            let lines = view(&lang, State::AsideFailed { open }, &facts()).lines;
            assert_eq!(lines[1], then);
        }
    }

    #[test]
    fn an_answer_counts_only_while_somebody_waits_for_it() {
        let mut questions = Questions::default();
        assert!(!questions.is_open());
        assert!(questions.ask() && questions.is_open());
        assert!(questions.answer() && !questions.is_open());

        // Back, and the answer comes later.
        assert!(questions.ask());
        questions.end();
        assert!(!questions.is_open() && !questions.answer());
        assert!(!questions.is_open());

        // Back, and the same page once more, or the window opens again. The question of the system is
        // still there, and it would refuse a second one.
        assert!(questions.ask());
        questions.end();
        assert!(!questions.ask() && !questions.ask());
        assert!(questions.is_open());
        assert!(questions.answer() && !questions.is_open());
        assert!(questions.ask());
    }

    /// The page may only promise what is left.
    #[test]
    fn a_damaged_password_is_not_called_a_way_in_and_the_other_ways_are_named() {
        for reader in [Reader::TouchId, Reader::WindowsHello] {
            for password_damaged in [false, true] {
                let facts = Facts {
                    password_damaged,
                    reader: Some(reader),
                    refused: Some(Refused::ReaderNotNow),
                    ..facts()
                };
                let home = english(State::Home, &facts);
                let locked = english(State::Locked, &facts);
                for (said, promise) in [
                    (&home.reader.about, "The password still works"),
                    (&home.reader_problem, "The password always works."),
                    (&locked.lines[0], "The password always works."),
                ] {
                    assert_eq!(said.contains(promise), !password_damaged, "{said}");
                }
            }
        }

        let damaged = State::Shut(Shut::KeyDamaged);
        for (login_on, reader_on, way) in [
            (false, true, "Touch ID still opens"),
            (true, true, "Touch ID still opens"),
            (true, false, "your login still opens"),
        ] {
            let mut facts = Facts {
                login_on,
                reader: Some(Reader::TouchId),
                reader_on,
                ..facts()
            };
            let lines = english(damaged, &facts).lines;
            assert!(lines[1].contains(way), "{lines:?}");
            // The history itself has the newer clips.
            facts.complete_copy = true;
            let view = english(damaged, &facts);
            assert!(!view.use_copy.label.is_empty() && !view.copy_is_best);
            facts.complete_copy = false;
            let missing = english(State::Shut(Shut::KeyMissing), &facts).lines;
            assert_eq!(missing.len(), 2, "{missing:?}");
        }
        assert_eq!(english(damaged, &facts()).lines.len(), 2);
    }

    /// The question can still be open while another page comes.
    #[test]
    fn only_a_page_that_the_reader_is_for_waits_for_it() {
        let facts = Facts {
            reader: Some(Reader::TouchId),
            ..facts()
        };
        for state in EVERY {
            let waits = matches!(
                state,
                State::Locked | State::Home | State::Change | State::Off
            );
            let waiting = english(state, &facts).waiting;
            assert_eq!(!waiting.is_empty(), waits, "{state:?}: {waiting}");
        }
    }

    #[test]
    fn a_page_offers_the_reader_only_for_what_it_can_do_now() {
        let lang = Lang::new("en", &[]);
        let with = Facts {
            opened_by: OpenedBy::Reader,
            login_on: true,
            reader: Some(Reader::TouchId),
            reader_on: true,
            ..facts()
        };
        assert_eq!(
            view(&lang, State::Locked, &with).use_reader.label,
            "Use Touch ID"
        );
        // It would begin a new history without the password.
        let gone = view(&lang, State::Gone, &with);
        assert_eq!(gone.use_reader, Words::default());

        // Both lines can be there after a crash, and only one switch can be on.
        let home = view(&lang, State::Home, &with);
        assert_eq!((home.login_on, home.reader_on), (false, true));
        let off = Facts {
            reader_on: false,
            ..with
        };
        let home = view(&lang, State::Home, &off);
        assert_eq!((home.login_on, home.reader_on), (true, false));

        // Turned off after it opened the history.
        for state in [State::Change, State::Off] {
            let (on, off) = (view(&lang, state, &with), view(&lang, state, &off));
            assert_eq!((on.old_needed, off.old_needed), (false, true));
            let asks = |view: &View| view.lines[0].contains("asks for you once more");
            assert!(asks(&on) && !asks(&off), "{state:?}");
        }
    }

    #[test]
    fn home_says_what_the_reader_answered() {
        let lang = Lang::new("en", &[]);
        let (touch_id, hello) = (Reader::TouchId, Reader::WindowsHello);
        let not_now = Refused::ReaderNotNow;
        for (reader, refused, says) in [
            (touch_id, not_now, "Touch ID cannot be used right now"),
            (hello, not_now, "Try again or restart the PC. The password"),
            (touch_id, Refused::Reader, "That did not work"),
            (hello, Refused::ReaderGone, "That did not work"),
        ] {
            let facts = Facts {
                reader: Some(reader),
                refused: Some(refused),
                ..facts()
            };
            let problem = view(&lang, State::Home, &facts).reader_problem;
            assert!(problem.contains(says), "{refused:?}: {problem}");
        }
    }

    #[test]
    fn home_names_everything_that_can_be_read_without_a_password() {
        let lang = Lang::new("en", &[]);
        let mut facts = facts();
        assert_eq!(view(&lang, State::Home, &facts).notice, "");
        facts.backups = 2;
        let backups = view(&lang, State::Home, &facts).notice;
        assert!(backups.starts_with("2 earlier backups in /backups can be read"));
        facts.plain_copy = Some(Path::new("/data/history.db.old"));
        let both = view(&lang, State::Home, &facts).notice;
        assert!(both.contains("/data/history.db.old") && both.ends_with(&backups));
        // On these pages it may be the last thing that opens.
        let pages = [State::Locked, State::KeyLost, State::Shut(Shut::KeyMissing)];
        for state in pages {
            let notice = view(&lang, state, &facts).notice;
            assert!(notice.contains("Do not delete it"), "{state:?}: {notice}");
        }
        // Nothing deletes it either before the password in the key file is whole again.
        facts.password_damaged = true;
        let notice = view(&lang, State::Home, &facts).notice;
        assert!(notice.contains("Do not delete it"), "{notice}");

        // It belongs to another history, whatever became of this one.
        facts.plain_copy = Some(Path::new("/data/history.db.kept-1.readable"));
        for state in pages.into_iter().chain([State::Home]) {
            let notice = view(&lang, state, &facts).notice;
            let is_named = notice.contains("set aside with an earlier history");
            assert!(is_named, "{state:?}: {notice}");
        }
    }

    #[test]
    fn only_a_pc_without_a_tpm_warns_about_the_pin() {
        let lang = Lang::new("en", &[]);
        for (reader, no_tpm, warns) in [
            (Reader::WindowsHello, true, true),
            (Reader::WindowsHello, false, false),
            (Reader::TouchId, true, false),
        ] {
            let facts = Facts {
                reader: Some(reader),
                no_tpm,
                ..facts()
            };
            let about = view(&lang, State::Home, &facts).reader.about;
            assert_eq!(about.contains("no TPM"), warns, "{reader:?} {no_tpm}");
        }
    }

    #[test]
    fn no_page_has_a_gap_in_its_sentences() {
        let refusals = [
            None,
            Some(Refused::Login),
            Some(Refused::ReaderNotNow),
            Some(Refused::ReaderGone),
            Some(Refused::Reader),
        ];
        for code in Lang::codes() {
            let lang = Lang::new(code, &[]);
            for state in EVERY {
                for reader in [None, Some(Reader::TouchId), Some(Reader::WindowsHello)] {
                    for (n, refused) in refusals.into_iter().enumerate() {
                        let facts = Facts {
                            plain_copy: Some(Path::new(if n % 2 == 0 {
                                "/data/history.db.old"
                            } else {
                                "/data/history.db.kept-1.readable"
                            })),
                            complete_copy: n % 2 == 0,
                            copy_failed: n == 4,
                            backups: n as u64,
                            damaged: 1,
                            opened_by: OpenedBy::Reader,
                            password_damaged: refused.is_none(),
                            reader,
                            reader_on: reader.is_some(),
                            no_tpm: true,
                            refused,
                            ..facts()
                        };
                        // All of its texts at once.
                        let mut view = view(&lang, state, &facts);
                        if reader.is_none() {
                            // Nobody asks.
                            view.waiting.clear();
                        }
                        // A name that is missing at the start or in the middle.
                        for line in &view.lines {
                            let gap = line.starts_with(' ') || line.contains("  ");
                            assert!(!gap, "{code} {state:?}: {line}");
                        }
                        let view = format!("{view:?}");
                        assert!(!view.contains("unlock."), "{code} {state:?}: {view}");
                        for name in ["file", "folder", "name", "count"] {
                            let gap = format!("{{{name}}}");
                            assert!(!view.contains(&gap), "{code} {state:?}: {view}");
                        }
                    }
                }
            }
        }
    }
}
