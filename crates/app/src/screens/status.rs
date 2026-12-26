//! Fills the status screen from what the app knows, and does what its buttons say.

pub(crate) mod recovery;

use super::{Head, News, Page};
use crate::backup_plan;
use crate::data_folder::HISTORY;
use crate::health::OpenFolder;
use crate::instance::elevated;
use crate::keymap::readable;
use crate::lang::Lang;
use crate::log;
use crate::notice_queue::Cause;
use crate::notices::Notices;
use crate::startup::{LoginCheck, LoginEntry, check_writable, is_portable, start_problems};
use crate::status_view::{self, Act, Fact, Known, Point, Step, Words, copied, old_settings, steps};
use crate::view::View;
use crate::worker::ENDED_EARLY;
use crate::{Condition, Describe, Help, KeyHint, MainWindow, Screen, StatusFact, StatusPoint};
use hoardling_sys::{autostart, open, utc_offset_minutes, volume};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::SystemTime;
use std::{fs, io};

/// What this screen says and only the view hears, also while the screen is closed.
#[derive(Default)]
pub(crate) struct Held {
    /// The wish of the person, or a try to go on that failed. Settings that cannot be read do not count.
    pub paused: bool,
    /// When nothing was recorded any more, whoever wanted that.
    pub paused_since: Option<i64>,
    /// `Loaded::unread`, if the settings paused the recording when they were read, and until the file is
    /// put aside.
    pub unread: Option<Vec<String>>,
    pub login: Option<LoginCheck>,
    /// The data folder took no file.
    pub data: Option<io::Error>,
    pub folder: Option<OpenFolder>,
    pub readable_copy: Option<PathBuf>,
    pub old_history: Option<PathBuf>,
    pub damaged: bool,
    pub notices: Notices,
    /// The damage was found at this start, so an empty history is nobody's wish.
    pub damaged_now: bool,
    /// Clips are being copied out of a history that was set aside.
    pub recovers: bool,
    /// A copy that was marked as private could not be removed.
    pub private_stuck: bool,
    /// The end before this start cut off work on the history.
    pub ended_early: bool,
    /// The history is closed for good.
    pub closed: bool,
    pub rescued: Option<recovery::Rescued>,
}

/// What the drive and the system have answered since the screen was opened.
#[derive(Default)]
struct Found {
    login: Option<Result<LoginEntry, ()>>,
    old_settings: Option<Option<String>>,
    last_backup: Option<Result<Option<SystemTime>, ()>>,
    history: Option<Result<(u64, u64), ()>>,
    removable: bool,
    portable: bool,
    has_log: bool,
}

/// The rows of the two lists, which stay the same models as long as the screen is there.
#[derive(Default)]
pub struct Rows {
    pub points: Rc<VecModel<StatusPoint>>,
    pub facts: Rc<VecModel<StatusFact>>,
}

#[derive(Default)]
pub struct Status {
    rows: Rows,
    found: RefCell<Found>,
    /// What stands there now. A button does what it said.
    page: RefCell<Option<status_view::Page>>,
}

/// Puts the rows of a list on the screen without making those anew that stay.
fn update<T: Clone + 'static>(shown: &VecModel<T>, wanted: Vec<T>, id: fn(&T) -> &SharedString) {
    let rows: Vec<T> = shown.iter().collect();
    let ids = |rows: &[T]| -> Vec<String> { rows.iter().map(|row| id(row).into()).collect() };
    let (old, new) = (ids(&rows), ids(&wanted));
    let old: Vec<&str> = old.iter().map(String::as_str).collect();
    let new: Vec<&str> = new.iter().map(String::as_str).collect();
    for step in steps(&old, &new) {
        match step {
            Step::Remove(at) => {
                shown.remove(at);
            }
            Step::Insert(at) => shown.insert(at, wanted[at].clone()),
            Step::Replace(at) => shown.set_row_data(at, wanted[at].clone()),
        }
    }
}

fn button(words: Option<&Words>) -> Help {
    words.map_or(Help::default(), |words| Help {
        label: words.label.as_str().into(),
        description: words.text.as_str().into(),
        cost: SharedString::new(),
    })
}

fn help(lang: &Lang, act: Option<&Act>) -> Help {
    button(act.map(|act| act.words(lang)).as_ref())
}

pub fn row(lang: &Lang, point: &Point) -> StatusPoint {
    StatusPoint {
        id: point.id.as_str().into(),
        fault: point.fault,
        sentence: point.sentence.as_str().into(),
        todo: point.todo.as_str().into(),
        reason: point.reason.as_str().into(),
        act: help(lang, point.act.as_ref()),
        main: point.main,
        other: help(lang, point.other.as_ref()),
    }
}

fn fact(lang: &Lang, fact: &Fact) -> StatusFact {
    StatusFact {
        id: fact.id.into(),
        name: fact.name.as_str().into(),
        value: fact.value.as_str().into(),
        act: help(lang, fact.act.as_ref()),
    }
}

/// Gives what stands there now.
pub fn fill(window: &MainWindow, lang: &Lang, known: &Known, rows: &Rows) -> status_view::Page {
    let data = window.global::<Condition>();
    let page = status_view::page(lang, known);
    data.set_title(page.title.as_str().into());
    data.set_headline(page.headline.as_str().into());
    data.set_needs_attention(page.needs_attention.as_str().into());
    let points = page.points.iter().map(|point| row(lang, point));
    update(&rows.points, points.collect(), |point| &point.id);
    let facts = page.facts.iter();
    let facts = facts.filter(|shown| !crate::help::is_later(shown.id));
    let facts = facts.map(|shown| fact(lang, shown));
    update(&rows.facts, facts.collect(), |fact| &fact.id);
    data.set_report(page.report.as_str().into());
    data.set_log_help(button(page.log.as_ref()));
    data.set_place(page.place.as_str().into());
    data.set_copy_help(button(Some(&page.copy)));
    page
}

/// Comes behind `ENDED_EARLY` in the log, so that only one start says it.
const SAID: &str = "The start after it has said so.";

fn is_unsaid(log: &str) -> bool {
    let is_about_it = |line: &&str| line.ends_with(ENDED_EARLY) || line.ends_with(SAID);
    let last = log.lines().rfind(is_about_it);
    last.is_some_and(|line| line.ends_with(ENDED_EARLY))
}

/// Whether the end before this start cut off work on the history. Only the first call after it says so.
pub(crate) fn ended_early(data: &Path) -> bool {
    let unsaid = fs::read_to_string(data.join(log::FILE)).is_ok_and(|log| is_unsaid(&log));
    if unsaid {
        log::note("history", SAID);
    }
    unsaid
}

/// The file and its log. SQLite has it open, so it is only looked at from outside.
fn size_of(history: &Path) -> u64 {
    let mut log = history.as_os_str().to_owned();
    log.push("-wal");
    let size = |path: &Path| fs::metadata(path).map_or(0, |file| file.len());
    size(history) + size(Path::new(&log))
}

impl Status {
    /// Nothing in here may call `View::heard`, which leads back here.
    pub(crate) fn fill(&self, view: &View) {
        if let Some(window) = view.window() {
            self.fill_in(view, &window);
            view.keys_changed();
        }
    }

    fn fill_in(&self, view: &View, window: &MainWindow) {
        let page = fill(window, &view.lang(), &self.known(view), &self.rows);
        self.page.replace(Some(page));
    }

    fn known(&self, view: &View) -> Known {
        let (held, loaded) = (view.held.borrow(), view.loaded.borrow());
        let (found, settings) = (self.found.borrow(), &loaded.settings);
        let backups = view.backups.state.borrow();
        let since = held.paused_since;
        let data = held.data.as_ref();
        Known {
            now: SystemTime::now(),
            data: view.dir.clone(),
            health: view.health.borrow().status().clone(),
            paused_since: since.map(|ms| view.lang().moment(ms, utc_offset_minutes(ms))),
            start: start_problems(
                held.login.as_ref(),
                loaded.cause.as_deref(),
                loaded.pause_recording,
                data,
            ),
            wants_login: settings.autostart,
            login: found.login,
            folder: held.folder.clone(),
            readable_copy: held.readable_copy.clone(),
            old_settings: found.old_settings.clone(),
            old_history: held.old_history.clone(),
            damaged: held.damaged,
            backup_failed: backups.trouble,
            foreign_backups: backups.foreign,
            backups: settings.scheduled_backup.every,
            last_backup: found.last_backup,
            elevated: elevated(),
            elevation: view.rights().elevation,
            prompt: view.rights().prompt,
            removable: found.removable,
            portable: found.portable,
            history: found.history,
            sync: false,
            never_send_is_cut: loaded.never_send().is_none(),
            sync_faults: Vec::new(),
            looks_for_updates: settings.update_check,
            newer: view.newer().map(|newer| newer.version),
            checked: view.checked(),
            has_log: found.has_log,
            ended_early: held.ended_early,
        }
    }

    fn count(&self, view: &View) {
        let history = view.dir.join(HISTORY);
        view.ask(
            self,
            move |store| Ok((store.clips().map_err(drop)?, size_of(&history))),
            |view, page, counted| {
                if counted.is_none() && !view.is_history_gone() {
                    // It opens again in a moment and is counted then.
                    return;
                }
                page.found.borrow_mut().history = Some(counted.unwrap_or(Err(())));
                page.fill(view);
            },
        );
    }

    /// Each on its own, because a backup folder can be on a server that does not answer.
    fn look(&self, view: &View) {
        self.count(view);
        view.ask_outside(self, autostart::current, |view, page, login| {
            page.found.borrow_mut().login = Some(login.map_err(drop));
            page.fill(view);
        });
        let (data, folder) = (view.dir.clone(), view.settings().scheduled_backup.folder);
        view.ask_outside(
            self,
            move || backup_plan::last(&data, Path::new(&folder)),
            |view, page, made| {
                page.found.borrow_mut().last_backup = Some(made.map_err(drop));
                page.fill(view);
            },
        );
        let (data, old) = (view.dir.clone(), view.held.borrow().old_history.clone());
        view.ask_outside(
            self,
            move || {
                let found = Found {
                    old_settings: Some(old_settings(&data)),
                    removable: volume::is_removable(&data).unwrap_or(false),
                    portable: is_portable(),
                    has_log: data.join(log::FILE).is_file(),
                    ..Found::default()
                };
                let gone = old.filter(|old| matches!(old.try_exists(), Ok(false)));
                (found, check_writable(&data), gone)
            },
            |view, page, (new, writable, gone)| {
                let mut found = page.found.borrow_mut();
                *found = Found {
                    old_settings: new.old_settings,
                    removable: new.removable,
                    portable: new.portable,
                    has_log: new.has_log,
                    login: found.login.take(),
                    ..*found
                };
                drop(found);
                {
                    let mut held = view.held.borrow_mut();
                    held.data = writable.err();
                    // Another one can wait there by now.
                    held.old_history.take_if(|old| gone.as_ref() == Some(&*old));
                }
                page.fill(view);
            },
        );
    }

    /// `id` is that of the point or the fact.
    fn act(&self, view: &Rc<View>, act: Act, id: &str) {
        let done = match act {
            Act::Show(path) => open::mark(&path).is_ok(),
            Act::Setting(id) => {
                view.go_and_back(Screen::Settings, id, "");
                true
            }
            Act::Keys => {
                let command = id.strip_prefix("hotkey ").unwrap_or_default();
                view.go_and_back(Screen::Keys, command, "");
                true
            }
            Act::StartListener => view.listen_again(),
            Act::SaveSettings => {
                // It says itself what went wrong.
                view.change_settings(view.settings());
                true
            }
            Act::AskPermission => {
                view.ask_for_permission();
                true
            }
            Act::RecordAnyway(_) => {
                view.record_anyway();
                true
            }
            Act::Rescue => {
                recovery::get_back(view);
                true
            }
            Act::NewHistory => {
                recovery::begin_anew(view);
                true
            }
            Act::Resume => {
                view.pause(false);
                true
            }
            Act::Download => view.download_update(),
        };
        if !done {
            view.tell(Cause::NotDone, &view.lang().say("status.not-done", &[]));
        }
    }
}

impl Page for Status {
    fn head(&self, lang: &Lang) -> Head {
        Head::Title(lang.say("screens.status", &[]))
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, _: &str) {
        let data = window.global::<Condition>();
        data.set_points(self.rows.points.clone().into());
        data.set_facts(self.rows.facts.clone().into());

        type Find = fn(&status_view::Page, &str) -> Option<Act>;
        let on = |find: Find| {
            let (page, view) = (Rc::downgrade(&self), Rc::downgrade(view));
            move |id: SharedString| {
                let (Some(page), Some(view)) = (page.upgrade(), view.upgrade()) else {
                    return;
                };
                let act = page.page.borrow().as_ref().and_then(|now| find(now, &id));
                if let Some(act) = act {
                    page.act(&view, act, &id);
                }
            }
        };
        data.on_act(on(|page, id| {
            page.points.iter().find(|point| point.id == id)?.act.clone()
        }));
        data.on_act_other(on(|page, id| {
            let point = page.points.iter().find(|point| point.id == id)?;
            point.other.clone()
        }));
        data.on_act_on_fact(on(|page, id| {
            page.facts.iter().find(|fact| fact.id == id)?.act.clone()
        }));
        let of = Rc::downgrade(view);
        data.on_open_log(move || {
            if let Some(view) = of.upgrade()
                && open::mark(&view.dir.join(log::FILE)).is_err()
            {
                view.tell(Cause::NotDone, &view.lang().say("status.not-done", &[]));
            }
        });
        let (page, of) = (Rc::downgrade(&self), Rc::downgrade(view));
        data.on_copy_facts(move || {
            if let (Some(page), Some(view)) = (page.upgrade(), of.upgrade()) {
                let known = page.known(&view);
                view.clipboard.write(move || copied(&known, &log::recent()));
            }
        });
        let of = Rc::downgrade(view);
        data.on_moved(move || {
            if let Some(view) = of.upgrade() {
                view.keys_changed();
            }
        });

        view.look_at_permission();
        self.look(view);
        self.fill_in(view, window);
        // A question takes the place of this screen, so the screen has to be there first.
        (view.post)(Box::new(recovery::ask_to_delete));
    }

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        let data = window.global::<Condition>();
        data.set_points(ModelRc::default());
        data.set_facts(ModelRc::default());
        // It names a folder of the person.
        data.set_place(SharedString::new());
    }

    fn keys(&self, view: &View, window: &MainWindow) -> Vec<KeyHint> {
        let hint = |key: &str, does: &str, text: &str| KeyHint {
            id: SharedString::new(),
            key: readable(key).into(),
            action: does.into(),
            label: does.into(),
            description: text.into(),
        };
        let describe = window.global::<Describe>();
        let help = describe.get_subject().help;
        let on_button = !help.label.is_empty() && !describe.get_for_pointer();
        let enter = on_button.then(|| hint("Enter", &help.label, &help.description));
        let next = view.lang().say("status.next", &[]);
        enter.into_iter().chain([hint("Tab", &next, "")]).collect()
    }

    fn follow(&self, view: &Rc<View>, window: &MainWindow, news: News) {
        match news {
            News::Clips => self.count(view),
            News::Settings => self.look(view),
            News::Front => view.look_at_permission(),
            News::Hotkeys => {}
        }
        self.fill_in(view, window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_first_start_after_it_says_that_an_end_came_too_early() {
        let early = format!("2026-12-26T06:00:00Z history: {ENDED_EARLY}\n");
        let said = format!("2026-12-26T06:01:00Z history: {SAID}\n");
        let other = "2026-12-26T06:01:00Z settings: read\n";
        for (log, unsaid) in [
            (String::new(), false),
            (format!("{early}{other}"), true),
            (format!("{early}{said}{other}"), false),
            (format!("{early}{said}{early}"), true),
        ] {
            assert_eq!(is_unsaid(&log), unsaid, "{log}");
        }
    }
}
