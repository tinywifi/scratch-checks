//! What works and what does not: recording, saving, the clipboard listener, the hotkeys, pasting and
//! sync, with one sentence and one thing to do for each problem.

use std::{fmt, io};

use crate::help;
use crate::lang::Lang;
use crate::rules_view::Compiled;
use crate::sync_net::PORT;
use hoardling_sys::{Blocked, HotkeyProblem, Pasted};
use rusqlite::ErrorCode;

/// For the screen and for no log: it can hold typed keys and folders.
#[derive(Clone, PartialEq, Eq)]
pub struct Unlogged(pub String);

impl fmt::Debug for Unlogged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Unlogged")
    }
}

/// Holds kinds and not their words, so that these follow a change of the language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// Recording is paused, because these settings could not be read. They are ids of `help`, and
    /// there are none when the whole file could not be read. `None` stands for a key we do not know,
    /// which is something a person typed.
    Unread(Vec<Option<&'static str>>),
    /// The same while the person has paused the recording anyway.
    NotRead(Vec<Option<&'static str>>),
    /// The person has chosen to record without them.
    RecordsWithout(Vec<Option<&'static str>>),
    /// Recording is paused, because these lists have rules that cannot be used.
    BrokenRules(Vec<&'static str>),
    /// The rules in these lists do nothing until macOS lets Hoardling look at other apps.
    RulesNotAllowed(Vec<&'static str>),
    /// The history is locked, so nothing is recorded.
    NoHistory,
    NotSaved(NotSaved),
    Listener(ListenerFault),
    /// A copy was missed, and the listener was started again.
    MissedCopy,
    SettingsNotSaved(SettingsFault),
    Hotkey(HotkeyFault),
    Pasting(Blocked),
    /// Nobody can send clips here.
    SyncPort,
}

impl Problem {
    /// What does not work.
    pub fn sentence(&self, lang: &Lang) -> String {
        let say =
            |values: &[(&str, &str)]| lang.say(&format!("status.what.{}", self.key()), values);
        match self {
            Problem::Unread(ids) | Problem::NotRead(ids) | Problem::RecordsWithout(ids) => {
                say(&[("what", &names(lang, ids))])
            }
            Problem::BrokenRules(ids) | Problem::RulesNotAllowed(ids) => {
                let ids: Vec<_> = ids.iter().copied().map(Some).collect();
                say(&[("what", &names(lang, &ids))])
            }
            Problem::Hotkey(fault) => {
                let hotkey = match (fault.command.as_str(), help::entry(&fault.command)) {
                    ("hotkey", _) => lang.say("status.hotkey-window", &[]),
                    ("win-v", _) => "Win+V".into(),
                    (_, Some(entry)) => {
                        lang.say("status.hotkey-for", &[("name", lang.label(entry))])
                    }
                    (_, None) => lang.say("status.hotkey-keys", &[("keys", &fault.keys.0)]),
                };
                say(&[("hotkey", &hotkey)])
            }
            Problem::SyncPort => say(&[("port", &PORT.to_string())]),
            _ => say(&[]),
        }
    }

    /// What to do about it.
    pub fn todo(&self, lang: &Lang) -> String {
        let key = match self {
            // Its keys cannot be chosen.
            Problem::Hotkey(fault) if fault.command == "win-v" => "win-v",
            Problem::Hotkey(_) => "hotkey",
            other => other.key(),
        };
        let setting = help::entry(if key == "win-v" { "win-v" } else { "sync" });
        let setting = setting.map_or("", |entry| lang.label(entry));
        lang.say(&format!("status.todo.{key}"), &[("setting", setting)])
    }

    /// What the system said about it.
    pub fn reason(&self) -> &str {
        match self {
            Problem::SettingsNotSaved(SettingsFault::Other(why))
            | Problem::Hotkey(HotkeyFault {
                why: WhyNoHotkey::Other(why),
                ..
            }) => &why.0,
            _ => "",
        }
    }

    /// The name of the kind, under which the language files have its sentences.
    pub fn key(&self) -> &'static str {
        match self {
            Problem::Unread(_) => "settings",
            Problem::NotRead(_) => "settings-unread",
            Problem::RecordsWithout(_) => "records-without",
            Problem::BrokenRules(_) => "rules",
            Problem::RulesNotAllowed(_) => "rules-not-allowed",
            Problem::NoHistory => "no-history",
            Problem::NotSaved(NotSaved::Full) => "not-saved-full",
            Problem::NotSaved(NotSaved::Damaged) => "not-saved-damaged",
            Problem::NotSaved(NotSaved::Locked) => "not-saved-locked",
            Problem::NotSaved(NotSaved::NotWritable) => "not-saved-not-writable",
            Problem::NotSaved(NotSaved::Other) => "not-saved",
            Problem::Listener(ListenerFault::NotStarted) => "not-started",
            Problem::Listener(ListenerFault::ClipboardBusy) => "clipboard-busy",
            Problem::Listener(ListenerFault::NotRead) => "copy-not-read",
            Problem::MissedCopy => "missed-copy",
            Problem::SettingsNotSaved(SettingsFault::Damaged) => "settings-not-saved-damaged",
            Problem::SettingsNotSaved(SettingsFault::Other(_)) => "settings-not-saved",
            Problem::Hotkey(fault) => match fault.why {
                WhyNoHotkey::Taken => "hotkey-taken",
                WhyNoHotkey::Reserved => "hotkey-reserved",
                WhyNoHotkey::NotAKey => "hotkey-not-a-key",
                WhyNoHotkey::Other(_) => "hotkey-refused",
            },
            Problem::Pasting(Blocked::NeedsPermission) => "needs-permission",
            Problem::Pasting(Blocked::ElevatedTarget) => "elevated-target",
            Problem::Pasting(Blocked::NoTarget) => "no-target",
            Problem::Pasting(Blocked::NotInFront) => "not-in-front",
            Problem::SyncPort => "sync-port",
        }
    }
}

/// Some settings by their labels, such as “Apps to leave out” and a privacy rule.
pub fn names(lang: &Lang, ids: &[Option<&'static str>]) -> String {
    let names = ids.iter().map(|id| match id.and_then(help::entry) {
        Some(entry) => lang.say("status.quoted", &[("name", lang.label(entry))]),
        None => lang.say("status.privacy-rule", &[]),
    });
    names
        .reduce(|first, last| lang.say("status.and", &[("first", &first), ("last", &last)]))
        .unwrap_or_else(|| lang.say("status.settings-file", &[]))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// The recording, the listener and the hotkeys have all been heard of. Before that nobody
    /// knows if everything works.
    pub ready: bool,
    /// Paused because the person asked for it, which is not a problem.
    pub paused: bool,
    pub saving: Option<Problem>,
    pub recording: Option<Problem>,
    /// Rules that do nothing, while recording goes on.
    pub rules: Option<Problem>,
    pub listener: Option<Problem>,
    pub settings: Option<Problem>,
    pub hotkeys: Vec<Problem>,
    /// Win+V was taken from Windows, and is ours after the next sign-in.
    pub win_v_waits: bool,
    pub pasting: Option<Problem>,
    pub sync: Option<Problem>,
}

impl Status {
    /// Nothing is recorded now, whoever wanted that, and nobody listens. Until this is over, the
    /// listener must not be started for itself.
    pub fn waits(&self) -> bool {
        self.paused
            || matches!(
                self.recording,
                Some(Problem::Unread(_) | Problem::BrokenRules(_) | Problem::NoHistory)
            )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recording {
    On,
    Paused,
    /// Paused by the settings that could not be read. Empty when the whole file could not.
    Unread(Vec<String>),
    /// The same, and the person has paused it as well.
    PausedUnread(Vec<String>),
    /// On without them, because the person chose that.
    Without(Vec<String>),
    /// Paused by the lists that have rules that cannot be used.
    BrokenRules(Vec<&'static str>),
    /// Not begun, because the history is still locked. `now` does not know that, so the app says it.
    NoHistory,
}

impl Recording {
    /// What is true now. To be asked at the start, after every change of the settings and after
    /// every try to go on.
    ///
    /// `paused` is the wish of the person, and also true if the try itself failed. `unread` is
    /// `Loaded::unread`, if `pause_recording` was set when the file was read and `Loaded::save` has
    /// not put that file aside since. `anyway` is that the person has chosen to go on without them.
    pub fn now(paused: bool, rules: &Compiled, unread: Option<&[String]>, anyway: bool) -> Self {
        let mut broken = Vec::new();
        for problem in rules.problems.iter().filter(|problem| problem.pauses) {
            if !broken.contains(&problem.list) {
                broken.push(problem.list);
            }
        }
        match unread {
            Some(unread) if paused => Recording::PausedUnread(unread.to_vec()),
            None if paused => Recording::Paused,
            // It keeps the pause also after "Record anyway".
            _ if !broken.is_empty() => Recording::BrokenRules(broken),
            Some(unread) if anyway => Recording::Without(unread.to_vec()),
            Some(unread) => Recording::Unread(unread.to_vec()),
            None => Recording::On,
        }
    }
}

/// Why a copy did not get into the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSaved {
    Full,
    Damaged,
    /// Another program holds the history.
    Locked,
    /// Its folder or its drive takes nothing.
    NotWritable,
    Other,
}

impl From<&hoardling_core::Error> for NotSaved {
    fn from(error: &hoardling_core::Error) -> Self {
        use ErrorCode::{
            CannotOpen, DatabaseBusy, DatabaseCorrupt, DatabaseLocked, DiskFull, NotADatabase,
            PermissionDenied, ReadOnly,
        };
        let hoardling_core::Error::Db(error) = error else {
            return NotSaved::Other;
        };
        match error.sqlite_error_code() {
            Some(DiskFull) => NotSaved::Full,
            Some(DatabaseCorrupt | NotADatabase) => NotSaved::Damaged,
            Some(DatabaseBusy | DatabaseLocked) => NotSaved::Locked,
            Some(ReadOnly | CannotOpen | PermissionDenied) => NotSaved::NotWritable,
            _ => NotSaved::Other,
        }
    }
}

/// Why a change of the settings was not saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsFault {
    /// Their file is damaged, and is not replaced while that pauses the recording.
    Damaged,
    /// With what the system said.
    Other(Unlogged),
}

impl From<&io::Error> for SettingsFault {
    /// From the error of `Loaded::save`.
    fn from(error: &io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::InvalidData => SettingsFault::Damaged,
            _ => SettingsFault::Other(Unlogged(error.to_string())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenerFault {
    NotStarted,
    /// A clipboard change arrived and another program kept the clipboard shut.
    ClipboardBusy,
    /// A clipboard change arrived and could not be read for another reason.
    NotRead,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyFault {
    /// Its id in `help`, or any name that no other hotkey has.
    pub command: String,
    pub keys: Unlogged,
    pub why: WhyNoHotkey,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhyNoHotkey {
    Taken,
    Reserved,
    NotAKey,
    /// Any other answer of the system.
    Other(Unlogged),
}

impl From<hoardling_sys::Error> for WhyNoHotkey {
    fn from(error: hoardling_sys::Error) -> Self {
        match error {
            hoardling_sys::Error::Hotkey(_, HotkeyProblem::Taken) => WhyNoHotkey::Taken,
            hoardling_sys::Error::Hotkey(_, HotkeyProblem::Reserved) => WhyNoHotkey::Reserved,
            hoardling_sys::Error::Hotkey(_, HotkeyProblem::NotAKey) => WhyNoHotkey::NotAKey,
            other => WhyNoHotkey::Other(Unlogged(other.to_string())),
        }
    }
}

/// What other accounts of this computer can do with the data folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenFolder {
    /// They could until now, and Hoardling has closed it.
    WasOpen,
    /// Its drive cannot keep anybody out.
    Drive,
    /// It is a link, and Hoardling does not change where that leads.
    Link,
    /// The system refused, with its answer.
    NotClosed(Unlogged),
}

impl OpenFolder {
    pub fn sentence(&self, lang: &Lang) -> String {
        lang.say(&format!("status.what.{}", self.key()), &[])
    }

    /// In a `portable` copy the data folder has its place beside the program.
    pub fn todo(&self, lang: &Lang, portable: bool) -> String {
        let here = match (self, portable, cfg!(target_os = "macos")) {
            (OpenFolder::Drive, true, true) => "-portable-mac",
            (OpenFolder::Drive, true, false) => "-portable",
            (OpenFolder::Drive, false, true) => "-mac",
            _ => "",
        };
        lang.say(&format!("status.todo.{}{here}", self.key()), &[])
    }

    pub fn reason(&self) -> &str {
        match self {
            OpenFolder::NotClosed(why) => &why.0,
            _ => "",
        }
    }

    pub fn key(&self) -> &'static str {
        match self {
            OpenFolder::WasOpen => "folder-was-open",
            OpenFolder::Drive => "folder-open-drive",
            OpenFolder::Link => "folder-open-link",
            OpenFolder::NotClosed(_) => "folder-open",
        }
    }
}

/// The `change` fields hold the system's clipboard change number, 0 when it
/// could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// `On` only after recording has really begun.
    Recording(Recording),
    /// A copy could not be written into the history, and is not tried again.
    NotSaved(NotSaved),
    /// One was written.
    Saved,
    /// The lists whose rules did nothing for the last copy, as `Rules::not_working` gives them.
    RulesNotAllowed(Vec<&'static str>),
    /// macOS lets Hoardling use other apps, or does not. Ask without a question to the person.
    MayUseApps(bool),
    ListenerFailed(ListenerFault),
    /// The listener was started, at first or again.
    ListenerStarted,
    /// The listener reported a change and it has been dealt with, recorded or
    /// not.
    Copied {
        change: i64,
    },
    /// A number that is no news: the one at startup, or right after Hoardling
    /// wrote the clipboard itself.
    Seen {
        change: i64,
    },
    SettingsNotSaved(SettingsFault),
    SettingsSaved,
    /// Every hotkey that could not be set in one round, Win+V among them. Empty when all of them
    /// work.
    Hotkeys(Vec<HotkeyFault>),
    /// Whether Win+V works only after the next sign-in, as `take_win_v` says it.
    WinVWaits(bool),
    Pasted(Pasted),
    /// The port for clips from other computers was opened, or could not be.
    SyncListens(bool),
    SyncOff,
    Woke {
        change: i64,
    },
    Shown {
        change: i64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Nothing,
    /// Start the listener again and read the clipboard once.
    RestartListener,
}

#[derive(Debug, Default)]
pub struct Health {
    status: Status,
    seen: Option<i64>,
    /// The listener could not be started, so each look tries again.
    stopped: bool,
    /// The recording, the listener and the hotkeys.
    heard: [bool; 3],
}

impl Health {
    pub fn status(&self) -> &Status {
        &self.status
    }

    pub fn handle(&mut self, event: Event) -> Action {
        self.hear_of(&event);
        let status = &mut self.status;
        match event {
            Event::Recording(state) => {
                // What was copied meanwhile was left out on purpose, and was not missed.
                if status.waits() {
                    self.seen = None;
                }
                status.paused = matches!(state, Recording::Paused | Recording::PausedUnread(_));
                status.recording = match state {
                    Recording::On | Recording::Paused => None,
                    Recording::NoHistory => Some(Problem::NoHistory),
                    Recording::Unread(keys) => Some(Problem::Unread(known_settings(&keys))),
                    Recording::PausedUnread(keys) => Some(Problem::NotRead(known_settings(&keys))),
                    Recording::Without(keys) => {
                        Some(Problem::RecordsWithout(known_settings(&keys)))
                    }
                    Recording::BrokenRules(lists) => Some(Problem::BrokenRules(lists)),
                };
            }
            Event::NotSaved(why) => status.saving = Some(Problem::NotSaved(why)),
            Event::Saved => status.saving = None,
            Event::RulesNotAllowed(lists) => {
                status.rules = (!lists.is_empty()).then_some(Problem::RulesNotAllowed(lists));
            }
            Event::MayUseApps(may) => {
                let missing = Problem::Pasting(Blocked::NeedsPermission);
                if !may {
                    status.pasting = Some(missing);
                } else {
                    status.rules = None;
                    status.pasting.take_if(|problem| *problem == missing);
                }
            }
            // Only a start ends `stopped`: a late read says nothing about the listener.
            Event::ListenerFailed(fault) => {
                if fault == ListenerFault::NotStarted {
                    self.stopped = true;
                    status.listener = Some(Problem::Listener(fault));
                } else if !self.stopped {
                    status.listener = Some(Problem::Listener(fault));
                }
            }
            Event::ListenerStarted => {
                // Only the failure to start is over: a missed copy stays said.
                if std::mem::take(&mut self.stopped) {
                    status.listener = None;
                }
            }
            Event::Copied { change } => {
                self.seen = known(change);
                if !self.stopped {
                    status.listener = None;
                }
                // The clipboard holds something else now, so the clip cannot be pasted by hand.
                let lasts = Problem::Pasting(Blocked::NeedsPermission);
                status.pasting.take_if(|problem| *problem != lasts);
            }
            Event::Seen { change } => self.seen = known(change),
            Event::SettingsNotSaved(why) => {
                status.settings = Some(Problem::SettingsNotSaved(why));
            }
            Event::SettingsSaved => status.settings = None,
            Event::Hotkeys(failed) => {
                status.hotkeys.clear();
                for problem in failed.into_iter().map(Problem::Hotkey) {
                    if !status.hotkeys.contains(&problem) {
                        status.hotkeys.push(problem);
                    }
                }
            }
            Event::WinVWaits(waits) => status.win_v_waits = waits,
            Event::Pasted(Pasted::Sent) => status.pasting = None,
            Event::Pasted(Pasted::OnlyCopied(why)) => {
                status.pasting = Some(Problem::Pasting(why));
            }
            Event::SyncListens(listens) => {
                status.sync = (!listens).then_some(Problem::SyncPort);
            }
            Event::SyncOff => status.sync = None,
            Event::Woke { change } | Event::Shown { change } => return self.look(change),
        }
        Action::Nothing
    }

    fn hear_of(&mut self, event: &Event) {
        match event {
            Event::Recording(_) => self.heard[0] = true,
            Event::ListenerFailed(_) | Event::ListenerStarted => self.heard[1] = true,
            Event::Hotkeys(_) => self.heard[2] = true,
            _ => {}
        }
        self.status.ready = self.heard == [true; 3];
    }

    fn look(&mut self, change: i64) -> Action {
        // Nothing may be read now, least of all a copy that the person wants to leave out.
        if self.status.waits() {
            self.seen = known(change);
            return Action::Nothing;
        }
        let missed =
            known(change).is_some_and(|now| self.seen.replace(now).is_some_and(|seen| seen != now));
        if missed && !self.stopped {
            self.status.listener = Some(Problem::MissedCopy);
        }
        if missed || self.stopped {
            Action::RestartListener
        } else {
            Action::Nothing
        }
    }
}

fn known(change: i64) -> Option<i64> {
    (change != 0).then_some(change)
}

fn known_settings(rules: &[String]) -> Vec<Option<&'static str>> {
    let id = |rule: &String| {
        let key = rule.rsplit('.').next().unwrap_or(rule);
        help::entry(&key.replace('_', "-")).map(|entry| entry.id)
    };
    rules.iter().map(id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules_view::compile;
    use crate::settings::Settings;

    fn english(problem: &Problem) -> (String, String) {
        let lang = Lang::new("en", &[]);
        (problem.sentence(&lang), problem.todo(&lang))
    }

    fn hotkey(command: &str, keys: &str, why: WhyNoHotkey) -> HotkeyFault {
        HotkeyFault {
            command: command.into(),
            keys: Unlogged(keys.into()),
            why,
        }
    }

    fn seen(change: i64) -> Health {
        let mut health = Health::default();
        health.handle(Event::Seen { change });
        health
    }

    #[test]
    fn an_error_of_the_history_says_what_to_do_about_it() {
        for (code, kind) in [
            (rusqlite::ffi::SQLITE_FULL, NotSaved::Full),
            (rusqlite::ffi::SQLITE_CORRUPT, NotSaved::Damaged),
            (rusqlite::ffi::SQLITE_NOTADB, NotSaved::Damaged),
            (rusqlite::ffi::SQLITE_BUSY, NotSaved::Locked),
            (rusqlite::ffi::SQLITE_LOCKED, NotSaved::Locked),
            (rusqlite::ffi::SQLITE_READONLY, NotSaved::NotWritable),
            (rusqlite::ffi::SQLITE_CANTOPEN, NotSaved::NotWritable),
            (rusqlite::ffi::SQLITE_PERM, NotSaved::NotWritable),
            (rusqlite::ffi::SQLITE_IOERR, NotSaved::Other),
        ] {
            let error = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
            let error = hoardling_core::Error::Db(error);
            assert_eq!(NotSaved::from(&error), kind, "{code}");
        }
        assert_eq!(
            NotSaved::from(&hoardling_core::Error::Missing),
            NotSaved::Other
        );
    }

    #[test]
    fn missed_change_restarts_the_listener() {
        for look in [Event::Woke { change: 8 }, Event::Shown { change: 8 }] {
            let mut health = seen(7);
            assert_eq!(health.handle(look.clone()), Action::RestartListener);
            assert!(health.status().listener.is_some());
            // The same number is not news twice.
            assert_eq!(health.handle(look), Action::Nothing);
            health.handle(Event::Copied { change: 9 });
            assert_eq!(health.status().listener, None);
        }
    }

    #[test]
    fn an_unchanged_or_own_or_first_number_is_not_missed() {
        let mut health = Health::default();
        assert_eq!(health.handle(Event::Shown { change: 3 }), Action::Nothing);
        health.handle(Event::Seen { change: 4 });
        assert_eq!(health.handle(Event::Shown { change: 4 }), Action::Nothing);
        health.handle(Event::Copied { change: 5 });
        assert_eq!(health.handle(Event::Woke { change: 5 }), Action::Nothing);
        assert_eq!(*health.status(), Status::default());
    }

    #[test]
    fn an_unknown_number_is_never_a_missed_copy() {
        let mut health = seen(7);
        assert_eq!(health.handle(Event::Shown { change: 0 }), Action::Nothing);
        assert_eq!(health.handle(Event::Shown { change: 7 }), Action::Nothing);
        for unknown in [Event::Seen { change: 0 }, Event::Copied { change: 0 }] {
            health.handle(unknown);
            assert_eq!(health.handle(Event::Woke { change: 9 }), Action::Nothing);
        }
    }

    #[test]
    fn a_listener_that_did_not_start_is_tried_again() {
        let mut health = seen(1);
        health.handle(Event::ListenerFailed(ListenerFault::NotStarted));
        let problem = health.status().listener.clone();
        assert_eq!(
            health.handle(Event::Shown { change: 1 }),
            Action::RestartListener
        );
        // It keeps the sentence that says what is wrong.
        assert_eq!(health.status().listener, problem);
        health.handle(Event::ListenerStarted);
        assert_eq!(health.status().listener, None);
        assert_eq!(health.handle(Event::Shown { change: 1 }), Action::Nothing);

        // Starting again does not unsay that a copy was missed.
        health.handle(Event::Shown { change: 3 });
        health.handle(Event::ListenerStarted);
        assert!(health.status().listener.is_some());
    }

    /// The number goes on while nobody listens, and what the person copies then stays unread.
    #[test]
    fn nothing_is_missed_or_read_during_a_pause() {
        let unread = || vec!["skip_apps".into()];
        for pause in [
            Recording::Paused,
            Recording::PausedUnread(unread()),
            Recording::Unread(unread()),
            Recording::BrokenRules(vec!["skip-patterns"]),
            Recording::NoHistory,
        ] {
            for (first, second) in [(None, None), (Some(8), None), (Some(8), Some(9))] {
                let mut health = seen(7);
                health.handle(Event::Recording(pause.clone()));
                for change in first.into_iter().chain(second) {
                    for look in [Event::Woke { change }, Event::Shown { change }] {
                        assert_eq!(health.handle(look), Action::Nothing, "{pause:?}");
                    }
                }
                health.handle(Event::Recording(Recording::On));
                // The last copy of the pause, which may have been seen by nobody.
                assert_eq!(health.handle(Event::Shown { change: 9 }), Action::Nothing);
                assert_eq!(*health.status(), Status::default(), "{pause:?}");
                let missed = health.handle(Event::Shown { change: 10 });
                assert_eq!(missed, Action::RestartListener);
            }
        }

        // A listener that did not start is not tried either.
        let mut health = seen(7);
        health.handle(Event::ListenerFailed(ListenerFault::NotStarted));
        health.handle(Event::Recording(Recording::Paused));
        assert_eq!(health.handle(Event::Shown { change: 8 }), Action::Nothing);
        // What goes on without some settings is no pause.
        health = seen(7);
        for _ in 0..2 {
            health.handle(Event::Recording(Recording::Without(unread())));
        }
        let missed = health.handle(Event::Woke { change: 8 });
        assert_eq!(missed, Action::RestartListener);
    }

    #[test]
    fn a_copy_that_was_not_read_is_said_until_one_gets_through() {
        for (fault, words) in [
            (ListenerFault::ClipboardBusy, "kept the clipboard open"),
            (ListenerFault::NotRead, "could not be read"),
        ] {
            let mut health = seen(1);
            health.handle(Event::ListenerFailed(fault));
            let (sentence, _) = english(health.status().listener.as_ref().unwrap());
            assert!(sentence.contains(words), "{sentence}");
            assert_eq!(health.handle(Event::Shown { change: 1 }), Action::Nothing);
            health.handle(Event::Copied { change: 2 });
            assert_eq!(health.status().listener, None);
        }
    }

    #[test]
    fn a_late_read_does_not_end_the_retries() {
        for late in [
            Event::ListenerFailed(ListenerFault::ClipboardBusy),
            Event::Copied { change: 1 },
        ] {
            let mut health = seen(1);
            health.handle(Event::ListenerFailed(ListenerFault::NotStarted));
            let problem = health.status().listener.clone();
            health.handle(late);
            assert_eq!(health.status().listener, problem);
            assert_eq!(
                health.handle(Event::Shown { change: 1 }),
                Action::RestartListener
            );
        }
    }

    #[test]
    fn a_new_round_replaces_the_hotkey_problems() {
        let mut health = seen(1);
        let taken = hotkey("status", "Ctrl+1", WhyNoHotkey::Taken);
        health.handle(Event::Hotkeys(vec![taken]));
        assert_eq!(health.handle(Event::Woke { change: 1 }), Action::Nothing);
        assert_eq!(health.status().hotkeys.len(), 1);
        health.handle(Event::Hotkeys(Vec::new()));
        assert!(health.status().hotkeys.is_empty());
    }

    #[test]
    fn a_hotkey_is_named_by_what_it_is_for() {
        let sentence = |command, code| {
            let fault = hotkey(command, "Ctrl+1", WhyNoHotkey::Reserved);
            Problem::Hotkey(fault).sentence(&Lang::new(code, &[]))
        };
        for (command, name) in [
            ("hotkey", "The hotkey for the window"),
            ("win-v", "Win+V"),
            ("scripts", "The hotkey for “Scripts”"),
            ("of a script", "The hotkey Ctrl+1"),
        ] {
            assert_eq!(
                sentence(command, "en"),
                format!("{name} does not work: the system keeps it for itself.")
            );
        }
        let german = sentence("hotkey", "de");
        assert!(
            german.starts_with("Das Tastenkürzel für das Fenster funktioniert nicht,"),
            "{german}"
        );
    }

    #[test]
    fn one_problem_is_shown_once() {
        let mut health = Health::default();
        let taken = hotkey("status", "Ctrl+1", WhyNoHotkey::Taken);
        for _ in 0..2 {
            health.handle(Event::Hotkeys(vec![taken.clone(), taken.clone()]));
            health.handle(Event::Pasted(Pasted::OnlyCopied(Blocked::NoTarget)));
        }
        assert_eq!(health.status().hotkeys.len(), 1);
        assert!(health.status().pasting.is_some());
        health.handle(Event::Pasted(Pasted::Sent));
        assert_eq!(health.status().pasting, None);
    }

    #[test]
    fn a_pause_is_no_problem_and_a_broken_rule_is() {
        let mut health = Health::default();
        health.handle(Event::Recording(Recording::Paused));
        assert!(health.status().paused && health.status().recording.is_none());

        let unread = vec!["skip_apps".into(), "skip_hunter2".into()];
        health.handle(Event::Recording(Recording::Unread(unread.clone())));
        let problem = health.status().recording.clone().unwrap();
        assert!(!health.status().paused);
        assert_eq!(
            english(&problem).0,
            "Recording is paused, because “Apps to leave out” and a privacy rule could not be read."
        );
        assert!(!format!("{problem:?}").contains("hunter2"));
        let german = problem.sentence(&Lang::new("de", &[]));
        assert!(
            german.contains("„Ausgeschlossene Apps“ und eine"),
            "{german}"
        );
        assert_eq!(
            english(&Problem::Unread(Vec::new())).0,
            "Recording is paused, because the settings file could not be read."
        );

        // The person has paused it as well. The file is not read by that.
        health.handle(Event::Recording(Recording::PausedUnread(unread.clone())));
        assert!(health.status().paused);
        assert_eq!(
            english(health.status().recording.as_ref().unwrap()).0,
            "Hoardling could not read “Apps to leave out” and a privacy rule."
        );

        // The person goes on without them, and that stays said.
        health.handle(Event::Recording(Recording::Without(unread)));
        assert!(!health.status().paused);
        assert_eq!(
            english(health.status().recording.as_ref().unwrap()).0,
            "Hoardling records without “Apps to leave out” and a privacy rule, so things you meant to leave out are saved."
        );

        for broken in [
            Recording::BrokenRules(vec!["skip-patterns"]),
            Recording::Unread(Vec::new()),
            Recording::NoHistory,
        ] {
            for over in [Recording::Paused, Recording::On] {
                health.handle(Event::Recording(broken.clone()));
                assert!(health.status().recording.is_some());
                health.handle(Event::Recording(over));
                assert_eq!(health.status().recording, None);
            }
        }
        assert!(!health.status().paused);
    }

    #[test]
    fn it_says_that_it_records_only_when_it_does() {
        let dir = tempfile::tempdir().unwrap();
        let state = |text: &str, paused, anyway: bool| {
            std::fs::write(dir.path().join("settings.toml"), text).unwrap();
            let mut loaded = Settings::load(dir.path());
            let unread = loaded.pause_recording.then(|| loaded.unread.clone());
            loaded.pause_recording &= !anyway;
            let rules = compile(&loaded, &Lang::new("en", &[]));
            let now = Recording::now(paused, &rules, unread.as_deref(), anyway);
            // The one that decides if a copy is read.
            assert_eq!(
                rules.paused(),
                matches!(now, Recording::Unread(_) | Recording::BrokenRules(_)),
                "{now:?}"
            );
            now
        };
        assert_eq!(state("skip_apps = ['a']", false, false), Recording::On);
        assert_eq!(
            state("skip_apps = [5]", false, false),
            Recording::Unread(vec!["skip_apps".into()])
        );
        assert_eq!(
            state("skip_apps = [5]", false, true),
            Recording::Without(vec!["skip_apps".into()])
        );
        assert_eq!(
            state("broken [", false, true),
            Recording::Without(Vec::new())
        );
        // Nobody can go on in spite of a rule that cannot be used.
        let bad =
            "skip_apps = [5]\n[[skip_patterns]]\npattern = '('\n[[skip_patterns]]\npattern = '['";
        for anyway in [false, true] {
            assert_eq!(
                state(bad, false, anyway),
                Recording::BrokenRules(vec!["skip-patterns"])
            );
        }
        std::fs::write(dir.path().join("settings.toml"), bad).unwrap();
        let rules = compile(&Settings::load(dir.path()), &Lang::new("en", &[]));
        assert_eq!(Recording::now(true, &rules, None, false), Recording::Paused);
        let unread = ["skip_apps".to_string()];
        for anyway in [false, true] {
            assert_eq!(
                Recording::now(true, &rules, Some(&unread), anyway),
                Recording::PausedUnread(unread.to_vec())
            );
        }
    }

    #[test]
    fn nobody_says_that_all_is_well_before_it_is_known() {
        let first = [
            Event::Recording(Recording::On),
            Event::ListenerStarted,
            Event::Hotkeys(Vec::new()),
        ];
        for missing in 0..first.len() {
            let mut health = Health::default();
            for (at, event) in first.iter().enumerate() {
                assert!(!health.status().ready);
                if at != missing {
                    health.handle(event.clone());
                }
            }
            health.handle(Event::Saved);
            assert!(!health.status().ready);
            health.handle(first[missing].clone());
            assert!(health.status().ready);
        }
    }

    #[test]
    fn a_copy_that_is_not_saved_is_said_until_one_is() {
        let mut health = Health::default();
        for (why, word) in [
            (NotSaved::Full, "is full"),
            (NotSaved::Damaged, "is damaged"),
            (NotSaved::Locked, "another program"),
            (NotSaved::NotWritable, "may not write"),
            (NotSaved::Other, "failed"),
        ] {
            health.handle(Event::NotSaved(why));
            health.handle(Event::Copied { change: 2 });
            let (sentence, _) = english(health.status().saving.as_ref().unwrap());
            assert!(
                sentence.starts_with("New copies are not saved, because")
                    && sentence.contains(word),
                "{sentence}"
            );
        }
        health.handle(Event::Saved);
        assert_eq!(health.status().saving, None);
    }

    #[test]
    fn a_paste_by_hand_is_said_until_something_else_is_copied() {
        for (why, lasts) in [
            (Blocked::NeedsPermission, true),
            (Blocked::ElevatedTarget, false),
            (Blocked::NoTarget, false),
            (Blocked::NotInFront, false),
        ] {
            let mut health = Health::default();
            health.handle(Event::Pasted(Pasted::OnlyCopied(why)));
            health.handle(Event::Seen { change: 5 });
            assert!(health.status().pasting.is_some());
            health.handle(Event::Copied { change: 6 });
            assert_eq!(health.status().pasting.is_some(), lasts, "{why:?}");
        }
    }

    #[test]
    fn the_permission_of_macos_is_known_before_the_first_paste() {
        let mut health = Health::default();
        health.handle(Event::RulesNotAllowed(vec!["skip-windows", "skip-pages"]));
        health.handle(Event::MayUseApps(false));
        assert_eq!(
            health.status().pasting,
            Some(Problem::Pasting(Blocked::NeedsPermission))
        );
        assert_eq!(
            english(health.status().rules.as_ref().unwrap()).0,
            "The rules under “Windows to leave out” and “Web pages to leave out” do nothing, because Hoardling is not allowed to look at other apps."
        );
        health.handle(Event::MayUseApps(true));
        assert_eq!(*health.status(), Status::default());

        // It says nothing about a window that belongs to an administrator.
        health.handle(Event::Pasted(Pasted::OnlyCopied(Blocked::NoTarget)));
        health.handle(Event::MayUseApps(true));
        assert!(health.status().pasting.is_some());
        health.handle(Event::RulesNotAllowed(vec!["skip-pages"]));
        health.handle(Event::RulesNotAllowed(Vec::new()));
        assert_eq!(health.status().rules, None);
    }

    #[test]
    fn settings_that_were_not_saved_are_said_until_they_are() {
        let mut health = Health::default();
        let why = io::Error::other("Access is denied. (os error 5)");
        health.handle(Event::SettingsNotSaved((&why).into()));
        let problem = health.status().settings.clone().unwrap();
        assert_eq!(problem.reason(), "Access is denied. (os error 5)");
        assert!(!format!("{problem:?}").contains("denied"));
        assert!(english(&problem).1.contains("try again"));
        health.handle(Event::SettingsSaved);
        assert_eq!(health.status().settings, None);
    }

    /// The drive and the folder are fine, and trying again would fail each time.
    #[test]
    fn a_damaged_settings_file_is_not_taken_for_a_full_drive() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("settings.toml"), "broken [").unwrap();
        let mut loaded = Settings::load(dir.path());
        loaded.settings.ocr = true;
        let error = loaded.save(dir.path()).unwrap_err();
        let problem = Problem::SettingsNotSaved((&error).into());
        assert_eq!(problem, Problem::SettingsNotSaved(SettingsFault::Damaged));
        assert_eq!(
            english(&problem).1,
            "Correct the file settings.toml first and start Hoardling again. Then make the change once more."
        );

        std::fs::remove_file(dir.path().join("settings.toml")).unwrap();
        std::fs::create_dir(dir.path().join("settings.toml")).unwrap();
        let error = loaded.save(dir.path()).unwrap_err();
        assert!(matches!((&error).into(), SettingsFault::Other(_)));
    }

    #[test]
    fn a_port_that_is_shut_is_said_until_it_is_open_or_sync_is_off() {
        let mut health = Health::default();
        for over in [Event::SyncListens(true), Event::SyncOff] {
            health.handle(Event::SyncListens(false));
            let (sentence, _) = english(health.status().sync.as_ref().unwrap());
            assert!(sentence.starts_with("Other computers cannot send clips here"));
            health.handle(over);
            assert_eq!(health.status().sync, None);
        }
    }

    /// A key that the file does not have comes back as itself.
    #[test]
    fn every_problem_has_its_words() {
        let why = || Unlogged(String::new());
        for code in ["en", "de"] {
            let lang = Lang::new(code, &[]);
            let mut said = Vec::new();
            for problem in [
                Problem::Unread(Vec::new()),
                Problem::NotRead(Vec::new()),
                Problem::RecordsWithout(Vec::new()),
                Problem::BrokenRules(vec!["skip-patterns"]),
                Problem::RulesNotAllowed(vec!["skip-pages"]),
                Problem::NoHistory,
                Problem::NotSaved(NotSaved::Full),
                Problem::NotSaved(NotSaved::Damaged),
                Problem::NotSaved(NotSaved::Locked),
                Problem::NotSaved(NotSaved::NotWritable),
                Problem::NotSaved(NotSaved::Other),
                Problem::Listener(ListenerFault::NotStarted),
                Problem::Listener(ListenerFault::ClipboardBusy),
                Problem::Listener(ListenerFault::NotRead),
                Problem::MissedCopy,
                Problem::SettingsNotSaved(SettingsFault::Damaged),
                Problem::SettingsNotSaved(SettingsFault::Other(why())),
                Problem::Hotkey(hotkey("hotkey", "", WhyNoHotkey::Taken)),
                Problem::Hotkey(hotkey("hotkey", "", WhyNoHotkey::Reserved)),
                Problem::Hotkey(hotkey("hotkey", "", WhyNoHotkey::NotAKey)),
                Problem::Hotkey(hotkey("win-v", "", WhyNoHotkey::Other(why()))),
                Problem::Pasting(Blocked::NeedsPermission),
                Problem::Pasting(Blocked::ElevatedTarget),
                Problem::Pasting(Blocked::NoTarget),
                Problem::Pasting(Blocked::NotInFront),
                Problem::SyncPort,
            ] {
                said.extend([problem.sentence(&lang), problem.todo(&lang)]);
            }
            for open in [
                OpenFolder::WasOpen,
                OpenFolder::Drive,
                OpenFolder::Link,
                OpenFolder::NotClosed(why()),
            ] {
                let todo = [false, true].map(|portable| open.todo(&lang, portable));
                assert_eq!(todo[0] != todo[1], open == OpenFolder::Drive);
                said.push(open.sentence(&lang));
                said.extend(todo);
            }
            for here in ["", "-portable"] {
                said.push(lang.say(&format!("status.todo.folder-open-drive{here}-mac"), &[]));
            }
            for said in said {
                assert!(
                    said.ends_with('.')
                        && !said.starts_with("status.")
                        && !said.contains(['{', '}'])
                        && !said.contains("„“")
                        && !said.contains("“”"),
                    "{said}"
                );
            }
        }
    }

    #[test]
    fn status_says_what_to_do() {
        let mut health = Health::default();
        for (why, word) in [
            (Blocked::NeedsPermission, "not allowed"),
            (Blocked::ElevatedTarget, "administrator"),
            (Blocked::NoTarget, "no window"),
            (Blocked::NotInFront, "to the front"),
        ] {
            health.handle(Event::Pasted(Pasted::OnlyCopied(why)));
            let (sentence, _) = english(health.status().pasting.as_ref().unwrap());
            assert!(sentence.contains(word), "{why:?}");
        }
        let said = |fault| english(&Problem::Hotkey(fault));
        let (sentence, todo) = said(hotkey("clip 7", "Ctrl+9", WhyNoHotkey::Reserved));
        assert!(sentence.starts_with("The hotkey Ctrl+9 does not work"));
        assert!(todo.contains("other keys"));

        // What the system says can come in any words, and a log gets neither them nor the keys.
        let refused = hoardling_sys::Error::Os("Access is denied. (os error 5)".into());
        let problem = Problem::Hotkey(hotkey("win-v", "Win+V", refused.into()));
        assert_eq!(problem.reason(), "Access is denied. (os error 5)");
        assert!(!format!("{problem:?}").contains("Win+V"));
        let (sentence, todo) = english(&problem);
        assert!(sentence.starts_with("Win+V does not work"));
        assert!(!todo.contains("other keys"), "{todo}");
        let taken = hoardling_sys::Error::Hotkey("Ctrl+1".into(), HotkeyProblem::Taken);
        assert_eq!(WhyNoHotkey::from(taken), WhyNoHotkey::Taken);
    }
}
