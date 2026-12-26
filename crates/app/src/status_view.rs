//! What the status screen says and what its buttons do, as plain data and functions. Only
//! `old_settings` asks the drive.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use hoardling_sys::Blocked;

use crate::backup_plan::Trouble;
use crate::data_folder::HISTORY;
use crate::health::{self, ListenerFault, NotSaved, OpenFolder, Problem, SettingsFault, names};
use crate::help;
use crate::lang::Lang;
use crate::settings::{self, Every};
use crate::startup::{self, Checked, Elevation, LoginEntry, ProblemKind, Prompt};
use crate::sync_view;
use crate::transfer_view::{age, size};

/// Everything the screen is filled from. The app has it from its own parts.
pub struct Known {
    pub now: SystemTime,
    /// The folder with the history, the settings and the log.
    pub data: PathBuf,
    pub health: health::Status,
    /// The clock time of the pause, as the language writes it. `Health` does not know it.
    pub paused_since: Option<String>,
    /// From `startup::start_problems`, made anew for each fill. The one about the data folder is
    /// over when a copy was saved or `startup::check_writable` has worked since.
    pub start: Vec<startup::Problem>,
    pub wants_login: bool,
    /// What `autostart::current` says now, without the error.
    pub login: Option<Result<LoginEntry, ()>>,
    /// What `instance::claim` found.
    pub folder: Option<OpenFolder>,
    /// What `hoardling_core::lock::plain_copy` found.
    pub readable_copy: Option<PathBuf>,
    /// What `old_settings` found. `None` until it has answered.
    pub old_settings: Option<Option<String>>,
    /// The damaged history whose clips are still to be copied, from `Opened::recovered_from` or
    /// `Store::set_aside`. `None` when the copy has ended or the file is gone.
    pub old_history: Option<PathBuf>,
    /// What `Store::is_damaged` says about the history in use.
    pub damaged: bool,
    /// The last trouble of a `Step`, until `Off`, `Waiting`, or `Made` without a `tell`.
    pub backup_failed: Option<Trouble>,
    /// `BackupPlan::foreign` names a folder, to be asked after each `run`. `Ran::foreign` is only
    /// news, and comes once.
    pub foreign_backups: bool,
    pub backups: Every,
    /// When the newest one was made, or that there is none. `None` until the folder has answered.
    pub last_backup: Option<Result<Option<SystemTime>, ()>>,
    pub elevated: bool,
    pub elevation: Option<Elevation>,
    pub prompt: Option<Prompt>,
    pub removable: bool,
    /// The folder of this copy has the file `portable`.
    pub portable: bool,
    /// The number of clips and the bytes of the file. `None` until they were counted.
    pub history: Option<Result<(u64, u64), ()>>,
    pub sync: bool,
    /// `Loaded::never_send` is `None`.
    pub never_send_is_cut: bool,
    /// What `Reach::faults` says now.
    pub sync_faults: Vec<sync_view::Fault>,
    pub looks_for_updates: bool,
    /// The version in `Checked::Newer`.
    pub newer: Option<String>,
    pub checked: Option<Checked>,
    /// The file is there. It is not before the first note.
    pub has_log: bool,
    /// The end before this start cut off work on the history.
    pub ended_early: bool,
}

/// What a button does. The app does it, and the words for it are here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// Marks this file in its folder, with `hoardling_sys::open::mark`.
    Show(PathBuf),
    /// Opens the settings at this one, by its id in `help`.
    Setting(&'static str),
    /// Opens the list of keys.
    Keys,
    StartListener,
    /// `Loaded::save` once more.
    SaveSettings,
    AskPermission,
    /// Records without these settings, as in `Problem::Unread`.
    RecordAnyway(Vec<Option<&'static str>>),
    /// Copies `Known::old_history` into this history, with `Rescue`. Does nothing while that runs.
    Rescue,
    /// `Store::set_aside`, then a new history, and then the same as `Rescue`. Does nothing while
    /// that runs.
    NewHistory,
    Resume,
    /// A second one before the first has ended does nothing.
    Download,
}

/// The label of a button and its description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Words {
    pub label: String,
    pub text: String,
}

impl Act {
    pub fn words(&self, lang: &Lang) -> Words {
        let key = match self {
            Act::Show(path) => {
                let file = path.file_name().unwrap_or_default().to_string_lossy();
                return Words {
                    text: lang.say("status.act-text.folder", &[("file", &file)]),
                    ..words(lang, "folder")
                };
            }
            Act::RecordAnyway(ids) if !ids.is_empty() => {
                let what = names(lang, ids);
                return Words {
                    text: lang.say("status.act-text.record-anyway-partly", &[("what", &what)]),
                    ..words(lang, "record-anyway")
                };
            }
            Act::RecordAnyway(_) => "record-anyway",
            Act::Setting(_) => "setting",
            Act::Keys => "keys",
            Act::StartListener => "try-again",
            Act::SaveSettings => "save-again",
            Act::AskPermission => "allow",
            Act::Rescue => "rescue",
            Act::NewHistory => "new-history",
            Act::Resume => "resume",
            Act::Download => "download",
        };
        words(lang, key)
    }
}

fn words(lang: &Lang, act: &str) -> Words {
    Words {
        label: lang.say(&format!("status.act.{act}"), &[]),
        text: lang.say(&format!("status.act-text.{act}"), &[]),
    }
}

/// Something that does not work, or something that a person chose and that has consequences.
#[derive(Clone, PartialEq, Eq)]
pub struct Point {
    /// No two have the same. The copied facts hold it up to the first blank.
    pub id: String,
    /// False for a choice.
    pub fault: bool,
    pub sentence: String,
    /// What to do. Empty if there is nothing, or if the sentence says it.
    pub todo: String,
    /// What the system said about it. It can name folders, and stays out of the copied facts.
    pub reason: String,
    pub act: Option<Act>,
    /// The button is filled. Only for the first fault that Hoardling can do something about.
    pub main: bool,
    pub other: Option<Act>,
}

impl Point {
    fn new(id: &str, fault: bool, sentence: String, todo: String) -> Point {
        Point {
            id: id.into(),
            fault,
            sentence,
            todo,
            reason: String::new(),
            act: None,
            main: false,
            other: None,
        }
    }

    fn act(self, act: Act) -> Point {
        Point {
            act: Some(act),
            ..self
        }
    }

    /// The words of the system come in its own language, in the frame `status.{frame}`. Without any
    /// the point stays as it is.
    fn reason(self, lang: &Lang, frame: &str, reason: &str) -> Point {
        if reason.is_empty() {
            return self;
        }
        let reason = lang.say(&format!("status.{frame}"), &[("reason", reason)]);
        Point { reason, ..self }
    }
}

pub struct Fact {
    pub id: &'static str,
    pub name: String,
    pub value: String,
    pub act: Option<Act>,
}

/// All that stands on the screen.
pub struct Page {
    pub title: String,
    pub headline: String,
    /// What a screen reader says before a fault, since only a dot shows it.
    pub needs_attention: String,
    pub points: Vec<Point>,
    pub facts: Vec<Fact>,
    /// What to send with a report.
    pub report: String,
    /// It marks the log in its folder.
    pub log: Option<Words>,
    /// Where the data folder is, for a copy that cannot open it.
    pub place: String,
    pub copy: Words,
}

pub fn page(lang: &Lang, known: &Known) -> Page {
    let points = points(lang, known);
    let report = match known.has_log {
        true => "status.report",
        false => "status.report-no-log",
    };
    Page {
        title: lang.say("status.title", &[]),
        headline: headline(lang, known, &points),
        needs_attention: lang.say("status.needs-attention", &[]),
        points,
        facts: facts(lang, known),
        report: lang.say(report, &[]),
        log: (known.has_log && opens_folders(known)).then(|| words(lang, "log")),
        place: match opens_folders(known) {
            true => String::new(),
            false => place(lang, known),
        },
        copy: words(lang, "copy"),
    }
}

fn place(lang: &Lang, known: &Known) -> String {
    let path = known.data.display().to_string();
    lang.say("status.place", &[("path", &path)])
}

fn setting<'a>(lang: &'a Lang, id: &'a str) -> &'a str {
    help::entry(id).map_or("", |entry| lang.label(entry))
}

/// A fault that has its words in `status.what` and `status.todo`. `named` is a setting or a file.
fn fault(lang: &Lang, id: &str, named: &str) -> Point {
    let mac = cfg!(target_os = "macos") && ["login-other", "login-unread"].contains(&id);
    let todo = format!("status.todo.{id}{}", if mac { "-mac" } else { "" });
    let what = lang.say(&format!("status.what.{id}"), &[]);
    let values = [("setting", setting(lang, named)), ("file", named)];
    Point::new(id, true, what, lang.say(&todo, &values))
}

fn choice(lang: &Lang, id: &str) -> Point {
    let what = lang.say(&format!("status.choice.{id}"), &[]);
    let todo = lang.say(&format!("status.choice-todo.{id}"), &[]);
    Point::new(id, false, what, todo)
}

/// An administrator copy starts no other program, and the one that shows folders is one. That one
/// takes no path in the form that `data_folder` keeps where Windows has no other way to write it.
fn opens_folders(known: &Known) -> bool {
    let path = known.data.as_os_str().as_encoded_bytes();
    !known.elevated && !path.starts_with(br"\\?\")
}

fn show(known: &Known, file: &str) -> Option<Act> {
    opens_folders(known).then(|| Act::Show(known.data.join(file)))
}

fn of_health(lang: &Lang, problem: &Problem, known: &Known) -> Point {
    let id = match problem {
        Problem::Hotkey(fault) => format!("hotkey {}", fault.command),
        other => other.key().into(),
    };
    let act = match problem {
        Problem::Unread(_)
        | Problem::NotRead(_)
        | Problem::RecordsWithout(_)
        | Problem::SettingsNotSaved(SettingsFault::Damaged) => show(known, settings::FILE),
        Problem::BrokenRules(lists) => lists.first().copied().map(Act::Setting),
        Problem::NotSaved(NotSaved::Damaged) => Some(Act::NewHistory),
        Problem::NotSaved(NotSaved::Full | NotSaved::Locked | NotSaved::NotWritable) => {
            show(known, HISTORY)
        }
        // To go on is the same try then, and also ends what the recording waits for.
        Problem::Listener(ListenerFault::NotStarted) => {
            (!known.health.waits()).then_some(Act::StartListener)
        }
        Problem::SettingsNotSaved(SettingsFault::Other(_)) => Some(Act::SaveSettings),
        Problem::RulesNotAllowed(_) | Problem::Pasting(Blocked::NeedsPermission) => {
            (!known.elevated).then_some(Act::AskPermission)
        }
        Problem::Hotkey(fault) if fault.command == "win-v" => Some(Act::Setting("win-v")),
        Problem::Hotkey(_) => Some(Act::Keys),
        Problem::SyncPort => Some(Act::Setting("sync")),
        _ => None,
    };
    let point = Point::new(&id, true, problem.sentence(lang), problem.todo(lang));
    Point {
        act,
        other: match problem {
            Problem::Unread(ids) => Some(Act::RecordAnyway(ids.clone())),
            _ => None,
        },
        ..point.reason(lang, "reason", problem.reason())
    }
}

/// A copy from before an update is named when the history file itself was gone. It was not
/// damaged, and Hoardling deletes it by itself some day.
pub fn is_update_copy(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    name.contains(".before-")
}

/// The heaviest first: who can read the clips, what is not saved, what is saved and should not be,
/// what does not work, what does not start, and after them what a person chose.
pub fn points(lang: &Lang, known: &Known) -> Vec<Point> {
    let mut points = Vec::new();
    let health = &known.health;
    let of_health = |problem| of_health(lang, problem, known);
    let start = |kind| known.start.iter().find(|problem| problem.kind == kind);
    let in_data = |id, file: &str| Point {
        act: show(known, file),
        ..fault(lang, id, file)
    };
    // These sentences say themselves what to do.
    let said = |id: &str, sentence, setting| {
        Point::new(id, true, sentence, String::new()).act(Act::Setting(setting))
    };
    let name = |path: &Path| {
        let file = path.file_name().unwrap_or_default();
        file.to_string_lossy().into_owned()
    };

    points.extend(known.folder.iter().map(|open| {
        let todo = open.todo(lang, known.portable);
        let point = Point::new(open.key(), true, open.sentence(lang), todo);
        let point = point.reason(lang, "reason", open.reason());
        // Each of them asks for something that is done in this folder or with it.
        let place = place(lang, known);
        Point {
            act: show(known, HISTORY),
            reason: match &*point.reason {
                "" => place,
                said => format!("{said}\n{place}"),
            },
            ..point
        }
    }));
    let readable = known.readable_copy.iter();
    points.extend(readable.map(|path| in_data("readable-copy", &name(path))));

    // It has one of these places, by what it means for the clips.
    let cause = start(ProblemKind::Settings);
    let of_file = matches!(
        health.recording,
        Some(Problem::Unread(_) | Problem::NotRead(_) | Problem::RecordsWithout(_))
    );
    let mut recording = health.recording.as_ref().map(|problem| {
        let reason = cause.filter(|_| of_file);
        let reason = reason.map_or("", |cause| cause.reason.as_str());
        of_health(problem).reason(lang, "settings-reason", reason)
    });
    if health.recording == Some(Problem::NoHistory) {
        points.extend(recording.take());
    }
    points.extend(health.saving.iter().map(of_health));
    // The other one says more exactly what is lost.
    if let Some(problem) = start(ProblemKind::DataFolder).filter(|_| health.saving.is_none()) {
        let point = in_data("data-folder", HISTORY);
        points.push(point.reason(lang, "reason", &problem.reason));
    }
    if known.damaged && health.saving != Some(Problem::NotSaved(NotSaved::Damaged)) {
        let what = lang.say("status.what.damaged-in-use", &[]);
        let todo = lang.say("status.todo.not-saved-damaged", &[]);
        points.push(Point::new("damaged-in-use", true, what, todo).act(Act::NewHistory));
    }

    if matches!(health.recording, Some(Problem::RecordsWithout(_))) {
        points.extend(recording.take());
    }
    let old = known.old_settings.iter().flatten();
    points.extend(old.map(|file| Point {
        other: Some(Act::Setting("skip-apps")),
        ..in_data("old-settings", file)
    }));
    points.extend(health.rules.iter().map(of_health));
    points.extend(recording);

    points.extend(health.listener.iter().map(of_health));
    points.extend(health.settings.iter().map(of_health));
    points.extend(known.old_history.iter().map(|path| {
        let id = match is_update_copy(path) {
            true => "lost-history",
            false => "damaged-history",
        };
        let point = in_data(id, &name(path));
        Point {
            other: point.act.clone(),
            ..point.act(Act::Rescue)
        }
    }));

    points.extend(health.pasting.iter().map(of_health));
    points.extend(health.hotkeys.iter().map(of_health));
    if let Some(cause) = cause.filter(|_| !of_file) {
        let point = in_data("settings-partly", settings::FILE);
        points.push(point.reason(lang, "settings-reason", &cause.reason));
    }
    if known.sync && !known.elevated {
        points.extend(health.sync.iter().map(of_health));
        let faults = known.sync_faults.iter();
        points.extend(faults.map(|fault| {
            let id = format!("sync {}", fault.id);
            said(&id, fault.sentence.clone(), "sync")
        }));
    }
    let foreign = known.foreign_backups.then_some(Trouble::Foreign);
    for (id, trouble) in [("backup", known.backup_failed), ("backup-foreign", foreign)] {
        points.extend(trouble.map(|it| said(id, it.sentence(lang), "scheduled-backup")));
    }

    let login = |id| fault(lang, id, "autostart").act(Act::Setting("autostart"));
    // The person can have seen to it since.
    let is_as_wanted = match known.login {
        Some(Ok(LoginEntry::Current)) => known.wants_login,
        Some(Ok(LoginEntry::Missing | LoginEntry::SwitchedOff)) => !known.wants_login,
        _ => false,
    };
    if let Some(problem) = start(ProblemKind::LoginEntry).filter(|_| !is_as_wanted) {
        let point = match known.wants_login {
            true => login("login-not-set"),
            false => fault(lang, "login-not-removed", ""),
        };
        points.push(point.reason(lang, "reason", &problem.reason));
    } else {
        points.extend(match known.login {
            Some(Ok(LoginEntry::Other)) => Some(login("login-other")),
            Some(Ok(LoginEntry::SwitchedOff)) if known.wants_login => {
                Some(fault(lang, "login-off", ""))
            }
            Some(Err(())) => Some(login("login-unread")),
            _ => None,
        });
    }
    let administrator = |point: Point| point.act(Act::Setting("elevated-mode"));
    match known.prompt {
        Some(Prompt::Ended) => {
            points.push(administrator(fault(
                lang,
                "elevation-ended",
                "elevated-mode",
            )));
        }
        Some(Prompt::Failed) => points.push(fault(lang, "elevation-failed", "")),
        _ => {}
    }
    if known.checked == Some(Checked::Older) {
        points.push(fault(lang, "update-older", ""));
    }

    if health.paused {
        let mut point = choice(lang, "paused").act(Act::Resume);
        if let Some(since) = &known.paused_since {
            point.sentence = lang.say("status.choice.paused-since", &[("since", since)]);
        }
        points.push(point);
    }
    if known.ended_early {
        points.push(choice(lang, "ended-early"));
    }
    if known.elevated {
        points.push(administrator(choice(lang, "administrator")));
    } else if known.prompt == Some(Prompt::Declined) {
        points.push(administrator(choice(lang, "declined")));
    } else if known.elevation == Some(Elevation::NotAtLogin) {
        points.push(choice(lang, "login-rights"));
    }
    if known.removable {
        points.push(choice(lang, "removable"));
    }
    if let Some(first) = points.iter_mut().find(|p| p.fault && p.act.is_some()) {
        first.main = true;
    }
    points
}

/// Nobody knows yet if everything works, because a part of the app or the drive has not answered.
fn is_starting(known: &Known) -> bool {
    !known.health.ready || known.login.is_none() || known.old_settings.is_none()
}

/// The answer to "is my copy saved?" and "does the rest work?" in one line.
fn headline(lang: &Lang, known: &Known, points: &[Point]) -> String {
    let faults = points.iter().filter(|point| point.fault).count() as u64;
    match (faults, known.health.paused) {
        (0, true) => lang.say("status.paused", &[]),
        (0, false) if is_starting(known) => lang.say("status.starting", &[]),
        (0, false) if known.health.win_v_waits => lang.say("status.all-but-win-v", &[]),
        (0, false) => lang.say("status.all-well", &[]),
        (_, true) => lang.count("status.faults-paused", faults, &[]),
        (_, false) => lang.count("status.faults", faults, &[]),
    }
}

/// Whether what is copied now gets into the history, as it should.
fn records(known: &Known) -> bool {
    let health = &known.health;
    let folder = |problem: &startup::Problem| problem.kind == ProblemKind::DataFolder;
    health.ready
        && !health.paused
        && health.recording.is_none()
        && health.saving.is_none()
        && health.listener != Some(Problem::Listener(ListenerFault::NotStarted))
        && !known.start.iter().any(folder)
}

pub fn facts(lang: &Lang, known: &Known) -> Vec<Fact> {
    let value =
        |key: &str, values: &[(&str, &str)]| lang.say(&format!("status.value.{key}"), values);
    let fact = |id, value| Fact {
        id,
        name: lang.say(&format!("status.fact.{id}"), &[]),
        value,
        act: None,
    };
    let mut facts = Vec::new();
    // Otherwise a point says it.
    if records(known) {
        facts.push(fact("recording", value("recording-on", &[])));
    }
    let held = match known.history {
        _ if known.health.recording == Some(Problem::NoHistory) => value("history-locked", &[]),
        Some(Ok((clips, bytes))) => {
            let clips = lang.count("clips", clips, &[]);
            let size = size(lang, bytes);
            value("history", &[("clips", &clips), ("size", &size)])
        }
        Some(Err(())) => value("unknown", &[]),
        None => value("asking", &[]),
    };
    facts.push(fact("history", held));
    let setting_of_backups = [("setting", setting(lang, "scheduled-backup"))];
    let backup = match known.last_backup {
        None => value("asking", &[]),
        Some(Err(())) => value("unknown", &[]),
        Some(Ok(None)) if known.backups == Every::Off => value("backup-off", &setting_of_backups),
        Some(Ok(None)) => value("no-backup", &[]),
        Some(Ok(Some(made))) => {
            let age = age(lang, made, known.now);
            let values = [("age", age.as_str()), setting_of_backups[0]];
            match known.backups {
                Every::Off => value("backup-old", &values),
                every if is_overdue(every, made, known.now) => value("backup-overdue", &values),
                _ => age,
            }
        }
    };
    facts.push(fact("backup", backup));
    let sync = match (known.sync, known.elevated) {
        (false, _) => "sync-off",
        (true, true) => "sync-administrator",
        (true, false) if known.never_send_is_cut => "sync-cut",
        (true, false) => "sync-on",
    };
    let never_send = [("setting", setting(lang, "never-send-apps"))];
    facts.push(fact("sync", value(sync, &never_send)));
    if known.health.win_v_waits {
        facts.push(fact("win-v", value("win-v-later", &[])));
    }

    let newer = known.newer.as_deref().unwrap_or_default();
    let compared = match &known.checked {
        // The download is the setup, which would put a second copy beside this one.
        _ if !newer.is_empty() && known.portable => "version-newer-portable",
        _ if !newer.is_empty() => "version-newer",
        // An answer from before it was switched off grows old.
        _ if !known.looks_for_updates => "version-off",
        Some(Checked::UpToDate) => "version-newest",
        Some(Checked::Failed(_)) => "version-failed",
        Some(_) => "version-unknown",
        // It is due once a day, and the answer of yesterday is not kept.
        None => "version-soon",
    };
    let values = [
        ("version", env!("CARGO_PKG_VERSION")),
        ("newer", newer),
        ("setting", setting(lang, "update-check")),
    ];
    facts.push(Fact {
        act: (compared == "version-newer").then_some(Act::Download),
        ..fact("version", value(compared, &values))
    });
    facts
}

/// By a day more than the plan leaves between two, since the computer can have been off.
fn is_overdue(every: Every, made: SystemTime, now: SystemTime) -> bool {
    let days = match every {
        Every::Off => return false,
        Every::Day => 2,
        Every::Week => 8,
    };
    now.duration_since(made)
        .is_ok_and(|age| age > Duration::from_secs(days * 24 * 60 * 60))
}

/// What "Copy the facts" puts on the clipboard, always in English. It names the kinds of what the
/// screen shows and not the reasons, which can hold folders and names. `lines` are the last ones of
/// `log::recent`.
pub fn copied(known: &Known, lines: &[String]) -> String {
    let english = Lang::new("en", &[]);
    let points = points(&english, known);
    let list = |fault: bool, more: &[&str]| {
        let points = points.iter().filter(|point| point.fault == fault);
        // Behind the blank stands which hotkey or which computer.
        let ids = points.map(|point| point.id.split(' ').next().unwrap_or_default());
        let ids: Vec<&str> = ids.chain(more.iter().copied()).collect();
        match ids.is_empty() {
            true => "none".to_string(),
            false => ids.join(", "),
        }
    };
    let mut more = Vec::new();
    if is_starting(known) {
        more.push("starting");
    }
    if known.sync {
        more.push("sync");
    }
    if known.health.win_v_waits {
        more.push("win-v-later");
    }
    let history = known.history.and_then(Result::ok).map(|(clips, bytes)| {
        let clips = english.count("clips", clips, &[]);
        format!("{clips}, {}", size(&english, bytes))
    });
    format!(
        "Hoardling {}\nSystem: {} {}\nHistory: {}\nFaults: {}\nStates: {}\n\n{}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        history.as_deref().unwrap_or("not counted"),
        list(true, &[]),
        list(false, &more),
        lines.join("\n"),
    )
}

/// The newest settings file that could not be read and that `Loaded::save` put aside, by its name
/// in the data folder. A person who has seen to it deletes it, and until then nobody knows if the
/// rules in it are missed. To be asked on a worker, when the screen opens and after settings were
/// saved.
pub fn old_settings(data: &Path) -> Option<String> {
    let start = format!("{}.bad", settings::FILE);
    // The first has no number.
    let number = |file: &String| {
        let end = file.strip_prefix(&start)?;
        match end {
            "" => Some(0),
            end => end.parse::<u64>().ok(),
        }
    };
    let entries = fs::read_dir(data).into_iter().flatten().flatten();
    entries
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|file| number(file).is_some())
        .max_by_key(number)
}

/// One change of the rows on the screen. The rows that come are those of the wanted list with the
/// same number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Remove(usize),
    Insert(usize),
    Replace(usize),
}

/// How the rows with the ids `shown` become those with the ids `wanted`, in this order and without
/// making a row anew that stays, so that its button keeps the focus.
pub fn steps(shown: &[&str], wanted: &[&str]) -> Vec<Step> {
    let mut rows = shown.to_vec();
    let mut steps = Vec::new();
    for at in (0..rows.len()).rev() {
        if !wanted.contains(&rows[at]) {
            rows.remove(at);
            steps.push(Step::Remove(at));
        }
    }
    for (at, id) in wanted.iter().enumerate() {
        match rows.iter().skip(at).position(|row| row == id) {
            Some(0) => steps.push(Step::Replace(at)),
            found => {
                if let Some(further) = found {
                    rows.remove(at + further);
                    steps.push(Step::Remove(at + further));
                }
                rows.insert(at, id);
                steps.push(Step::Insert(at));
            }
        }
    }
    // None when an id is there twice, which would otherwise leave a row too many.
    for at in (wanted.len()..rows.len()).rev() {
        steps.push(Step::Remove(at));
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::{Event, Health, HotkeyFault, Recording, Unlogged, WhyNoHotkey};
    use crate::rules_view::compile;
    use hoardling_sys::Pasted;

    const MINUTE: Duration = Duration::from_secs(60);
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    fn english() -> Lang {
        Lang::new("en", &[])
    }

    fn well() -> Known {
        let now = SystemTime::UNIX_EPOCH + 20_000 * DAY;
        Known {
            now,
            data: "data".into(),
            health: after(vec![]),
            paused_since: None,
            start: Vec::new(),
            wants_login: true,
            login: Some(Ok(LoginEntry::Current)),
            folder: None,
            readable_copy: None,
            old_settings: Some(None),
            old_history: None,
            damaged: false,
            backup_failed: None,
            foreign_backups: false,
            backups: Every::Day,
            last_backup: Some(Ok(Some(now - 181 * MINUTE))),
            elevated: false,
            elevation: None,
            prompt: None,
            ended_early: false,
            removable: false,
            portable: false,
            history: Some(Ok((1204, 50_540_000))),
            sync: false,
            never_send_is_cut: false,
            sync_faults: Vec::new(),
            looks_for_updates: true,
            newer: None,
            checked: Some(Checked::UpToDate),
            has_log: true,
        }
    }

    /// What a start without a fault sends, and then these.
    fn after(events: Vec<Event>) -> health::Status {
        let mut health = Health::default();
        let start = [
            Event::Recording(Recording::On),
            Event::ListenerStarted,
            Event::Hotkeys(Vec::new()),
        ];
        for event in start.into_iter().chain(events) {
            health.handle(event);
        }
        health.status().clone()
    }

    fn with(event: Event) -> Known {
        Known {
            health: after(vec![event]),
            ..well()
        }
    }

    fn problem(kind: ProblemKind) -> startup::Problem {
        startup::Problem {
            kind,
            text: "",
            reason: "Access is denied. (os error 5)".into(),
        }
    }

    fn hotkey(command: &str, why: WhyNoHotkey) -> HotkeyFault {
        HotkeyFault {
            command: command.into(),
            keys: Unlogged("Ctrl+Shift+V".into()),
            why,
        }
    }

    fn unread() -> Recording {
        Recording::Unread(vec!["skip_apps".into()])
    }

    /// Every fault, as many at once as there can be.
    fn everything() -> Known {
        let refused = WhyNoHotkey::Other(Unlogged("Access is denied.".into()));
        let events = vec![
            Event::NotSaved(NotSaved::Full),
            Event::Recording(Recording::Without(vec!["skip_apps".into()])),
            Event::RulesNotAllowed(vec!["skip-windows"]),
            Event::ListenerFailed(ListenerFault::NotStarted),
            Event::SettingsNotSaved(SettingsFault::Other(Unlogged("The disk is full.".into()))),
            Event::MayUseApps(false),
            Event::Hotkeys(vec![
                hotkey("hotkey", WhyNoHotkey::Taken),
                hotkey("win-v", refused),
            ]),
            Event::SyncListens(false),
        ];
        Known {
            health: after(events),
            start: [
                ProblemKind::DataFolder,
                ProblemKind::Settings,
                ProblemKind::LoginEntry,
            ]
            .map(problem)
            .into(),
            login: Some(Ok(LoginEntry::Missing)),
            folder: Some(OpenFolder::WasOpen),
            readable_copy: Some("data/hoardling.db.old".into()),
            old_settings: Some(Some("settings.toml.bad".into())),
            old_history: Some("data/hoardling.db.kept-17".into()),
            damaged: true,
            backup_failed: Some(Trouble::Missing),
            foreign_backups: true,
            elevation: Some(Elevation::NotAtLogin),
            prompt: Some(Prompt::Ended),
            removable: true,
            ended_early: true,
            sync: true,
            sync_faults: vec![sync_view::Fault {
                id: "a1b2 unreached".into(),
                sentence: "“Mira's laptop” was not reached.".into(),
            }],
            checked: Some(Checked::Older),
            ..well()
        }
    }

    fn ids(known: &Known) -> Vec<String> {
        let points = points(&english(), known).into_iter();
        points.map(|point| point.id).collect()
    }

    type Row = (String, Option<Act>, Option<Act>);

    fn row(id: &str, act: Option<Act>, other: Option<Act>) -> Row {
        (id.into(), act, other)
    }

    fn rows(known: &Known) -> Vec<Row> {
        let points = points(&english(), known).into_iter();
        points.map(|p| (p.id, p.act, p.other)).collect()
    }

    fn file(name: &str) -> Option<Act> {
        Some(Act::Show(Path::new("data").join(name)))
    }

    #[test]
    fn the_heaviest_comes_first_and_each_has_its_buttons() {
        use Act::*;
        let sync = || Some(Setting("sync"));
        let backups = || Some(Setting("scheduled-backup"));
        let settings = || file("settings.toml");
        let mut order = vec![
            row("folder-was-open", file("hoardling.db"), None),
            row("readable-copy", file("hoardling.db.old"), None),
            row("not-saved-full", file("hoardling.db"), None),
            row("damaged-in-use", Some(NewHistory), None),
            row("records-without", settings(), None),
            row(
                "old-settings",
                file("settings.toml.bad"),
                Some(Setting("skip-apps")),
            ),
            row("rules-not-allowed", Some(AskPermission), None),
            row("not-started", Some(StartListener), None),
            row("settings-not-saved", Some(SaveSettings), None),
            row(
                "damaged-history",
                Some(Rescue),
                file("hoardling.db.kept-17"),
            ),
            row("needs-permission", Some(AskPermission), None),
            row("hotkey hotkey", Some(Keys), None),
            row("hotkey win-v", Some(Setting("win-v")), None),
            row("sync-port", sync(), None),
            row("sync a1b2 unreached", sync(), None),
            row("backup", backups(), None),
            row("backup-foreign", backups(), None),
            row("login-not-set", Some(Setting("autostart")), None),
            row("elevation-ended", Some(Setting("elevated-mode")), None),
            row("update-older", None, None),
            row("ended-early", None, None),
            row("login-rights", None, None),
            row("removable", None, None),
        ];
        let mut known = everything();
        assert_eq!(rows(&known), order);

        // What rules out one of them stands in the same place, or in its own.
        known.health.saving = Some(Problem::NotSaved(NotSaved::Damaged));
        order[2] = row("not-saved-damaged", Some(NewHistory), None);
        let in_use = order.remove(3);
        assert_eq!(rows(&known), order);
        known.health.saving = None;
        order[2] = row("data-folder", file("hoardling.db"), None);
        order.insert(3, in_use);
        assert_eq!(rows(&known), order);
        known.health.settings = Some(Problem::SettingsNotSaved(SettingsFault::Damaged));
        order[8] = row("settings-not-saved-damaged", settings(), None);
        assert_eq!(rows(&known), order);

        known.health.recording = Some(Problem::Unread(Vec::new()));
        order.remove(4);
        order.insert(6, row("settings", settings(), Some(RecordAnyway(vec![]))));
        // Nobody may listen as long as nothing is recorded.
        order[7] = row("not-started", None, None);
        assert_eq!(rows(&known), order);
        known.health.recording = Some(Problem::BrokenRules(vec!["skip-patterns", "file-rules"]));
        order[6] = row("rules", Some(Setting("skip-patterns")), None);
        order.insert(13, row("settings-partly", settings(), None));
        assert_eq!(rows(&known), order);
        known.health.recording = Some(Problem::NoHistory);
        order.remove(6);
        order.insert(2, row("no-history", None, None));
        assert_eq!(rows(&known), order);
        known.health.recording = Some(Problem::NotRead(Vec::new()));
        known.health.paused = true;
        order.remove(2);
        order.remove(12);
        order.insert(6, row("settings-unread", settings(), None));
        order.insert(20, row("paused", Some(Resume), None));
        assert_eq!(rows(&known), order);

        // Nobody is reached while sync is off, or as administrator.
        known.sync = false;
        order.retain(|(id, ..)| !id.starts_with("sync"));
        assert_eq!(rows(&known), order);
        known.sync = true;
        known.elevated = true;
        let ids = ids(&known);
        assert_eq!(ids[ids.len() - 2..], ["administrator", "removable"]);
        assert!(!ids.iter().any(|id| id.starts_with("sync")));
    }

    #[test]
    fn a_button_does_what_it_says() {
        let lang = english();
        let button = |id: &str, known: &Known| {
            let mut points = points(&lang, known).into_iter();
            let act = points.find(|point| point.id == id).unwrap().act;
            act.unwrap().words(&lang)
        };
        // Two can have the same label, so the description says which it is, and never where a file is.
        let known = everything();
        for (id, label, text) in [
            (
                "not-saved-full",
                "Open the data folder",
                "Shows hoardling.db in the data folder.",
            ),
            (
                "not-started",
                "Try again",
                "Starts watching the clipboard again.",
            ),
            (
                "settings-not-saved",
                "Try again",
                "Writes the settings into their file again.",
            ),
            (
                "damaged-in-use",
                "Begin a new history",
                "Sets the damaged history aside, begins a new one and copies the clips that can still be read into it.",
            ),
            (
                "damaged-history",
                "Get my clips back",
                "Copies the clips that can still be read into this history. The old file stays as it is.",
            ),
        ] {
            let words = button(id, &known);
            assert_eq!((&*words.label, &*words.text), (label, text));
        }
    }

    #[test]
    fn what_the_system_said_stands_below_its_fault() {
        let known = everything();
        let reason = |id: &str| {
            let mut points = points(&english(), &known).into_iter();
            points.find(|point| point.id == id).unwrap().reason
        };
        for (id, said) in [
            ("folder-was-open", "The data folder is here: data"),
            ("not-saved-full", ""),
            (
                "records-without",
                "Found in settings.toml: Access is denied. (os error 5)",
            ),
            ("settings-not-saved", "Reason: The disk is full."),
            ("hotkey hotkey", ""),
            ("hotkey win-v", "Reason: Access is denied."),
            ("login-not-set", "Reason: Access is denied. (os error 5)"),
        ] {
            assert_eq!(reason(id), said, "{id}");
        }
    }

    #[test]
    fn a_folder_that_is_open_to_others_says_where_it_is_and_how_to_move_it() {
        let point = |open, portable, data: &str| {
            let known = Known {
                folder: Some(open),
                portable,
                data: data.into(),
                ..well()
            };
            points(&english(), &known).remove(0)
        };
        let denied = || OpenFolder::NotClosed(Unlogged("Access is denied.".into()));
        for open in [OpenFolder::WasOpen, OpenFolder::Drive, OpenFolder::Link] {
            for portable in [false, true] {
                let point = point(open.clone(), portable, "data");
                assert_eq!(point.act, file("hoardling.db"));
                assert_eq!(point.reason, "The data folder is here: data");
                let moves_all = point.todo.contains("with the program in it");
                assert_eq!(moves_all, portable && open == OpenFolder::Drive);
                let sets = point.todo.contains("set HOARDLING_DATA to its new place");
                assert_eq!(sets, !portable && open == OpenFolder::Drive);
            }
        }
        assert_eq!(
            point(denied(), false, "data").reason,
            "Reason: Access is denied.\nThe data folder is here: data"
        );

        // The system would refuse to show it.
        let known = Known {
            folder: Some(denied()),
            data: r"\\?\C:\Data.".into(),
            ..well()
        };
        let page = page(&english(), &known);
        assert!(page.points[0].act.is_none() && page.log.is_none());
        assert_eq!(page.place, r"The data folder is here: \\?\C:\Data.");
    }

    #[test]
    fn one_button_is_filled_and_it_repairs_the_first_fault() {
        let filled = |known: &Known| -> Vec<String> {
            let points = points(&english(), known).into_iter();
            points.filter(|p| p.main).map(|p| p.id).collect()
        };
        assert_eq!(filled(&everything()), ["folder-was-open"]);
        assert_eq!(filled(&with(Event::Recording(unread()))), ["settings"]);
        assert_eq!(
            filled(&Known {
                prompt: Some(Prompt::Failed),
                login: Some(Ok(LoginEntry::Other)),
                ..with(Event::ListenerFailed(ListenerFault::ClipboardBusy))
            }),
            ["login-other"]
        );
        assert!(filled(&with(Event::Recording(Recording::Paused))).is_empty());
    }

    #[test]
    fn a_pause_and_a_choice_are_no_faults_but_a_pause_is_said_first() {
        let said = |known: &Known| {
            let page = page(&english(), known);
            (page.headline, page.points.iter().any(|p| p.fault))
        };
        let administrator = Known {
            elevated: true,
            ..well()
        };
        let mut paused = with(Event::Recording(Recording::Paused));
        for (known, headline) in [
            (well(), "Everything works."),
            (administrator, "Everything works."),
            (paused, "Recording is paused."),
        ] {
            assert_eq!(said(&known), (headline.into(), false));
        }
        paused = with(Event::Recording(Recording::Paused));
        paused.folder = Some(OpenFolder::Drive);
        assert_eq!(
            said(&paused).0,
            "Recording is paused, and one thing needs attention."
        );
        paused.login = Some(Err(()));
        assert_eq!(
            said(&paused).0,
            "Recording is paused, and 2 things need attention."
        );
        paused.health.paused = false;
        assert_eq!(said(&paused).0, "2 things need attention.");

        // Nothing has been heard of the listener, the login entry or the drive yet.
        let starting = Known {
            health: health::Status::default(),
            ..well()
        };
        assert_eq!(facts(&english(), &starting)[0].id, "history");
        let no_login = Known {
            login: None,
            ..well()
        };
        let no_drive = Known {
            old_settings: None,
            ..well()
        };
        for starting in [starting, no_login, no_drive] {
            assert_eq!(said(&starting).0, "Hoardling is still starting.");
        }
    }

    /// The other facts stay as they are.
    #[test]
    fn it_says_that_it_records_beside_no_fault_that_keeps_it_from_it() {
        let lang = english();
        let all = |known: &Known| -> Vec<String> {
            let facts = facts(&lang, known).into_iter();
            facts.map(|f| format!("{}: {}", f.name, f.value)).collect()
        };
        let version = env!("CARGO_PKG_VERSION");
        let calm = [
            "Recording: on".to_string(),
            "History: 1,204 clips, 48.2 MB".into(),
            "Last backup: 3 hours ago".into(),
            "Sync: off".into(),
            format!("Version: {version}, the newest"),
        ];
        assert_eq!(all(&well()), calm);

        let sorts = [
            NotSaved::Full,
            NotSaved::Damaged,
            NotSaved::Locked,
            NotSaved::NotWritable,
            NotSaved::Other,
        ];
        let mut stops: Vec<Known> = sorts.map(|why| with(Event::NotSaved(why))).into();
        stops.extend(
            [
                Event::Recording(Recording::Paused),
                Event::Recording(unread()),
                Event::Recording(Recording::Without(Vec::new())),
                Event::Recording(Recording::BrokenRules(vec!["skip-patterns"])),
                Event::Recording(Recording::PausedUnread(Vec::new())),
                Event::ListenerFailed(ListenerFault::NotStarted),
            ]
            .map(with),
        );
        stops.push(Known {
            start: vec![problem(ProblemKind::DataFolder)],
            ..well()
        });
        for known in stops {
            assert_eq!(all(&known), calm[1..], "{:?}", ids(&known));
        }
        let mut locked = with(Event::Recording(Recording::NoHistory));
        for history in [None, locked.history] {
            locked.history = history;
            let mut said = calm[1..].to_vec();
            said[0] = "History: locked".into();
            assert_eq!(all(&locked), said);
        }
        for (history, said) in [
            (None, "History: being looked up"),
            (Some(Err(())), "History: could not be looked up"),
        ] {
            let not_counted = Known { history, ..well() };
            assert_eq!(all(&not_counted)[1], said);
        }

        let why = || Unlogged(String::new());
        let mut goes_on: Vec<Known> = [
            Event::ListenerFailed(ListenerFault::ClipboardBusy),
            Event::ListenerFailed(ListenerFault::NotRead),
            Event::RulesNotAllowed(vec!["skip-windows"]),
            Event::SettingsNotSaved(SettingsFault::Other(why())),
            Event::Hotkeys(vec![hotkey("hotkey", WhyNoHotkey::Taken)]),
            Event::MayUseApps(false),
        ]
        .map(with)
        .into();
        goes_on.extend([
            Known {
                folder: Some(OpenFolder::NotClosed(why())),
                ..well()
            },
            Known {
                backup_failed: Some(Trouble::Replaced),
                ..well()
            },
            Known {
                damaged: true,
                ..well()
            },
            Known {
                start: vec![problem(ProblemKind::LoginEntry)],
                login: Some(Ok(LoginEntry::Missing)),
                ..well()
            },
        ]);
        for known in goes_on {
            assert_eq!(all(&known), calm, "{:?}", ids(&known));
            assert_eq!(ids(&known).len(), 1);
        }
    }

    /// The person sees to it in the settings of Hoardling or of the system.
    #[test]
    fn a_login_fault_ends_when_the_entry_is_as_wanted() {
        use LoginEntry::*;
        let failed = || vec![problem(ProblemKind::LoginEntry)];
        for (start, wants_login, login, said) in [
            (failed(), true, None, "login-not-set"),
            (failed(), true, Some(Ok(Missing)), "login-not-set"),
            (failed(), true, Some(Err(())), "login-not-set"),
            (failed(), true, Some(Ok(Current)), ""),
            (failed(), false, None, "login-not-removed"),
            (failed(), false, Some(Ok(Current)), "login-not-removed"),
            (failed(), false, Some(Ok(Missing)), ""),
            (failed(), false, Some(Ok(SwitchedOff)), ""),
            (vec![], true, Some(Ok(SwitchedOff)), "login-off"),
            (vec![], false, Some(Ok(SwitchedOff)), ""),
            (vec![], false, Some(Ok(Missing)), ""),
        ] {
            let known = Known {
                start,
                wants_login,
                login,
                ..well()
            };
            assert_eq!(ids(&known).concat(), said, "{wants_login} {login:?}");
        }
    }

    fn value(id: &str, known: &Known) -> String {
        let mut facts = facts(&english(), known).into_iter();
        facts.find(|fact| fact.id == id).unwrap().value
    }

    #[test]
    fn a_backup_says_if_there_will_be_another() {
        let at = |age: Duration| Some(Ok(Some(well().now - age)));
        for (backups, last_backup, said) in [
            (Every::Day, None, "being looked up"),
            (Every::Day, Some(Err(())), "could not be looked up"),
            (Every::Day, Some(Ok(None)), "none yet"),
            (
                Every::Off,
                Some(Ok(None)),
                "none, because “Back up regularly” is off",
            ),
            (Every::Day, at(DAY + 23 * 60 * MINUTE), "47 hours ago"),
            (
                Every::Day,
                at(3 * DAY),
                "3 days ago, so a new one is overdue",
            ),
            (Every::Week, at(8 * DAY), "8 days ago"),
            (
                Every::Week,
                at(9 * DAY),
                "9 days ago, so a new one is overdue",
            ),
            (
                Every::Off,
                at(90 * DAY),
                "90 days ago, and “Back up regularly” is off",
            ),
        ] {
            let known = Known {
                backups,
                last_backup,
                ..well()
            };
            assert_eq!(value("backup", &known), said);
        }
    }

    #[test]
    fn the_version_says_only_what_is_known() {
        let version = env!("CARGO_PKG_VERSION");
        let off = ", not compared with the newest, because “Look for updates” is off";
        for (checked, looks_for_updates, said) in [
            (Some(Checked::UpToDate), true, ", the newest"),
            (Some(Checked::UpToDate), false, off),
            (Some(Checked::Failed("No network.".into())), false, off),
            (
                Some(Checked::Failed("No network.".into())),
                true,
                ", but looking for a newer one failed. It is tried again later.",
            ),
            (Some(Checked::Older), true, ", not compared with the newest"),
            (
                None,
                true,
                ". Hoardling looks for a newer one within a day.",
            ),
            (None, false, off),
        ] {
            let known = Known {
                checked,
                looks_for_updates,
                ..well()
            };
            assert_eq!(value("version", &known), format!("{version}{said}"));
            assert!(facts(&english(), &known).iter().all(|f| f.act.is_none()));
        }
        for portable in [false, true] {
            let known = Known {
                newer: Some("9.1.0".into()),
                portable,
                ..well()
            };
            assert!(value("version", &known).contains("and 9.1.0 is out"));
            let last = facts(&english(), &known).pop().unwrap();
            assert_eq!(last.act, (!portable).then_some(Act::Download));
        }
    }

    #[test]
    fn an_administrator_copy_does_not_say_that_it_syncs() {
        for (sync, elevated, said) in [
            (false, false, "off"),
            (false, true, "off"),
            (true, false, "on"),
            (true, true, "off while Hoardling runs as administrator"),
        ] {
            let known = Known {
                sync,
                elevated,
                ..well()
            };
            assert_eq!(value("sync", &known), said);
            assert_eq!(ids(&known), &["administrator"][..usize::from(elevated)]);
        }
        let administrator = Known {
            elevated: true,
            ..well()
        };
        let point = points(&english(), &administrator).remove(0);
        assert!(point.todo.contains("no scheduled backups"));
    }

    #[test]
    fn it_does_not_say_that_all_is_sent_while_the_apps_to_leave_out_are_not_known() {
        let cut = "on, but nothing is sent automatically, because “Never send from these apps” \
                   could not be read whole";
        for (sync, elevated, said) in [
            (false, false, "off"),
            (true, true, "off while Hoardling runs as administrator"),
            (true, false, cut),
        ] {
            let known = Known {
                sync,
                elevated,
                never_send_is_cut: true,
                ..well()
            };
            assert_eq!(value("sync", &known), said);
        }
    }

    #[test]
    fn it_does_not_say_that_everything_works_before_win_v_does() {
        let known = with(Event::WinVWaits(true));
        let headline = |known: &Known| headline(&english(), known, &points(&english(), known));
        let all_but = "Everything works, but Win+V only after you sign in to Windows again.";
        assert_eq!(headline(&known), all_but);
        assert_eq!(
            value("win-v", &known),
            "works after you sign in to Windows again"
        );
        assert!(copied(&known, &[]).contains("States: win-v-later\n"));

        let starting = Known {
            login: None,
            ..known
        };
        assert_eq!(headline(&starting), "Hoardling is still starting.");

        let then = |event| Known {
            health: after(vec![Event::WinVWaits(true), event]),
            ..well()
        };
        let paused = then(Event::Recording(Recording::Paused));
        assert_eq!(headline(&paused), "Recording is paused.");
        let known = then(Event::WinVWaits(false));
        assert_eq!(headline(&known), "Everything works.");
        assert!(facts(&english(), &known).iter().all(|f| f.id != "win-v"));
    }

    #[test]
    fn recording_in_spite_of_the_settings_is_offered_only_where_it_works() {
        let lang = english();
        let settings = |state| Known {
            start: vec![problem(ProblemKind::Settings)],
            ..with(Event::Recording(state))
        };
        let first = |state| points(&lang, &settings(state)).remove(0);
        let found = "Found in settings.toml: Access is denied. (os error 5)";

        let point = first(unread());
        assert!(point.todo.contains("settings.toml") && point.reason == found);
        assert_eq!(
            point.other.unwrap().words(&lang).text,
            "Records without “Apps to leave out”, until you start Hoardling again."
        );
        let point = first(Recording::Unread(Vec::new()));
        assert_eq!(
            point.other.unwrap().words(&lang).text,
            "Records everything, also from the apps you left out, until you start Hoardling again."
        );

        let point = first(Recording::BrokenRules(vec!["skip-patterns"]));
        assert!(point.other.is_none() && point.reason.is_empty());

        // It stays said, after that and while the person has paused as well.
        for (state, said) in [
            (Recording::Without(Vec::new()), &["records-without"][..]),
            (
                Recording::PausedUnread(Vec::new()),
                &["settings-unread", "paused"],
            ),
        ] {
            assert_eq!(ids(&settings(state.clone())), said);
            let point = first(state);
            assert!(point.other.is_none() && point.reason == found);
        }
    }

    #[test]
    fn an_administrator_copy_opens_no_other_program() {
        for state in [None, Some(Problem::Unread(Vec::new()))] {
            let mut known = everything();
            known.elevated = true;
            known.health.saving = None;
            known.health.recording = state;
            for point in points(&english(), &known) {
                let outside = matches!(point.act, Some(Act::Show(_) | Act::AskPermission));
                assert!(!outside, "{}", point.id);
            }
            // It says the way instead, since some of the points name a file in it.
            for has_log in [false, true] {
                known.has_log = has_log;
                let page = page(&english(), &known);
                assert!(page.log.is_none());
                assert_eq!(page.place, "The data folder is here: data");
            }
        }
        let page = page(&english(), &everything());
        assert!(page.log.is_some() && page.place.is_empty());
    }

    #[test]
    fn only_a_log_that_is_there_is_asked_for() {
        for elevated in [false, true] {
            let mut known = Known { elevated, ..well() };
            let with_log = page(&english(), &known).report;
            assert!(with_log.ends_with("Send only the file log.txt, not the folder."));
            known.has_log = false;
            let page = page(&english(), &known);
            assert!(page.log.is_none() && !page.report.contains("log"));
        }
    }

    #[test]
    fn the_copied_facts_name_what_the_screen_does_and_nothing_private() {
        let secret = r"C:\Users\mira\hunter2";
        let lines = ["10:02 update: up to date".to_string()];
        let kinds = |known: &Known, name: &str| -> Vec<String> {
            let text = copied(known, &lines);
            assert!(text.ends_with("\n\n10:02 update: up to date\n"), "{text}");
            for private in ["hunter2", "mira", "Mira", "laptop", "Ctrl", "denied"] {
                assert!(!text.contains(private), "{private} in {text}");
            }
            let mut lines = text.lines();
            let kinds = lines.find_map(|line| line.strip_prefix(name)).unwrap();
            kinds.split(", ").map(Into::into).collect()
        };

        let mut known = everything();
        known.data = secret.into();
        known.old_history = Some(Path::new(secret).join("hoardling.db.kept-17"));
        known.sync_faults[0].sentence = secret.into();
        known.folder = Some(OpenFolder::NotClosed(Unlogged(secret.into())));
        let typed = Recording::Without(vec!["skip_hunter2".into()]);
        known.health.recording = with(Event::Recording(typed)).health.recording;
        let shown = points(&english(), &known);
        let faults = kinds(&known, "Faults: ");
        assert_eq!(faults.len(), shown.iter().filter(|p| p.fault).count());
        for (kind, point) in faults.iter().zip(&shown) {
            assert!(point.id == *kind || point.id.starts_with(&format!("{kind} ")));
        }
        assert_eq!(
            kinds(&known, "States: "),
            ["ended-early", "login-rights", "removable", "sync"]
        );

        assert_eq!(kinds(&well(), "Faults: "), ["none"]);
        assert_eq!(kinds(&well(), "States: "), ["none"]);
        known = Known {
            health: health::Status::default(),
            history: None,
            ..well()
        };
        assert_eq!(kinds(&known, "States: "), ["starting"]);
        assert_eq!(kinds(&known, "History: "), ["not counted"]);
        known = Known {
            old_settings: None,
            ..well()
        };
        assert_eq!(kinds(&known, "States: "), ["starting"]);
    }

    /// Every state that `points` knows, a few at a time, because some rule others out.
    fn every_state() -> Vec<Known> {
        let mut all = vec![everything()];
        for blocked in [
            Blocked::ElevatedTarget,
            Blocked::NoTarget,
            Blocked::NotInFront,
        ] {
            all.push(with(Event::Pasted(Pasted::OnlyCopied(blocked))));
        }
        for why in [
            NotSaved::Damaged,
            NotSaved::Locked,
            NotSaved::NotWritable,
            NotSaved::Other,
        ] {
            all.push(with(Event::NotSaved(why)));
        }
        for state in [
            Recording::Paused,
            unread(),
            Recording::Unread(Vec::new()),
            Recording::PausedUnread(Vec::new()),
            Recording::BrokenRules(vec!["only-apps", "app-formats"]),
            Recording::NoHistory,
        ] {
            all.push(Known {
                start: [ProblemKind::DataFolder, ProblemKind::Settings]
                    .map(problem)
                    .into(),
                ..with(Event::Recording(state))
            });
        }
        for event in [
            Event::ListenerFailed(ListenerFault::ClipboardBusy),
            Event::ListenerFailed(ListenerFault::NotRead),
            Event::SettingsNotSaved(SettingsFault::Damaged),
        ] {
            all.push(with(event));
        }
        let mut missed = everything();
        missed.health.listener = Some(Problem::MissedCopy);
        all.push(missed);
        for folder in [
            OpenFolder::Drive,
            OpenFolder::Link,
            OpenFolder::NotClosed(Unlogged("Access is denied.".into())),
        ] {
            all.extend([false, true].map(|portable| Known {
                folder: Some(folder.clone()),
                portable,
                ..well()
            }));
        }
        for login in [Err(()), Ok(LoginEntry::Other), Ok(LoginEntry::SwitchedOff)] {
            all.push(Known {
                login: Some(login),
                ..well()
            });
        }
        all.push(Known {
            start: vec![problem(ProblemKind::LoginEntry)],
            wants_login: false,
            elevated: true,
            ..well()
        });
        for prompt in [Prompt::Declined, Prompt::Failed] {
            all.push(Known {
                prompt: Some(prompt),
                ..well()
            });
        }
        all
    }

    #[test]
    fn every_state_has_its_words_in_both_languages() {
        for code in ["en", "de"] {
            let lang = Lang::new(code, &[]);
            let mut ids = Vec::new();
            for known in every_state() {
                let points = points(&lang, &known);
                let mut here: Vec<_> = points.iter().map(|p| p.id.clone()).collect();
                here.sort();
                here.dedup();
                assert_eq!(here.len(), points.len(), "two with one id: {here:?}");
                ids.extend(here);
                let mut texts = vec![page(&lang, &known).headline];
                for point in &points {
                    // Those of `Trouble` and `Reach` say it themselves.
                    let whole = ["backup", "sync "].map(|own| point.id.starts_with(own));
                    assert_eq!(point.todo.is_empty(), whole.contains(&true), "{}", point.id);
                    let mut said = vec![&point.sentence, &point.todo];
                    said.retain(|text| !text.is_empty());
                    for text in &said {
                        assert!(text.ends_with('.'), "{}: {text}", point.id);
                    }
                    texts.extend(said.into_iter().cloned());
                    for act in [&point.act, &point.other].into_iter().flatten() {
                        let words = act.words(&lang);
                        assert!(words.text.ends_with('.'), "{}", words.text);
                        texts.extend([words.label, words.text]);
                    }
                }
                texts.extend(facts(&lang, &known).into_iter().map(|fact| fact.value));
                for text in texts {
                    let wrong = ["{", "}", "„“", "“”", "status."];
                    assert!(!wrong.iter().any(|wrong| text.contains(wrong)), "{text}");
                }
            }
            ids.sort();
            ids.dedup();
            assert_eq!(ids.len(), 51, "{ids:?}");
        }
    }

    #[test]
    fn settings_that_were_put_aside_are_found_until_they_are_deleted() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path();
        assert_eq!(old_settings(&data.join("gone")), None);
        for other in [settings::FILE, "settings.toml.badly", "hoardling.db.bad"] {
            fs::write(data.join(other), "").unwrap();
        }
        fs::create_dir(data.join("settings.toml.bad7")).unwrap();
        assert_eq!(old_settings(data), None);

        for (file, newest) in [
            ("settings.toml.bad", "settings.toml.bad"),
            ("settings.toml.bad10", "settings.toml.bad10"),
            ("settings.toml.bad2", "settings.toml.bad10"),
        ] {
            fs::write(data.join(file), "").unwrap();
            assert_eq!(old_settings(data).as_deref(), Some(newest));
        }
    }

    /// With the real file, from the start to the new one that has none of the rules in it.
    #[test]
    fn settings_that_are_damaged_are_said_as_long_as_that_matters() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path();
        let file = data.join(settings::FILE);
        fs::write(&file, "skip_apps = ['KeePass']\nbroken [").unwrap();
        let mut loaded = settings::Settings::load(data);
        let known = |loaded: &settings::Loaded, unread: bool, paused, anyway| {
            let rules = compile(loaded, &english());
            let unread = unread.then_some(&loaded.unread[..]);
            let state = Recording::now(paused, &rules, unread, anyway);
            let cause = loaded.cause.as_deref();
            Known {
                start: startup::start_problems(None, cause, loaded.pause_recording, None),
                old_settings: Some(old_settings(data)),
                ..with(Event::Recording(state))
            }
        };
        let is_said = |known: &Known, id: &str| {
            assert_eq!(ids(known)[0], id);
            let reason = points(&english(), known).remove(0).reason;
            let (_, cause) = reason.split_once("Found in settings.toml: ").unwrap();
            // What follows from it is not always so, and the point says it.
            assert!(!cause.is_empty() && !cause.contains("paused"), "{cause}");
        };
        is_said(&known(&loaded, true, false, false), "settings");
        is_said(&known(&loaded, true, true, false), "settings-unread");

        loaded.pause_recording = false;
        let anyway = known(&loaded, true, false, true);
        is_said(&anyway, "records-without");
        assert_eq!(ids(&anyway).len(), 1);
        // Nothing was changed, so nothing was written, and the file is as it was.
        assert!(!loaded.save(data).unwrap());
        is_said(&known(&loaded, true, false, true), "records-without");

        loaded.settings.ocr = true;
        assert!(loaded.save(data).unwrap());
        let next = settings::Settings::load(data);
        assert!(next.settings.skip_apps.is_empty() && next.problem.is_none());
        for loaded in [loaded, next] {
            let known = known(&loaded, false, false, true);
            assert_eq!(ids(&known), ["old-settings"]);
            let todo = points(&english(), &known).remove(0).todo;
            assert!(todo.contains("settings.toml.bad in the data folder"));
        }
    }

    #[test]
    fn the_steps_lead_to_the_wanted_rows_and_keep_those_that_stay() {
        for (shown, wanted) in [
            ("", "abc"),
            ("abc", ""),
            ("abc", "abc"),
            ("abc", "bc"),
            ("bc", "abc"),
            ("abcd", "dxab"),
            ("aab", "ab"),
        ] {
            let ids = |text: &'static str| -> Vec<&str> {
                text.split("").filter(|id| !id.is_empty()).collect()
            };
            let (mut rows, wanted) = (ids(shown), ids(wanted));
            let steps = steps(&rows, &wanted);
            for step in &steps {
                match *step {
                    Step::Remove(at) => {
                        rows.remove(at);
                    }
                    Step::Insert(at) => rows.insert(at, wanted[at]),
                    Step::Replace(at) => rows[at] = wanted[at],
                }
            }
            assert_eq!(rows, wanted, "{shown}: {steps:?}");
        }
        use Step::{Remove, Replace};
        assert_eq!(
            steps(&["a", "b", "c"], &["b", "c"]),
            [Remove(0), Replace(0), Replace(1)]
        );
    }
}
