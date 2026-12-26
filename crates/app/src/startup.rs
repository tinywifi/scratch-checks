use crate::cli::Command;
use crate::data_folder::HISTORY;
use crate::health::OpenFolder;
use crate::instance::{self, Answer, Claim, Client, Server};
use crate::log;
use crate::settings::Settings;
use crate::update::{Fetch, Update, UpdateError, latest};
use hoardling_core::{Opened, Store};
use hoardling_sys::rights::{self, Ended, Starter};
use hoardling_sys::{Error, volume};
use slint::Timer;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const TRY_AGAIN: Duration = Duration::from_secs(1);

/// How often the old and the new copy look what the other one does.
const LOOK: Duration = Duration::from_millis(200);

/// The place and its folder, or the answer that the start ends with, and what `instance::claim` had
/// to say.
pub type First = (Result<(Server, PathBuf), Answer>, Option<OpenFolder>);

pub use hoardling_sys::autostart::Entry as LoginEntry;

/// For a command that starts nothing. `instance::claim` closes the folder and tells that only once,
/// which the next start has to show, and `quit` has to arrive also if it refuses the folder.
pub fn send(dir: &Path, command: &Command) -> Answer {
    let sent = |client: Client| client.send(command);
    match instance::running(dir).and_then(|running| running.map(sent).transpose()) {
        Ok(Some(answer)) => answer,
        Ok(None) if command.quits() || *command == Command::Hide => Ok(Vec::new()),
        Ok(None) => Err("Hoardling is not running".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// The start of a copy with administrator rights. `old` says what the one that asked for it is doing.
/// That one lets go of the place at its own start, and otherwise when it ends. As long as it is there
/// it goes on by itself once this copy has ended, so then nothing is said here.
pub fn take_over(dir: &Path, old: impl Fn() -> Starter, limit: Duration) -> First {
    let until = Instant::now() + limit;
    let mut notice = None;
    loop {
        match old() {
            Starter::Ended => break,
            Starter::NotOurs => return (Err(Ok(Vec::new())), None),
            Starter::StillRunning => {}
        }
        match claim(dir) {
            Ok((Claim::First(server), place, told)) => {
                return (Ok((server, place)), notice.or(told));
            }
            Ok((Claim::Running(_), _, told)) => notice = notice.or(told),
            Err(_) => return (Err(Ok(Vec::new())), None),
        }
        if Instant::now() >= until {
            return (Err(Err(OLD_STAYS.into())), notice);
        }
        thread::sleep(LOOK);
    }
    // Another start may have been faster.
    let (first, told) = first_or_sent(dir, &Command::Start { hidden: false });
    (first, notice.or(told))
}

/// Asks for administrator rights at a start if the person wants them, before the history is opened.
/// The answer is that of `take_over`: this copy goes on, or it ends because the new one has the place.
pub fn ask_for_rights(first: First, hidden: bool) -> (First, Rights) {
    // The person has to read that others could change the folder, before anything from it runs with
    // these rights.
    let (Ok((server, place)), None) = first else {
        return (first, Rights::default());
    };
    let wanted = Settings::load(&place).settings.elevated_mode;
    let can = rights::can_elevate();
    let elevation = elevation(wanted, instance::elevated(), false, can, hidden);
    let (first, prompt) = if elevation == Elevation::Restart {
        let (first, prompt) = make_way(server, place, rights::start_elevated, WAIT_FOR_NEW);
        (first, Some(prompt))
    } else {
        ((Ok((server, place)), None), None)
    };
    let elevation = Some(elevation);
    (first, Rights { elevation, prompt })
}

/// Lets go of the place for the new copy, and ends only when somebody has it.
fn make_way(
    server: Server,
    place: PathBuf,
    ask: impl FnOnce(&[&str]) -> Result<Option<Ended>, Error>,
    limit: Duration,
) -> (First, Prompt) {
    let ended = match ask_with_args(&place, ask) {
        Ok(ended) => ended,
        Err(prompt) => return ((Ok((server, place)), None), prompt),
    };
    drop(server);
    let until = Instant::now() + limit;
    let prompt = loop {
        thread::sleep(LOOK);
        if has_ended(&ended) {
            break Prompt::Ended;
        }
        if matches!(instance::running(&place), Ok(Some(_))) {
            return ((Err(Ok(Vec::new())), None), Prompt::Running);
        }
        if Instant::now() >= until {
            break Prompt::Failed;
        }
    };
    // Another start may have been faster, so there is no other way back to the history.
    let first = first_or_sent(&place, &Command::Start { hidden: false });
    (first, prompt)
}

/// `ask` is `rights::start_elevated`.
pub(crate) fn ask_with_args(
    data: &Path,
    ask: impl FnOnce(&[&str]) -> Result<Option<Ended>, Error>,
) -> Result<Ended, Prompt> {
    let args = restart_args(data, std::process::id()).ok_or(Prompt::Failed)?;
    match ask(&args.each_ref().map(String::as_str)) {
        Ok(Some(ended)) => Ok(ended),
        Ok(None) => Err(Prompt::Declined),
        Err(e) => {
            log::note("administrator", &e.to_string());
            Err(Prompt::Failed)
        }
    }
}

/// Also when nobody can tell: this copy stays then.
pub(crate) fn has_ended(new: &Ended) -> bool {
    !matches!(new(), Ok(false))
}

/// `instance::claim` for a folder on a drive that is known to be here. The error is for the person.
fn claim(dir: &Path) -> Result<(Claim, PathBuf, Option<OpenFolder>), String> {
    // Before it, since it writes to the folder already.
    check_place(dir)?;
    let claimed = instance::claim(dir);
    let claimed = claimed.map_err(|e| format!("{} cannot be used: {e}", dir.display()))?;
    // The drive of a folder that was only made now could not be asked before.
    check_place(&claimed.1)?;
    Ok(claimed)
}

fn check_place(dir: &Path) -> Result<(), String> {
    // The file can be a link to another drive.
    let history = dir.join(HISTORY);
    let volume = Volume::of(volume::is_remote(&history), || {
        volume::is_removable(&history)
    });
    may_open_on(volume, dir)
}

fn may_open_on(volume: Volume, dir: &Path) -> Result<(), String> {
    let place = history_place(volume);
    if place.open {
        return Ok(());
    }
    let note = place.note.unwrap_or_default();
    Err(format!("{note} The data folder is {}", dir.display()))
}

/// The place of the first instance and its folder, or as an error what the one that has the place
/// answered. Use only that folder from then on. The last is that of `instance::claim`, for the
/// person in both cases.
pub fn first_or_sent(dir: &Path, command: &Command) -> First {
    let opens = matches!(command, Command::Start { hidden: false } | Command::Show);
    if opens {
        allow_to_come_forward();
    }
    let mut notice = None;
    let mut tries = 0;
    let first = loop {
        tries += 1;
        let (claim, place, told) = match claim(dir) {
            Ok(claimed) => claimed,
            Err(why) => break Err(Err(why)),
        };
        // The second time the folder is closed already, and there is nothing to tell.
        notice = notice.or(told);
        let client = match claim {
            Claim::First(server) => break Ok((server, place)),
            Claim::Running(client) => client,
        };
        match client.send(command) {
            Ok(answer) => break Err(answer),
            // It was about to end. Only a start can safely be sent twice.
            Err(_) if opens && tries == 1 => {}
            Err(e) => break Err(Err(e.to_string())),
        }
    };
    (first, notice)
}

/// Opens the history for `then`. As long as that fails in a way that may pass, it tries again until
/// this time: after signing in, a backup or a virus scanner can have the file for itself.
pub fn open_history(
    path: PathBuf,
    until: Instant,
    then: impl FnOnce(Result<Opened, hoardling_core::Error>) + 'static,
) {
    match Store::open(&path) {
        Err(e) if e.may_pass() && Instant::now() < until => {
            Timer::single_shot(TRY_AGAIN, move || open_history(path, until, then));
        }
        opened => then(opened),
    }
}

/// The Hoardling that is running can bring its window to the front only if the program in front lets
/// it, and that is this one, or the console it was started from.
fn allow_to_come_forward() {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
        // SAFETY: takes no pointers.
        let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginCheck {
    /// What the switch shows.
    pub shows_on: bool,
    /// For the status screen, also when nothing failed.
    pub note: Option<&'static str>,
    /// What did not work, and the system's reason.
    pub failed: Option<(&'static str, String)>,
}

/// The look at the login entry at each start and after the switch was moved.
/// `set` is `Platform::set_autostart`.
pub fn check_login_entry(
    wanted: bool,
    found: Result<LoginEntry, Error>,
    set: impl FnOnce(bool) -> Result<(), Error>,
) -> LoginCheck {
    let check = |shows_on, note| LoginCheck {
        shows_on,
        note,
        failed: None,
    };
    let note = match found {
        Ok(LoginEntry::Current) if wanted => return check(true, None),
        Ok(LoginEntry::Missing) if wanted => Some(
            "The entry for start at login was missing or led to a program that is gone, so Hoardling wrote it again.",
        ),
        Ok(LoginEntry::Other) => {
            // macOS refuses the switch for a copy on a disk image or in a
            // temporary place.
            return check(
                false,
                Some(if cfg!(target_os = "macos") {
                    "The login entry starts another copy of Hoardling or starts it in another way. To have it start this one, turn the switch on in Hoardling from the Applications folder. To remove the entry, turn the switch on and off again there."
                } else {
                    "The login entry starts another copy of Hoardling or starts it in another way. Turn the switch on to have it start this one. To remove the entry, turn the switch on and off again."
                }),
            );
        }
        Ok(LoginEntry::SwitchedOff) if wanted => {
            return check(
                false,
                Some(
                    "Your system has switched off start at login for Hoardling. Allow it in the settings for startup apps of your computer.",
                ),
            );
        }
        Ok(LoginEntry::Current) => None,
        Ok(_) => return check(false, None),
        Err(_) => {
            return check(
                false,
                Some(if cfg!(target_os = "macos") {
                    "Hoardling could not read its login entry and left it as it is. Turning the switch on in Hoardling from the Applications folder writes it again."
                } else {
                    "Hoardling could not read its login entry and left it as it is. Turning the switch on writes it again."
                }),
            );
        }
    };
    let Err(e) = set(wanted) else {
        return check(wanted, note);
    };
    let text = if wanted {
        "Start at login could not be set up. Turn the switch on again in the settings."
    } else {
        "Hoardling still starts at login, because its entry could not be removed. Remove it in the settings for startup apps of your computer."
    };
    LoginCheck {
        shows_on: !wanted,
        note: None,
        failed: Some((text, e.to_string())),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Volume {
    Local,
    Removable,
    Network,
    Unknown,
}

impl Volume {
    /// `remote` is what `volume::is_remote` said. `removable` asks
    /// `volume::is_removable`, only after a "no" to the first: a share would
    /// make it wait for the server again. Its answer only decides a note, so an
    /// error there does not refuse the drive.
    pub fn of(remote: io::Result<bool>, removable: impl FnOnce() -> io::Result<bool>) -> Volume {
        match remote {
            Ok(true) => Volume::Network,
            Ok(false) if matches!(removable(), Ok(true)) => Volume::Removable,
            Ok(false) => Volume::Local,
            Err(_) => Volume::Unknown,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HistoryPlace {
    /// When false, show the note with the path and quit.
    pub open: bool,
    pub note: Option<&'static str>,
}

pub fn history_place(volume: Volume) -> HistoryPlace {
    let (open, note) = match volume {
        Volume::Local => (true, None),
        Volume::Removable => (
            true,
            Some(
                "The history is on a removable drive. Quit Hoardling before you take the drive out.",
            ),
        ),
        Volume::Network => (
            false,
            Some(
                "Hoardling does not open a history on a network drive, because that can damage it. To keep the history on this computer, set HOARDLING_DATA to a folder on it or use the portable version.",
            ),
        ),
        Volume::Unknown => (
            false,
            Some(
                "Hoardling cannot reach the drive that holds its data folder, so it did not open the history. Connect that drive and start Hoardling again.",
            ),
        ),
    };
    HistoryPlace { open, note }
}

/// Makes the folder if needed and writes a file in it. Do not call it for a
/// folder that `history_place` refused, nor before `instance::claim`, which
/// closes the folder to other accounts.
pub fn check_writable(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let probe = dir.join(format!("write-test-{}", std::process::id()));
    // A leftover or a link goes first. `create_new` then never writes through a
    // link that an elevated copy was given.
    let _ = fs::remove_file(&probe);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    // The folder took the file, which is what was asked.
    let _ = fs::remove_file(probe);
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemKind {
    LoginEntry,
    Settings,
    DataFolder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub kind: ProblemKind,
    /// Safe for the log.
    pub text: &'static str,
    /// For the status screen only: it can name folders and settings.
    pub reason: String,
}

/// `login` is `None` when the start failed before the login entry was looked
/// at. `settings` and `paused` are `settings::Loaded::cause` and `pause_recording`.
/// `data` is the error of `instance::claim` or of `check_writable`.
///
/// Each of them can be over while the app runs. So keep what it is made from and call this again
/// for the status screen.
pub fn start_problems(
    login: Option<&LoginCheck>,
    settings: Option<&str>,
    paused: bool,
    data: Option<&io::Error>,
) -> Vec<Problem> {
    let mut problems = Vec::new();
    let mut add = |kind, text, reason| problems.push(Problem { kind, text, reason });
    if let Some(e) = data {
        add(
            ProblemKind::DataFolder,
            "Hoardling cannot save in its data folder. Check that you may write to it and that the drive is not full.",
            e.to_string(),
        );
    }
    if let Some(reason) = settings {
        let text = if paused {
            "Recording is paused, because not all settings could be read. Correct the file settings.toml and start Hoardling again."
        } else {
            "Not all settings could be used. Correct the file settings.toml and start Hoardling again."
        };
        add(ProblemKind::Settings, text, reason.to_string());
    }
    if let Some((text, reason)) = login.and_then(|login| login.failed.as_ref()) {
        add(ProblemKind::LoginEntry, text, reason.clone());
    }
    problems
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Elevation {
    GoOn,
    Restart,
    /// Wanted, but the Windows prompt never appears by itself at login.
    NotAtLogin,
    /// The switch is not offered: this account cannot be elevated as itself, and
    /// with another account's password the copy would be somebody else.
    NotOffered,
}

impl Elevation {
    pub fn note(self) -> Option<&'static str> {
        match self {
            Elevation::GoOn | Elevation::Restart => None,
            Elevation::NotAtLogin => Some(
                "Hoardling started at login without administrator rights. To paste into administrator windows, quit it and start it again.",
            ),
            Elevation::NotOffered => Some("This mode needs an administrator account."),
        }
    }
}

/// `can_elevate` is `elevate::can_elevate()`, which also says no in an elevated
/// copy. `at_login` is the hidden start, and false when the switch was just
/// turned on.
pub fn elevation(
    wanted: bool,
    elevated: bool,
    restarted: bool,
    can_elevate: bool,
    at_login: bool,
) -> Elevation {
    if elevated {
        Elevation::GoOn
    } else if !can_elevate {
        Elevation::NotOffered
    // A restarted copy that is not elevated would otherwise ask for ever.
    } else if !wanted || restarted {
        Elevation::GoOn
    } else if at_login {
        Elevation::NotAtLogin
    } else {
        Elevation::Restart
    }
}

/// Marks the restarted copy.
pub const RESTARTED: &str = "--elevated";

/// The arguments for `elevate::restart_elevated`. The new process does not get
/// the environment, so it must be told the folder. It takes the folder over once the
/// process `old` has let go of it. `None` if the folder's name is not valid text.
pub fn restart_args(data: &Path, old: u32) -> Option<[String; 3]> {
    let data = std::path::absolute(data).ok()?;
    let data = data.into_os_string().into_string().ok()?;
    Some([RESTARTED.to_string(), data, old.to_string()])
}

/// How long the old copy watches the new one before it leaves, when the switch was just turned on.
/// Its history is open then, so the new one cannot have the place before that.
pub const WATCH_NEW: Duration = Duration::from_secs(5);

/// How long the new copy waits for the old one to leave.
pub const WAIT_FOR_OLD: Duration = Duration::from_secs(60);

/// How long the old copy waits at its start for the new one to take the place.
const WAIT_FOR_NEW: Duration = Duration::from_secs(30);

pub const OLD_STAYS: &str = "The Hoardling that was running does not close, so the administrator copy did not start. Quit it and start Hoardling again.";

/// For when the mode is turned off in an elevated copy.
pub const ELEVATED_UNTIL_QUIT: &str = "Hoardling keeps its administrator rights until you quit it.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    /// Accepted, and the new copy has the place, or is still there after `WATCH_NEW`,
    /// also when Windows gave no handle to watch it.
    Running,
    /// Accepted, but the new copy ended before that, also because it runs under
    /// another account.
    Ended,
    Declined,
    Failed,
}

/// What became of the wish for administrator rights, for the status screen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rights {
    pub elevation: Option<Elevation>,
    pub prompt: Option<Prompt>,
}

impl Rights {
    /// What the person reads after the start. That the mode is not offered is said beside its switch.
    pub fn note(self) -> Option<&'static str> {
        match (self.prompt, self.elevation) {
            (Some(prompt), _) => after_prompt(prompt, false).note,
            (None, Some(Elevation::NotAtLogin)) => Elevation::NotAtLogin.note(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AfterPrompt {
    pub quit: bool,
    /// The setting was saved for the new copy and has to be saved as off again.
    pub switch_back: bool,
    pub note: Option<&'static str>,
}

pub fn after_prompt(prompt: Prompt, turned_on: bool) -> AfterPrompt {
    let note = match prompt {
        Prompt::Running => None,
        Prompt::Ended => Some(
            "The administrator copy of Hoardling closed at once, so this one goes on without those rights. If this happens at every start, turn off the administrator mode in the settings.",
        ),
        Prompt::Declined => Some(
            "Hoardling goes on without administrator rights, so it cannot paste into administrator windows.",
        ),
        Prompt::Failed => Some(
            "Windows could not start Hoardling as administrator, so it goes on without those rights.",
        ),
    };
    AfterPrompt {
        quit: prompt == Prompt::Running,
        switch_back: turned_on && prompt != Prompt::Running,
        note,
    }
}

/// Whether this copy counts as elevated, asked once at the start. A restarted
/// copy does even if Windows would not say so. An elevated copy would lend its
/// rights to whatever can write the data folder, so when this is true it:
/// - starts no outside program, also none for a script and not "Open the folder"
/// - opens no outside editor
/// - takes no keys from `app_keystrokes`, to paste or to copy, in an
///   administrator window (the built-in suggestions still count)
/// - runs no script on a paste into an administrator window
///
/// Two more things are off only while `volume::lends_rights()` is true. Where Windows never asks, an
/// administrator is always elevated, and could not start Hoardling in any other way to have them. It:
/// - runs no scheduled backup
/// - does not start sync, so it listens for no computer, sends nothing, also not by hand, and
///   pairs with none (whoever can write `peers.toml` would get files read and written)
///
/// The command channel is limited by `instance` itself.
pub fn acts_elevated(windows_says: bool, restarted: bool) -> bool {
    windows_says || restarted
}

/// For the status screen while `volume::lends_rights()` is true and scheduled backups are on.
pub const NO_SCHEDULED_BACKUP: &str = "Scheduled backups do not run while Hoardling runs as administrator. Make a backup by hand, or quit it and start it without administrator rights.";

/// For the status screen of an elevated copy with paste scripts, and before such
/// a paste into an administrator window.
pub const NO_PASTE_SCRIPTS: &str = "Hoardling runs as administrator, so your scripts do not run on a paste into an administrator window. The clip goes there unchanged.";

/// The administrator windows the person said yes to, kept until Hoardling quits.
/// `T` is what `paste::target()` gives: one window of one run of a program.
#[derive(Debug)]
pub struct ElevatedPastes<T>(Vec<T>);

impl<T> Default for ElevatedPastes<T> {
    fn default() -> Self {
        ElevatedPastes(Vec::new())
    }
}

impl<T: PartialEq> ElevatedPastes<T> {
    /// A copy that is not elevated cannot paste there, and the paste says so.
    /// Without a target nothing is pasted, so there is nothing to ask.
    pub fn must_ask(&self, target: Option<&T>, administrator: bool, elevated: bool) -> bool {
        elevated && administrator && target.is_some_and(|target| !self.0.contains(target))
    }

    pub fn allow(&mut self, target: T) {
        self.0.push(target);
    }
}

const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const HOUR: Duration = Duration::from_secs(60 * 60);

/// Holds the time of the last try, the newest release date seen, and whether
/// the last try is to be repeated soon.
const UPDATE_FILE: &str = "update-check";

pub const UPDATE_OLDER: &str = "The update server sent an older release than before, so it was not used. If this stays, look for a new version on the Hoardling project page.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    UpToDate,
    Newer(Update),
    /// Say `UPDATE_OLDER`.
    Older,
    /// A whole sentence.
    Failed(String),
}

/// Whether this copy has its data beside it. Its download is a zip and not the setup, which would put
/// another copy with an empty history on the computer.
pub fn is_portable() -> bool {
    let program = std::env::current_exe().ok();
    let folder = program.as_deref().and_then(Path::parent);
    folder.is_some_and(|folder| folder.join("portable").is_file())
}

/// `None` when no check is due, and then nothing is fetched. Blocks for as long as
/// the server takes, so call it from a thread of its own: the worker has the history
/// to look after. It downloads only the release information.
///
/// shortcut: one signed release with a date far ahead makes all later ones
/// `Older`, and `Newer` is forgotten at a restart. Keep the newer version in the
/// file, and bound the date, if either shows up.
pub fn check_for_update(
    enabled: bool,
    data: &Path,
    now: SystemTime,
    fetch: &dyn Fetch,
    key: &str,
    current: &str,
) -> Option<Checked> {
    if !enabled {
        return None;
    }
    let cannot_note = |e: io::Error| {
        Some(Checked::Failed(format!(
            "Hoardling could not look for updates, because it cannot use a file in its data folder: {e}. Check that you may write there."
        )))
    };
    let file = data.join(UPDATE_FILE);
    let before = match fs::read_to_string(&file) {
        Ok(text) => text,
        // Damaged is as good as new, and is written over.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidData
            ) =>
        {
            String::new()
        }
        Err(e) => return cannot_note(e),
    };
    let mut lines = before.lines();
    let last = lines
        .next()
        .and_then(|line| line.parse().ok())
        .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)));
    let seen = lines.next().unwrap_or_default();
    let again = lines.next() == Some("again");
    let wait = if again { HOUR } else { DAY };
    if !update_due(last, now, wait) {
        return None;
    }
    let secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    // Not through a link: this copy may run as administrator, and what put the link there does not.
    let record = |date: &str, again: &str| {
        crate::settings::replace_private(&file, format!("{secs}\n{date}\n{again}\n").as_bytes())
    };
    // Written first: without it, every idle moment would try again.
    if let Err(e) = record(seen, "") {
        return cannot_note(e);
    }
    // The one more try does not earn another.
    let was_retry = again && !update_due(last, now, DAY);
    let checked = latest(fetch, key).and_then(|release| {
        // Dates are year, month, day, so they sort as text.
        if release.date.as_str() < seen {
            return Ok(Checked::Older);
        }
        // Losing the date only weakens the next comparison.
        let _ = record(&release.date, "");
        let update = release.newer_than(current)?;
        Ok(update.map_or(Checked::UpToDate, Checked::Newer))
    });
    Some(checked.unwrap_or_else(|e| {
        if matches!(e, UpdateError::Network(_)) && !was_retry {
            let _ = record(seen, "again");
        }
        Checked::Failed(format!(
            "Hoardling could not look for updates: {e}. It tries again later."
        ))
    }))
}

// A last try in the future means the clock was set back. Waiting for it to catch
// up could take years.
fn update_due(last: Option<SystemTime>, now: SystemTime, wait: Duration) -> bool {
    last.is_none_or(|last| now.duration_since(last).map_or(true, |since| since >= wait))
}

/// What the Win+V switch shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WinVSwitch {
    pub on: bool,
    pub note: Option<String>,
}

/// `wanted` is the setting, `taken` is `win_v::state()`, which belongs to the
/// account, and `registered` whether this copy holds Win+V as a hotkey.
pub fn win_v_switch(wanted: bool, taken: Result<bool, Error>, registered: bool) -> WinVSwitch {
    let (on, note) = match taken {
        // It works, whatever the list says or if it cannot be read.
        _ if wanted && registered => (true, None),
        Err(e) => (
            false,
            Some(format!(
                "Hoardling cannot read the Win+V setting: {e}. Start Hoardling again to retry."
            )),
        ),
        Ok(true) if wanted => (
            true,
            Some(
                "Win+V is not free yet. Sign out and sign in again. If that does not help, another program uses it."
                    .into(),
            ),
        ),
        Ok(false) if wanted => (
            false,
            Some("Hoardling does not have Win+V. Turn the switch on again to take it.".into()),
        ),
        Ok(true) => (
            false,
            Some(
                "Windows does not have Win+V back. If no other copy of Hoardling is meant to use it, turn the switch on and off again."
                    .into(),
            ),
        ),
        Ok(false) => (false, None),
    };
    WinVSwitch { on, note }
}

/// Say this after `win_v::give_back` worked.
pub const WIN_V_GIVEN_BACK: &str = "Windows uses Win+V again after you sign out and sign in.";

/// For an error of `win_v::take` or `give_back`.
pub fn win_v_failed(error: &Error) -> String {
    format!("Win+V was not changed: {error}. Leave the switch as it is, or try again.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_folder::tests::{not_tested, open_up};
    use minisign::{KeyAlgorithm, KeyPair};
    use std::cell::Cell;
    use std::sync::{Arc, Mutex};

    fn os(text: &str) -> Error {
        Error::Os(text.into())
    }

    fn check(
        wanted: bool,
        found: Result<LoginEntry, Error>,
        works: bool,
    ) -> (LoginCheck, Option<bool>) {
        let mut set = None;
        let checked = check_login_entry(wanted, found, |on| {
            set = Some(on);
            if works { Ok(()) } else { Err(os("no")) }
        });
        (checked, set)
    }

    #[test]
    fn login_entry_is_repaired() {
        use LoginEntry::{Current, Missing, Other, SwitchedOff};
        // wanted, found, what is set, what the switch shows, whether a note
        for (wanted, found, set, shows, noted) in [
            (true, Missing, Some(true), true, true),
            (true, Current, None, true, false),
            (true, Other, None, false, true),
            (true, SwitchedOff, None, false, true),
            (false, Current, Some(false), false, false),
            (false, Missing, None, false, false),
            (false, Other, None, false, true),
            (false, SwitchedOff, None, false, false),
        ] {
            let (checked, did) = check(wanted, Ok(found), true);
            let got = (
                did,
                checked.shows_on,
                checked.note.is_some(),
                checked.failed,
            );
            assert_eq!(got, (set, shows, noted, None), "{wanted} {found:?}");
        }
    }

    #[test]
    fn an_unreadable_entry_is_not_touched() {
        for wanted in [false, true] {
            let (checked, did) = check(wanted, Err(os("denied")), true);
            assert_eq!(did, None);
            assert!(!checked.shows_on && checked.note.is_some());
        }
    }

    #[test]
    fn a_failed_repair_says_what_is_true() {
        let add = check(true, Ok(LoginEntry::Missing), false).0;
        let remove = check(false, Ok(LoginEntry::Current), false).0;
        assert!(!add.shows_on && add.failed.unwrap().0.contains("Turn the switch on again"));
        assert!(remove.shows_on && remove.failed.unwrap().0.contains("still starts at login"));
    }

    #[test]
    fn failed_start_is_shown_with_its_reason() {
        let login = check(true, Ok(LoginEntry::Missing), false).0;
        let data = io::Error::other("disk full");
        let found = start_problems(Some(&login), Some("bad line 3"), true, Some(&data));
        let got: Vec<_> = found.iter().map(|p| (p.kind, p.reason.as_str())).collect();
        assert_eq!(
            got,
            [
                (ProblemKind::DataFolder, "disk full"),
                (ProblemKind::Settings, "bad line 3"),
                (ProblemKind::LoginEntry, "no"),
            ]
        );
        assert!(found[1].text.contains("Recording is paused"));
    }

    #[test]
    fn a_good_start_has_no_problems() {
        let login = check(true, Ok(LoginEntry::Current), true).0;
        assert_eq!(start_problems(Some(&login), None, false, None), []);
    }

    #[test]
    fn only_a_drive_that_is_known_to_be_here_is_opened() {
        let lost = || Err(io::ErrorKind::Other.into());
        for (volume, want) in [
            (Volume::of(Ok(false), || Ok(false)), Volume::Local),
            (Volume::of(Ok(false), || Ok(true)), Volume::Removable),
            (Volume::of(Ok(false), lost), Volume::Local),
            (Volume::of(Ok(true), || panic!("asked")), Volume::Network),
            (Volume::of(lost(), || panic!("asked")), Volume::Unknown),
        ] {
            assert_eq!(volume, want);
            let place = history_place(volume);
            let open = matches!(volume, Volume::Local | Volume::Removable);
            assert_eq!(place.open, open, "{volume:?}");
            assert_eq!(place.note.is_none(), volume == Volume::Local);
            let refused = may_open_on(volume, Path::new("shared"));
            assert_eq!(refused.is_ok(), open);
            assert!(refused.err().is_none_or(|why| why.ends_with("shared")));
        }
        assert_eq!(check_place(tempfile::tempdir().unwrap().path()), Ok(()));
    }

    #[test]
    fn a_folder_that_was_open_is_told_whoever_has_the_place() {
        if volume::lends_rights() {
            not_tested("it needs a start without administrator rights");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(HISTORY), "").unwrap();
        open_up(dir.path());
        let (first, notice) = first_or_sent(dir.path(), &Command::Hide);
        let (server, place) = first.unwrap();
        assert_eq!(notice, Some(OpenFolder::WasOpen));
        assert_eq!(place, crate::data_folder::resolve(dir.path()).unwrap());

        server.listen(|| false, |_| Ok(b"hidden".into())).unwrap();
        open_up(dir.path());
        let (second, notice) = first_or_sent(dir.path(), &Command::Hide);
        assert_eq!(second.err(), Some(Ok(b"hidden".into())));
        assert!(notice.is_some());
    }

    const SOON: Duration = Duration::from_secs(20);

    /// What the new copy ends with, if it does not get the place.
    fn ends_with(first: First) -> Option<Answer> {
        assert_eq!(first.1, None);
        first.0.err()
    }

    #[test]
    fn a_new_copy_takes_the_place_only_when_the_old_one_has_let_go() {
        let dir = tempfile::tempdir().unwrap();
        let server = first_or_sent(dir.path(), &Command::Show).0.unwrap().0;
        let still_there = || Starter::StillRunning;
        let refused = take_over(dir.path(), still_there, Duration::ZERO);
        assert_eq!(ends_with(refused), Some(Err(OLD_STAYS.into())));

        let let_go = Cell::new(Some(server));
        let looks = Cell::new(0);
        let old = || {
            looks.set(looks.get() + 1);
            if looks.get() == 3 {
                let_go.take();
            }
            Starter::StillRunning
        };
        let (first, _) = take_over(dir.path(), old, SOON);
        assert_eq!(looks.get(), 3);
        let (_server, place) = first.unwrap();
        // Nobody else gets it now.
        let next = instance::claim(&place).unwrap().0;
        assert!(matches!(next, Claim::Running(_)));
    }

    #[test]
    fn a_new_copy_hands_over_to_whoever_was_faster_than_it() {
        let dir = tempfile::tempdir().unwrap();
        let server = first_or_sent(dir.path(), &Command::Show).0.unwrap().0;
        server
            .listen(|| false, |command| Ok(command.name().into()))
            .unwrap();
        let first = take_over(dir.path(), || Starter::Ended, SOON);
        assert_eq!(ends_with(first), Some(Ok(b"start".into())));
    }

    #[test]
    fn a_new_copy_that_the_old_one_still_watches_ends_without_a_word() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let stranger = take_over(&data, || Starter::NotOurs, SOON);
        assert_eq!(ends_with(stranger), Some(Ok(Vec::new())));
        assert!(!data.exists());

        // A folder that others share is refused.
        fs::write(dir.path().join("holiday.jpg"), "sea").unwrap();
        open_up(dir.path());
        let refused = take_over(dir.path(), || Starter::StillRunning, SOON);
        assert_eq!(ends_with(refused), Some(Ok(Vec::new())));
        let alone = ends_with(take_over(dir.path(), || Starter::Ended, SOON));
        assert!(alone.unwrap().is_err());
    }

    fn held(dir: &Path) -> (Server, PathBuf) {
        first_or_sent(dir, &Command::Show).0.unwrap()
    }

    #[test]
    fn the_old_copy_ends_only_when_the_new_one_has_the_place() {
        let dir = tempfile::tempdir().unwrap();
        let (server, place) = held(dir.path());
        let taken = Arc::new(Mutex::new(None));
        let new = taken.clone();
        let (first, prompt) = make_way(
            server,
            place,
            |args| {
                assert_eq!(args[0], RESTARTED);
                assert_eq!(args[2], std::process::id().to_string());
                let data = PathBuf::from(args[1]);
                thread::spawn(move || {
                    // Slow to start.
                    thread::sleep(3 * LOOK);
                    let first = take_over(&data, || Starter::StillRunning, SOON);
                    new.lock().unwrap().replace(first.0.unwrap());
                });
                Ok(Some(Box::new(|| Ok(false))))
            },
            SOON,
        );
        assert_eq!(
            (ends_with(first), prompt),
            (Some(Ok(Vec::new())), Prompt::Running)
        );
        assert!(instance::running(dir.path()).unwrap().is_some());
    }

    #[test]
    fn the_old_copy_goes_on_with_the_place_when_there_is_no_new_one() {
        let gone: [(Result<Option<Ended>, Error>, Prompt); 5] = [
            (Ok(None), Prompt::Declined),
            (Err(os("no")), Prompt::Failed),
            (Ok(Some(Box::new(|| Ok(true)))), Prompt::Ended),
            (Ok(Some(Box::new(|| Err(os("no handle"))))), Prompt::Ended),
            // It is there and never gets that far.
            (Ok(Some(Box::new(|| Ok(false)))), Prompt::Failed),
        ];
        for (asked, want) in gone {
            let dir = tempfile::tempdir().unwrap();
            let (server, place) = held(dir.path());
            let ((first, _), prompt) = make_way(server, place, |_| asked, Duration::ZERO);
            assert_eq!(prompt, want);
            let (_server, place) = first.unwrap();
            let next = instance::claim(&place).unwrap().0;
            assert!(matches!(next, Claim::Running(_)), "{want:?}");
        }
    }

    #[test]
    fn the_old_copy_hands_over_when_a_third_one_was_faster() {
        let dir = tempfile::tempdir().unwrap();
        let (server, place) = held(dir.path());
        let third = dir.path().to_path_buf();
        let ended = move || {
            let (server, _) = held(&third);
            let echo = |command: Command| Ok(command.name().into());
            server.listen(|| false, echo).unwrap();
            Ok(true)
        };
        let (first, prompt) = make_way(server, place, |_| Ok(Some(Box::new(ended))), SOON);
        assert_eq!(prompt, Prompt::Ended);
        assert_eq!(ends_with(first), Some(Ok(b"start".into())));
    }

    #[test]
    fn a_folder_that_was_open_is_told_before_anything_runs_as_administrator() {
        let dir = tempfile::tempdir().unwrap();
        let first = (Ok(held(dir.path())), Some(OpenFolder::WasOpen));
        let ((first, notice), rights) = ask_for_rights(first, false);
        assert!(first.is_ok() && notice.is_some());
        assert_eq!(rights, Rights::default());
    }

    #[test]
    fn a_start_tells_what_became_of_the_rights() {
        let after = |elevation, prompt| {
            let elevation = Some(elevation);
            Rights { elevation, prompt }.note()
        };
        assert_eq!(after(Elevation::GoOn, None), None);
        assert_eq!(after(Elevation::NotOffered, None), None);
        let at_login = after(Elevation::NotAtLogin, None).unwrap();
        assert!(at_login.contains("at login"));
        for prompt in [Prompt::Declined, Prompt::Ended, Prompt::Failed] {
            assert!(after(Elevation::Restart, Some(prompt)).is_some());
        }
    }

    // As one to a drive that is not connected.
    #[cfg(unix)]
    #[test]
    fn a_history_that_is_a_link_to_nowhere_is_not_opened() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join(HISTORY);
        std::os::unix::fs::symlink(dir.path().join("gone").join(HISTORY), history).unwrap();
        let (first, _) = first_or_sent(dir.path(), &Command::Show);
        let why = first.err().unwrap().unwrap_err();
        assert!(why.contains("cannot reach the drive"), "{why}");
        assert!(why.contains(dir.path().to_str().unwrap()), "{why}");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_way_is_not_emptied() {
        let dir = tempfile::tempdir().unwrap();
        let kept = dir.path().join("kept");
        fs::write(&kept, "kept").unwrap();
        let probe = dir
            .path()
            .join(format!("write-test-{}", std::process::id()));
        std::os::unix::fs::symlink(&kept, probe).unwrap();
        check_writable(dir.path()).unwrap();
        assert_eq!(fs::read_to_string(kept).unwrap(), "kept");
    }

    #[test]
    fn a_folder_that_cannot_be_written_is_found() {
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("made");
        check_writable(&new).unwrap();
        assert_eq!(fs::read_dir(&new).unwrap().count(), 0);
        // In the way of the file, which stops root too.
        fs::create_dir(new.join(format!("write-test-{}", std::process::id()))).unwrap();
        assert!(check_writable(&new).is_err());
    }

    #[test]
    fn elevation_never_happens_by_itself_at_login() {
        use Elevation::{GoOn, NotAtLogin, Restart};
        assert_eq!(elevation(true, false, false, true, true), NotAtLogin);
        assert_eq!(elevation(true, false, false, true, false), Restart);
        assert_eq!(elevation(false, false, false, true, false), GoOn);
        assert_eq!(elevation(true, true, false, false, false), GoOn);
        assert_eq!(elevation(true, false, true, true, false), GoOn);
        assert!(NotAtLogin.note().is_some());
    }

    #[test]
    fn only_an_account_that_can_be_elevated_is_offered_the_mode() {
        for wanted in [false, true] {
            let got = elevation(wanted, false, false, false, false);
            assert_eq!(got, Elevation::NotOffered);
        }
    }

    #[test]
    fn the_new_copy_reads_the_arguments_of_a_restart() {
        let args = restart_args(Path::new("data"), 42).unwrap();
        let folder = std::path::absolute("data").unwrap();
        let command = crate::cli::parse(args.map(std::ffi::OsString::from));
        assert_eq!(command, Ok(crate::cli::Command::Elevated(folder, 42)));
    }

    #[test]
    fn the_old_copy_leaves_only_for_a_new_one_that_stays() {
        for turned_on in [false, true] {
            let stays = after_prompt(Prompt::Running, turned_on);
            assert!(stays.quit && !stays.switch_back && stays.note.is_none());
            for prompt in [Prompt::Ended, Prompt::Declined, Prompt::Failed] {
                let after = after_prompt(prompt, turned_on);
                assert!(!after.quit && after.note.is_some());
                assert_eq!(after.switch_back, turned_on);
            }
        }
    }

    #[test]
    fn a_restarted_copy_counts_as_elevated() {
        assert!(acts_elevated(false, true));
        assert!(acts_elevated(true, false));
        assert!(!acts_elevated(false, false));
    }

    #[test]
    fn an_administrator_window_is_asked_about_until_the_answer_is_yes() {
        let mut pastes = ElevatedPastes::default();
        assert!(!pastes.must_ask(Some(&1), false, true));
        assert!(!pastes.must_ask(Some(&1), true, false));
        assert!(pastes.must_ask(Some(&1), true, true));
        assert!(pastes.must_ask(Some(&1), true, true));
        pastes.allow(1);
        assert!(!pastes.must_ask(Some(&1), true, true));
        assert!(pastes.must_ask(Some(&2), true, true));
        assert!(!pastes.must_ask(None, true, true));
    }

    // Answers like the download server, with a signed manifest.
    struct Site {
        manifest: String,
        signature: String,
        asked: Cell<usize>,
    }

    impl Site {
        fn new(pair: &KeyPair, version: &str, date: &str) -> Site {
            let platform = if cfg!(target_os = "macos") {
                "macos"
            } else if cfg!(target_arch = "aarch64") {
                "windows-aarch64"
            } else {
                "windows-x86_64"
            };
            let hash = "0".repeat(64);
            let manifest = format!(
                "version = \"{version}\"\ndate = {date}\n[{platform}]\nfile = \"a.exe\"\n\
                 size = 1\nsha256 = \"{hash}\"\nurl = \"https://example.com/a.exe\"\n"
            );
            let signature = minisign::sign(None, &pair.sk, manifest.as_bytes(), None, None)
                .unwrap()
                .into_string();
            Site {
                manifest,
                signature,
                asked: Cell::new(0),
            }
        }
    }

    impl Fetch for Site {
        fn get(&self, url: &str, _: usize) -> Result<Vec<u8>, UpdateError> {
            self.asked.set(self.asked.get() + 1);
            let page = if url.ends_with(".minisig") {
                &self.signature
            } else {
                &self.manifest
            };
            Ok(page.clone().into_bytes())
        }
    }

    fn pair() -> (KeyPair, String) {
        let pair = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap();
        let key = pair.pk.to_base64();
        (pair, key)
    }

    #[test]
    fn update_check_runs_once_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let (pair, key) = pair();
        let site = Site::new(&pair, "1.0.0", "2026-05-01");
        let start = UNIX_EPOCH + 100 * DAY;
        let check = |on, now| check_for_update(on, dir.path(), now, &site, &key, "1.0.0");
        let second = Duration::from_secs(1);

        assert_eq!(check(false, start), None);
        assert_eq!(site.asked.get(), 0);
        assert_eq!(check(true, start), Some(Checked::UpToDate));
        assert_eq!(site.asked.get(), 2);
        assert_eq!(check(true, start + DAY - second), None);
        assert_eq!(site.asked.get(), 2);
        assert_eq!(check(true, start + DAY), Some(Checked::UpToDate));
        // Asleep for a week, then a clock set back.
        assert!(check(true, start + 8 * DAY).is_some());
        assert!(check(true, start + 2 * DAY).is_some());
        assert_eq!(check(true, start + 2 * DAY + second), None);
        assert_eq!(site.asked.get(), 8);
    }

    #[test]
    fn a_failed_try_counts_and_an_old_release_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let (pair, key) = pair();
        let start = UNIX_EPOCH + 100 * DAY;
        let check = |site: &Site, days: u32| {
            check_for_update(true, dir.path(), start + days * DAY, site, &key, "1.0.0")
        };

        let newer = Site::new(&pair, "1.1.0", "2026-05-01");
        assert!(matches!(check(&newer, 0), Some(Checked::Newer(u)) if u.version == "1.1.0"));
        let forged = Site::new(&self::pair().0, "9.0.0", "2027-01-01");
        assert!(matches!(check(&forged, 1), Some(Checked::Failed(_))));
        assert_eq!(check(&forged, 1), None);
        // The forged date of 2027 was not remembered.
        let same = Site::new(&pair, "1.1.0", "2026-05-01");
        assert!(matches!(check(&same, 4), Some(Checked::Newer(_))));
        let old = Site::new(&pair, "1.0.5", "2026-04-01");
        assert_eq!(check(&old, 5), Some(Checked::Older));
        assert_eq!(check(&old, 6), Some(Checked::Older));
    }

    #[test]
    fn no_network_is_tried_once_more_after_an_hour() {
        struct Down;
        impl Fetch for Down {
            fn get(&self, _: &str, _: usize) -> Result<Vec<u8>, UpdateError> {
                Err(UpdateError::Network("down".into()))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let (_, key) = pair();
        let start = UNIX_EPOCH + 100 * DAY;
        let check = |after| check_for_update(true, dir.path(), start + after, &Down, &key, "1.0.0");
        assert!(matches!(check(Duration::ZERO), Some(Checked::Failed(_))));
        assert_eq!(check(HOUR - Duration::from_secs(1)), None);
        assert!(check(HOUR).is_some());
        assert_eq!(check(2 * HOUR), None);
        assert!(check(HOUR + DAY).is_some());
        assert!(check(2 * HOUR + DAY).is_some());
    }

    #[test]
    fn a_time_file_that_cannot_be_read_stops_the_check() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(UPDATE_FILE)).unwrap();
        let (pair, key) = pair();
        let site = Site::new(&pair, "1.0.0", "2026-05-01");
        let got = check_for_update(true, dir.path(), UNIX_EPOCH + DAY, &site, &key, "1.0.0");
        assert!(matches!(got, Some(Checked::Failed(_))));
        assert_eq!(site.asked.get(), 0);
    }

    #[test]
    fn win_v_shows_the_real_state() {
        // wanted, taken, registered, shown, whether a note
        for (wanted, taken, registered, on, noted) in [
            (true, true, true, true, false),
            (true, true, false, true, true),
            (true, false, true, true, false),
            (true, false, false, false, true),
            (false, true, false, false, true),
            (false, false, false, false, false),
        ] {
            let got = win_v_switch(wanted, Ok(taken), registered);
            let got = (got.on, got.note.is_some());
            assert_eq!(got, (on, noted), "{wanted} {taken} {registered}");
        }
        assert!(win_v_switch(true, Err(os("denied")), true).on);
        let broken = win_v_switch(true, Err(os("denied")), false);
        assert!(!broken.on && broken.note.unwrap().contains("denied"));
        assert!(win_v_failed(&os("no room")).contains("no room"));
    }
}
