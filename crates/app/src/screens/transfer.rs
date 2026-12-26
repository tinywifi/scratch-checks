//! Import, export and backups. Everything slow runs on another thread, and only the answers come here.

use super::status::recovery;
use super::{Head, News, Page};
use crate::backup_plan::Trouble;
use crate::backups::count_removed;
use crate::data_folder::HISTORY;
use crate::help::{self, Cost};
use crate::lang::Lang;
use crate::notice_queue::Cause;
use crate::settings::{Every, KindLimits, ScheduledBackup, Settings};
use crate::transfer_view::{
    BackupFile, BackupRow, Failure, Form, Import, What, age, export_choices, export_done,
    export_name, export_notes, restore_list, restore_question,
};
use crate::transfer_work::{self as work, Export, Exported, Found, GoesOn, Stopped, open_again};
use crate::view::{Call, View, sentence};
use crate::worker::{Job, max_clip_bytes, now_ms};
use crate::{BackupLine, Help, KeyHint, MainWindow, Screen, TransferAction, TransferPage};
use hoardling_core::ditto::usual_places;
use hoardling_core::transform::timestamp;
use hoardling_core::{ClipId, Opened, Outcome, Store};
use hoardling_sys::{Chosen, utc_offset_minutes};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How often a running work says how far it is.
const BETWEEN: Duration = Duration::from_millis(50);
/// In the order of the choice.
const FORMS: [Form; 3] = [Form::Hoard, Form::Text, Form::Csv];
const EVERY: [(Every, &str); 3] = [
    (Every::Off, "off"),
    (Every::Day, "day"),
    (Every::Week, "week"),
];

#[derive(Default)]
pub struct Transfer {
    step: RefCell<Step>,
    /// Goes up with each step. An answer to an earlier one comes too late.
    turn: Cell<u64>,
    /// The clips that were marked as the person asked for an export.
    marked: Vec<ClipId>,
    first: Cell<Option<TransferAction>>,
    /// The person has a dialog of the system in front of them.
    choosing: Cell<bool>,
    /// Tells the running work to stop.
    stop: RefCell<Arc<AtomicBool>>,
}

#[derive(Default)]
enum Step {
    #[default]
    Home,
    /// Ditto was found at the first start.
    Offer,
    Ask(Ask),
    Running(Running),
    Message(Vec<String>),
    Export {
        whats: Vec<(What, String)>,
        what: usize,
        form: usize,
        all: u64,
    },
    /// `None` while the folder is looked at.
    Restore(Option<Backups>),
    Confirm {
        file: PathBuf,
        lines: Vec<String>,
        restoring: bool,
    },
    Regular,
}

enum Ask {
    Import {
        found: Box<Found>,
        other_computers: bool,
        limits: Option<String>,
    },
    /// Undo ends for so many clips.
    BackUp(u64),
    /// How many backups to keep from now on, and how many go for that, if anybody can tell.
    Keep(u32, Option<u64>),
}

struct Running {
    doing: Doing,
    done: u64,
    all: Option<u64>,
    stopping: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Doing {
    /// Reading a file that was picked. Nothing waits for it, so a cancel goes back at once.
    Look,
    Import,
    Export,
    BackUp,
}

struct Backups {
    rows: Vec<BackupRow>,
    lines: Vec<BackupLine>,
    proposed: i32,
    why: String,
}

impl Transfer {
    /// The page for a command, with the clips that are marked.
    pub fn at(first: TransferAction, marked: Vec<ClipId>) -> Transfer {
        Transfer {
            marked,
            first: Cell::new(Some(first)),
            ..Transfer::default()
        }
    }

    fn is_at_work(&self) -> bool {
        match &*self.step.borrow() {
            Step::Running(running) => running.doing != Doing::Look,
            Step::Confirm { restoring, .. } => *restoring,
            _ => false,
        }
    }

    /// The person wants this. While work goes on there is nothing to begin.
    fn begin(self: &Rc<Self>, view: &Rc<View>, action: TransferAction) {
        if self.is_at_work() {
            return;
        }
        match action {
            TransferAction::ImportDitto => self.import_ditto(view),
            TransferAction::ImportFile => {
                self.choose(view, None, |page, view, path| {
                    page.look_at(view, path, false)
                });
            }
            TransferAction::ExportFile => self.ask_what(view, Form::Hoard),
            TransferAction::ExportText => self.ask_what(view, Form::Text),
            TransferAction::BackupNow => self.ask_to_back_up(view),
            TransferAction::Restore => self.list(view),
            TransferAction::Regular => self.enter(view, Step::Regular),
        }
    }

    fn enter(&self, view: &Rc<View>, step: Step) {
        self.turn.set(self.turn.get() + 1);
        self.step.replace(step);
        let Some(window) = shown(view) else { return };
        self.draw(view, &window);
        let data = window.global::<crate::Transfer>();
        // The focus goes to where the new page begins.
        data.set_opens(data.get_opens() + 1);
        view.keys_changed();
    }

    /// Looks something up on a thread of its own, since a drive can be slow.
    fn aside<T: Send + 'static>(
        &self,
        view: &Rc<View>,
        work: impl FnOnce() -> T + Send + 'static,
        then: impl FnOnce(&Rc<Transfer>, &Rc<View>, T) + Send + 'static,
    ) {
        let (post, back) = (view.post.clone(), self.back_here(view));
        let thread = thread::Builder::new().name("transfer".into());
        let made = thread.spawn(move || {
            let found = work();
            post(Box::new(move |view| {
                if let Some(page) = back(view) {
                    then(&page, view, found);
                }
            }));
        });
        if let Err(e) = made {
            view.tell(Cause::NotDone, &sentence(&e.to_string()));
        }
    }

    /// Finds this page again for an answer, unless it was left or shows something else by then.
    fn back_here(&self, view: &View) -> impl FnOnce(&View) -> Option<Rc<Transfer>> + Send + use<> {
        let (serial, turn) = (view.serial(self), self.turn.get());
        move |view| {
            let page = view.still_open::<Transfer>(serial?)?;
            (page.turn.get() == turn).then_some(page)
        }
    }

    fn ask_history<T: Send + 'static>(
        &self,
        view: &Rc<View>,
        work: impl FnOnce(&Store) -> T + Send + 'static,
        then: impl FnOnce(&Rc<Transfer>, &Rc<View>, T) + Send + 'static,
    ) {
        let back = self.back_here(view);
        view.ask(self, work, move |view, _, found| {
            let Some(page) = back(view) else { return };
            match found {
                Some(found) => then(&page, view, found),
                None => page.enter(view, Step::Home),
            }
        });
    }

    /// Asks for a file, or for a new one with this name.
    fn choose(
        &self,
        view: &Rc<View>,
        new_name: Option<&str>,
        then: impl FnOnce(&Rc<Transfer>, &Rc<View>, PathBuf) + Send + 'static,
    ) {
        self.choose_with(view, then, |view, chosen| {
            view.platform.choose_file(new_name, chosen)
        });
    }

    fn choose_with(
        &self,
        view: &Rc<View>,
        then: impl FnOnce(&Rc<Transfer>, &Rc<View>, PathBuf) + Send + 'static,
        open: impl FnOnce(&View, Chosen) -> Result<(), hoardling_sys::Error>,
    ) {
        if self.choosing.replace(true) {
            return;
        }
        let (post, back) = (view.post.clone(), self.back_here(view));
        let serial = view.serial(self);
        let chosen: Chosen = Box::new(move |chosen| {
            post(Box::new(move |view| {
                if let Some(page) = serial.and_then(|serial| view.still_open::<Transfer>(serial)) {
                    page.choosing.set(false);
                }
                let Some(page) = back(view) else { return };
                match chosen {
                    Ok(Some(path)) => then(&page, view, path),
                    Ok(None) => {}
                    Err(e) => not_chosen(view, &e),
                }
            }));
        });
        if let Err(e) = open(view, chosen) {
            self.choosing.set(false);
            not_chosen(view, &e);
        }
    }

    // Import

    fn import_ditto(self: &Rc<Self>, view: &Rc<View>) {
        let place = || usual_places().into_iter().next();
        self.aside(view, place, |page, view, place| match place {
            Some(path) => page.look_at(view, path, true),
            None => page.choose(view, None, |page, view, path| {
                page.look_at(view, path, true)
            }),
        });
    }

    fn look_at(&self, view: &Rc<View>, path: PathBuf, ditto: bool) {
        self.enter(view, Running::step(Doing::Look));
        let file = path.clone();
        // Nobody may open the file of the history that is open.
        let ask = move |store: &Store| (store.is_at(&file), store.clips().ok());
        self.ask_history(view, ask, move |page, view, (is_ours, present)| {
            if is_ours {
                return page.failed(view, Failure::OwnHistory);
            }
            let look = move || work::look(&path, ditto);
            page.aside(view, look, move |page, view, found| match found {
                Ok(found) => page.ask_to_import(view, found, present),
                Err(failure) => page.failed(view, failure),
            });
        });
    }

    fn ask_to_import(&self, view: &Rc<View>, found: Found, present: Option<u64>) {
        let clips = present.zip(found.clips()).map(|(a, b)| a + b);
        let limits = about_limits(&view.lang(), &view.settings(), clips);
        let ask = Ask::Import {
            found: Box::new(found),
            other_computers: false,
            limits,
        };
        self.enter(view, Step::Ask(ask));
    }

    fn import(&self, view: &Rc<View>, found: Found, other_computers: bool) {
        self.work(view, Doing::Import, move |store, goes_on, lang| {
            let done = work::import(store, found, other_computers, goes_on);
            let (import, full) = match done {
                Ok(outcome) => {
                    let Outcome {
                        added,
                        merged,
                        skipped,
                        drive_full,
                    } = outcome;
                    let done = Import::Done {
                        added,
                        merged,
                        skipped,
                    };
                    (done, drive_full)
                }
                Err(Stopped::Cancelled) => (Import::Cancelled, false),
                Err(Stopped::Failed(failure)) => (Import::Failed(failure), false),
            };
            let mut lines = import.lines(lang);
            if full {
                lines.push(lang.say("transfer.drive-full", &[]));
            }
            lines
        });
    }

    // Export

    fn ask_what(&self, view: &Rc<View>, form: Form) {
        let count = |store: &Store| store.clips().unwrap_or_default();
        let marked = self.marked.len();
        self.ask_history(view, count, move |page, view, all| {
            let whats = export_choices(&view.lang(), marked as u64, all);
            // One clip is always marked, which does not say that the person means that one.
            let what = usize::from(marked == 1);
            let form = FORMS.iter().position(|one| *one == form).unwrap_or(0);
            page.enter(
                view,
                Step::Export {
                    whats,
                    what,
                    form,
                    all,
                },
            );
        });
    }

    fn export(&self, view: &Rc<View>) {
        let Some((what, form)) = self.wanted() else {
            return;
        };
        let name = export_name(form, &today());
        let clips = (what == What::Selected).then(|| self.marked.clone());
        self.choose(view, Some(&name), move |page, view, to| {
            let export = Export {
                clips,
                form,
                separator: view.settings().paste_separator,
                to,
            };
            page.work(
                view,
                Doing::Export,
                move |store, goes_on, lang| match work::export(store, &export, goes_on) {
                    Ok(done) => exported(lang, done),
                    Err(why) => vec![stopped(lang, why, "transfer.screen.export-cancelled")],
                },
            );
        });
    }

    fn wanted(&self) -> Option<(What, Form)> {
        let step = self.step.borrow();
        let Step::Export {
            whats, what, form, ..
        } = &*step
        else {
            return None;
        };
        Some((whats.get(*what)?.0, *FORMS.get(*form)?))
    }

    // Backups

    fn ask_to_back_up(&self, view: &Rc<View>) {
        let waiting = |store: &Store| store.deleted_waiting().unwrap_or_default();
        self.ask_history(view, waiting, |page, view, waiting| match waiting {
            0 => page.back_up(view),
            clips => page.enter(view, Step::Ask(Ask::BackUp(clips))),
        });
    }

    fn back_up(&self, view: &Rc<View>) {
        // Not like one of the regular ones, which are counted and removed.
        let name = format!("hoardling-{}.db", today());
        self.choose(view, Some(&name), |page, view, to| {
            page.work(view, Doing::BackUp, move |store, goes_on, lang| {
                let mut lines = Vec::new();
                match work::back_up(store, &to, goes_on) {
                    Ok(is_damaged) => {
                        lines.push(lang.say("transfer.screen.backed-up", &[]));
                        if is_damaged {
                            lines.push(lang.say("transfer.screen.backup-damaged", &[]));
                        }
                    }
                    Err(why) => {
                        lines.push(stopped(lang, why, "transfer.screen.backup-cancelled"));
                    }
                }
                lines
            });
        });
    }

    fn list(&self, view: &Rc<View>) {
        self.enter(view, Step::Restore(None));
        let folder = view.settings().scheduled_backup.folder;
        let look = move || {
            if folder.is_empty() {
                return Ok(Vec::new());
            }
            work::backups_in(Path::new(&folder)).map_err(|e| Failure::from_io(&e))
        };
        self.aside(view, look, |page, view, files| {
            let (files, failure) = match files {
                Ok(files) => (files, None),
                Err(failure) => (Vec::new(), Some(failure)),
            };
            let mut found = Backups::of(&view.lang(), files, SystemTime::now());
            if let Some(failure) = failure {
                found.why = failure.sentence(&view.lang());
            }
            page.enter(view, Step::Restore(Some(found)));
        });
    }

    fn other_file(&self, view: &Rc<View>) {
        self.choose(view, None, |page, view, path| {
            let file = path.clone();
            let ask = move |store: &Store| store.is_at(&file);
            page.ask_history(view, ask, move |page, view, is_ours| {
                if is_ours {
                    return page.failed(view, Failure::OwnHistory);
                }
                let look = move || work::look_at_backup(&path);
                page.aside(view, look, |page, view, file| match file {
                    Ok(file) => page.confirm(view, file, true),
                    Err(failure) => page.failed(view, failure),
                });
            });
        });
    }

    fn ask_restore(&self, view: &Rc<View>, id: &str) {
        let step = self.step.borrow();
        let Step::Restore(Some(found)) = &*step else {
            return;
        };
        let row = found.rows.iter().find(|row| id_of(&row.file) == id);
        let file = row.map(|row| row.file.clone());
        drop(step);
        if let Some(file) = file {
            self.confirm(view, file, false);
        }
    }

    fn confirm(&self, view: &Rc<View>, file: BackupFile, is_other: bool) {
        let count = |store: &Store| store.clips().unwrap_or_default();
        self.ask_history(view, count, move |page, view, present| {
            let lang = view.lang();
            let found = restore_list(&lang, vec![file.clone()], SystemTime::now());
            let Some(row) = found.rows.first() else {
                return;
            };
            let mut lines = restore_question(&lang, row, present);
            if is_other && let Some(first) = lines.first_mut() {
                let name = file.path.file_name().unwrap_or_default().to_string_lossy();
                let when = when(&lang, file.made);
                let values = [("when", when.as_str()), ("file", &name)];
                *first = lang.say("transfer.screen.question-file", &values);
            }
            lines.extend(about_limits(&lang, &view.settings(), file.clips));
            let step = Step::Confirm {
                file: file.path,
                lines,
                restoring: false,
            };
            page.enter(view, step);
        });
    }

    /// Only the one that the question was about.
    fn restore(&self, view: &Rc<View>, id: &str) {
        let backup = match &mut *self.step.borrow_mut() {
            Step::Confirm {
                file, restoring, ..
            } if !*restoring && file.to_string_lossy() == id => {
                *restoring = true;
                file.clone()
            }
            _ => return,
        };
        if let Some(window) = shown(view) {
            self.draw(view, &window);
        }
        let (lang, most) = (view.lang(), max_clip_bytes(&view.settings()));
        self.reopen(view, move |history, _| {
            let done = work::restore(&backup, history);
            let mut lines = Vec::new();
            let kept = done.kept.map(|kept| {
                let name = kept.file_name().unwrap_or_default();
                name.to_string_lossy().into_owned()
            });
            match (done.failed, kept) {
                (None, Some(file)) => {
                    lines.push(lang.say("transfer.screen.restored", &[("file", &file)]));
                }
                (None, None) => lines.push(lang.say("transfer.screen.restored-only", &[])),
                (Some(failure), kept) => {
                    lines.push(failure.sentence(&lang));
                    let still = |file: String| lang.say("transfer.screen.kept", &[("file", &file)]);
                    lines.extend(kept.map(still));
                }
            }
            match open_again(history) {
                Ok(mut opened) => {
                    opened.store.set_max_clip_bytes(most);
                    let old = set_aside_now(&opened);
                    lines.extend(old.map(|old| recovery::why_new(&lang, &old)));
                    (Some(opened), lines)
                }
                Err(e) => {
                    lines.push(not_open(&lang, &e));
                    (None, lines)
                }
            }
        });
    }

    // Work on the history

    /// Does this with the history on another thread. What it says at the end stands on the page then.
    fn work(
        &self,
        view: &Rc<View>,
        doing: Doing,
        work: impl FnOnce(&mut Store, &mut GoesOn<'_>, &Lang) -> Vec<String> + Send + 'static,
    ) {
        self.enter(view, Running::step(doing));
        let (lang, most) = (view.lang(), max_clip_bytes(&view.settings()));
        self.reopen(view, move |history, goes_on| {
            let mut opened = match open_again(history) {
                Ok(opened) => opened,
                Err(e) => return (None, vec![not_open(&lang, &e)]),
            };
            opened.store.set_max_clip_bytes(most);
            let lines = match set_aside_now(&opened) {
                // The person did not mean an empty one.
                Some(old) => vec![recovery::why_new(&lang, &old)],
                None => work(&mut opened.store, goes_on, &lang),
            };
            (Some(opened), lines)
        });
    }

    /// Nothing that a program marks as private a moment after its copy may get into another file.
    fn reopen(
        &self,
        view: &Rc<View>,
        work: impl FnOnce(&Path, &mut GoesOn<'_>) -> (Option<Opened>, Vec<String>) + Send + 'static,
    ) {
        let Some(serial) = view.serial(self) else {
            return;
        };
        let stop = Arc::new(AtomicBool::new(false));
        self.stop.replace(stop.clone());
        let (post, history) = (view.post.clone(), view.dir.join(HISTORY));
        let job = Job::Reopen(Box::new(move || {
            let mut told: Option<Instant> = None;
            let mut goes_on = move |done, all| {
                if told.is_none_or(|told| told.elapsed() >= BETWEEN) {
                    told = Some(Instant::now());
                    post(Box::new(move |view| {
                        if let Some(page) = view.still_open::<Transfer>(serial) {
                            page.got_on(view, done, all);
                        }
                    }));
                }
                !stop.load(Ordering::SeqCst)
            };
            let began = SystemTime::now();
            let (opened, lines) = work(&history, &mut goes_on);
            let is_open = opened.is_some();
            let old = opened.as_ref().and_then(set_aside_now);
            let then: Call = Box::new(move |view| {
                if let Some(old) = old {
                    recovery::at_start(view, old, began);
                }
                if !is_open {
                    view.on_history_gone();
                }
                ended(view, serial, Some(lines));
            });
            (opened.map(|opened| opened.store), then)
        }));
        let refused: Call = Box::new(move |view| ended(view, serial, None));
        let job = Job::OrElse(Box::new(job), refused);
        view.send(Job::Settled(Box::new(job)));
    }

    fn got_on(&self, view: &Rc<View>, done: u64, all: Option<u64>) {
        if let Step::Running(running) = &mut *self.step.borrow_mut() {
            (running.done, running.all) = (done, all);
        }
        if let Some(window) = shown(view) {
            self.draw_running(&view.lang(), &window);
        }
    }

    fn cancel(&self, view: &Rc<View>) {
        let is_look = match &mut *self.step.borrow_mut() {
            Step::Running(running) => {
                running.stopping = true;
                running.doing == Doing::Look
            }
            _ => return,
        };
        if is_look {
            return self.enter(view, Step::Home);
        }
        self.stop.borrow().store(true, Ordering::SeqCst);
        if let Some(window) = shown(view) {
            self.draw_running(&view.lang(), &window);
        }
    }

    fn failed(&self, view: &Rc<View>, failure: Failure) {
        self.enter(view, Step::Message(vec![failure.sentence(&view.lang())]));
    }

    // The answers of the person

    fn yes(self: &Rc<Self>, view: &Rc<View>) {
        if !matches!(&*self.step.borrow(), Step::Ask(_) | Step::Offer) {
            return;
        }
        match self.step.take() {
            Step::Ask(Ask::Import {
                found,
                other_computers,
                ..
            }) => self.import(view, *found, other_computers),
            Step::Ask(Ask::BackUp(_)) => {
                self.enter(view, Step::Home);
                self.back_up(view);
            }
            Step::Ask(Ask::Keep(keep, _)) => {
                self.enter(view, Step::Regular);
                change_backups(view, |backup| backup.keep = keep);
            }
            _ => {
                self.enter(view, Step::Home);
                self.import_ditto(view);
            }
        }
    }

    fn no(&self, view: &Rc<View>) {
        let step = match &*self.step.borrow() {
            Step::Ask(Ask::Keep(..)) => Step::Regular,
            _ => Step::Home,
        };
        self.enter(view, step);
    }

    fn back(&self, view: &Rc<View>) {
        let was_asked = match &*self.step.borrow() {
            Step::Confirm { restoring, .. } if *restoring => return,
            Step::Confirm { .. } => true,
            _ => false,
        };
        if was_asked {
            self.list(view);
        } else {
            self.enter(view, Step::Home);
        }
    }

    fn set_keep(&self, view: &Rc<View>, keep: i32) {
        let Ok(keep) = u32::try_from(keep) else {
            return;
        };
        let now = view.settings().scheduled_backup;
        if keep >= now.keep {
            if keep > now.keep {
                change_backups(view, |backup| backup.keep = keep);
            }
            return;
        }
        let back = self.back_here(view);
        count_removed(view, ScheduledBackup { keep, ..now }, move |view, gone| {
            let Some(page) = back(view) else { return };
            if gone == Some(0) {
                return change_backups(view, |backup| backup.keep = keep);
            }
            page.enter(view, Step::Ask(Ask::Keep(keep, gone)));
        });
    }

    fn choose_folder(&self, view: &Rc<View>) {
        let take = |page: &Rc<Transfer>, view: &Rc<View>, folder: PathBuf| match folder.to_str() {
            Some(folder) => change_backups(view, |backup| backup.folder = folder.to_string()),
            None => page.failed(view, Failure::Unexpected),
        };
        self.choose_with(view, take, |view, chosen| {
            view.platform.choose_folder(chosen)
        });
    }

    // What the page shows

    fn draw(&self, view: &View, window: &MainWindow) {
        let data = window.global::<crate::Transfer>();
        let lang = view.lang();
        let step = self.step.borrow();
        draw_settings(view, window);
        let cancel = words(&lang, "cancel", "");
        let back = words(&lang, "back", "");
        data.set_other_help(Help::default());
        match &*step {
            Step::Home => data.set_page(TransferPage::Home),
            Step::Offer => {
                data.set_lines(strings([lang.say("transfer.offer-ditto", &[])]));
                data.set_yes_help(words(&lang, "import", ""));
                data.set_no_help(words(&lang, "not-now", ""));
                data.set_page(TransferPage::Offer);
            }
            Step::Ask(ask) => {
                let (lines, yes) = ask.lines(&lang);
                data.set_lines(strings(lines));
                data.set_yes_help(words(&lang, yes, ""));
                data.set_no_help(cancel);
                if let Ask::Import {
                    other_computers, ..
                } = ask
                {
                    data.set_other_help(Help {
                        label: lang.say("transfer.other-computers", &[]).into(),
                        ..Help::default()
                    });
                    let warning = lang.say("transfer.other-computers-warning", &[]);
                    data.set_other_warning(warning.into());
                    data.set_other_on(*other_computers);
                }
                data.set_page(TransferPage::Ask);
            }
            Step::Running(running) => {
                running.draw(&lang, &data);
                data.set_cancel_help(cancel);
                data.set_page(TransferPage::Running);
            }
            Step::Message(lines) => {
                data.set_lines(strings(lines.iter().cloned()));
                data.set_back_help(words(&lang, "done", ""));
                data.set_page(TransferPage::Message);
            }
            Step::Export {
                whats, what, form, ..
            } => {
                data.set_whats(strings(whats.iter().map(|(_, label)| label.clone())));
                data.set_what(index(*what));
                data.set_form(index(*form));
                data.set_lines(strings(step.notes(&lang, self.marked.len())));
                data.set_back_help(back);
                data.set_page(TransferPage::Export);
            }
            Step::Restore(found) => {
                let lines = found.as_ref().map(|found| found.lines.clone());
                data.set_backups(model(lines.unwrap_or_default()));
                data.set_proposed(found.as_ref().map_or(-1, |found| found.proposed));
                let looking = || lang.say("transfer.screen.looking", &[]);
                let why = found.as_ref().map(|found| found.why.clone());
                data.set_why(why.unwrap_or_else(looking).into());
                data.set_back_help(back);
                data.set_page(TransferPage::Restore);
            }
            Step::Confirm {
                file,
                lines,
                restoring,
            } => {
                data.set_lines(strings(lines.iter().cloned()));
                data.set_asked(file.to_string_lossy().as_ref().into());
                data.set_password_needed(false);
                data.set_password_wrong("".into());
                data.set_restoring(*restoring);
                data.set_cancel_help(cancel);
                data.set_page(TransferPage::Confirm);
            }
            Step::Regular => {
                data.set_back_help(back);
                data.set_page(TransferPage::Regular);
            }
        }
    }

    fn draw_running(&self, lang: &Lang, window: &MainWindow) {
        if let Step::Running(running) = &*self.step.borrow() {
            running.draw(lang, &window.global::<crate::Transfer>());
        }
    }

    fn set_export(&self, view: &View, set: impl FnOnce(&mut usize, &mut usize)) {
        let mut step = self.step.borrow_mut();
        let Step::Export { what, form, .. } = &mut *step else {
            return;
        };
        set(what, form);
        let (what, form) = (index(*what), index(*form));
        if let Some(window) = shown(view) {
            let data = window.global::<crate::Transfer>();
            data.set_what(what);
            data.set_form(form);
            data.set_lines(strings(step.notes(&view.lang(), self.marked.len())));
        }
    }

    fn set_other(&self, window: &MainWindow, on: bool) {
        if let Step::Ask(Ask::Import {
            other_computers, ..
        }) = &mut *self.step.borrow_mut()
        {
            *other_computers = on;
            window.global::<crate::Transfer>().set_other_on(on);
        }
    }

    fn connect(self: &Rc<Self>, view: &Rc<View>, window: &MainWindow) {
        let data = window.global::<crate::Transfer>();
        let (page, view) = (Rc::downgrade(self), Rc::downgrade(view));
        let with = move |act: &dyn Fn(&Rc<Transfer>, &Rc<View>)| {
            if let (Some(page), Some(view)) = (page.upgrade(), view.upgrade()) {
                act(&page, &view);
            }
        };
        let to = with.clone();
        data.on_open(move |action| to(&|page, view| page.begin(view, action)));
        let to = with.clone();
        data.on_yes(move || to(&|page, view| page.yes(view)));
        let to = with.clone();
        data.on_no(move || to(&|page, view| page.no(view)));
        let to = with.clone();
        data.on_other(move |on| {
            to(&|page, view| {
                if let Some(window) = shown(view) {
                    page.set_other(&window, on);
                }
            });
        });
        let to = with.clone();
        data.on_cancel(move || to(&|page, view| page.cancel(view)));
        let to = with.clone();
        data.on_back(move || to(&|page, view| page.back(view)));
        let to = with.clone();
        data.on_set_what(move |at| {
            to(&|page, view| page.set_export(view, |what, _| *what = place(at)));
        });
        let to = with.clone();
        data.on_set_form(move |at| {
            to(&|page, view| page.set_export(view, |_, form| *form = place(at)));
        });
        let to = with.clone();
        data.on_write(move || to(&|page, view| page.export(view)));
        let to = with.clone();
        data.on_other_file(move || to(&|page, view| page.other_file(view)));
        let to = with.clone();
        data.on_ask_restore(move |id| to(&|page, view| page.ask_restore(view, &id)));
        let to = with.clone();
        // shortcut: the password is not used, since this version makes no encrypted backups. Hand it to
        // `hoardling_core::restore` once it does.
        data.on_restore(move |id, _| to(&|page, view| page.restore(view, &id)));
        let to = with.clone();
        data.on_set_every(move |at| {
            to(&|_, view| {
                if let Some((every, _)) = EVERY.get(place(at)) {
                    change_backups(view, |backup| backup.every = *every);
                }
            });
        });
        let to = with.clone();
        data.on_choose_folder(move || to(&|page, view| page.choose_folder(view)));
        data.on_set_keep(move |keep| with(&|page, view| page.set_keep(view, keep)));
        let window = window.as_weak();
        data.on_backup_place(move |id| {
            let Some(window) = window.upgrade() else {
                return -1;
            };
            let backups = window.global::<crate::Transfer>().get_backups();
            backups
                .iter()
                .position(|one| one.id == id)
                .map_or(-1, index)
        });
    }
}

impl Page for Transfer {
    fn head(&self, lang: &Lang) -> Head {
        Head::Title(lang.say("screens.transfer", &[]))
    }

    /// `at` is a command, `ditto` for the button of the first start, or `offer` to ask before that.
    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, at: &str) {
        let first = self.first.take().or(match at {
            "ditto" | "import-ditto" => Some(TransferAction::ImportDitto),
            "import-file" => Some(TransferAction::ImportFile),
            "export-file" => Some(TransferAction::ExportFile),
            "export-text" => Some(TransferAction::ExportText),
            "backup-now" => Some(TransferAction::BackupNow),
            "restore-backup" => Some(TransferAction::Restore),
            "scheduled-backup" => Some(TransferAction::Regular),
            _ => None,
        });
        self.connect(view, window);
        fill_texts(&view.lang(), window);
        if at == "offer" && !self.is_at_work() {
            self.step.replace(Step::Offer);
        }
        self.draw(view, window);
        window.global::<crate::Transfer>().set_marked("".into());
        if let Some(action) = first {
            self.begin(view, action);
        }
    }

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        let data = window.global::<crate::Transfer>();
        data.set_lines(ModelRc::default());
        data.set_whats(ModelRc::default());
        data.set_backups(ModelRc::default());
        data.set_marked("".into());
        data.set_asked("".into());
        data.set_page(TransferPage::Home);
    }

    fn keys(&self, _: &View, _: &MainWindow) -> Vec<KeyHint> {
        Vec::new()
    }

    fn escape(&self, window: &MainWindow) -> bool {
        window.global::<crate::Transfer>().invoke_escape()
    }

    fn stays(&self) -> bool {
        self.is_at_work()
    }

    /// The copies that were made during the work are saved only after it.
    fn end(&self, _: &View) {
        if let Ok(stop) = self.stop.try_borrow() {
            stop.store(true, Ordering::SeqCst);
        }
    }

    fn follow(&self, view: &Rc<View>, window: &MainWindow, news: News) {
        if news == News::Settings {
            draw_settings(view, window);
        }
    }
}

impl Ask {
    /// With the key of the words for a yes.
    fn lines(&self, lang: &Lang) -> (Vec<String>, &'static str) {
        match self {
            Ask::Import {
                found,
                other_computers,
                limits,
            } => {
                let ask = Import::Ask {
                    source: found.source(),
                    clips: found.clips(),
                    other_computers: *other_computers,
                };
                let mut lines = ask.lines(lang);
                lines.extend(limits.clone());
                (lines, "import")
            }
            Ask::BackUp(clips) => {
                let line = lang.count("transfer.screen.undo-ends", *clips, &[]);
                (vec![line], "back-up")
            }
            Ask::Keep(_, Some(gone)) => {
                let line = lang.count("transfer.screen.keep-fewer", *gone, &[]);
                (vec![line], "keep-yes")
            }
            Ask::Keep(keep, None) => {
                let keep = keep.to_string();
                let line = lang.say("transfer.screen.keep-unknown", &[("keep", &keep)]);
                (vec![line], "keep-yes")
            }
        }
    }
}

impl Step {
    /// What the person reads before an export.
    fn notes(&self, lang: &Lang, marked: usize) -> Vec<String> {
        let Step::Export {
            whats,
            what,
            form,
            all,
        } = self
        else {
            return Vec::new();
        };
        let clips = match whats.get(*what) {
            Some((What::Selected, _)) => marked as u64,
            _ => *all,
        };
        let form = FORMS.get(*form).copied().unwrap_or(Form::Hoard);
        export_notes(lang, form, clips)
    }
}

impl Running {
    fn step(doing: Doing) -> Step {
        Step::Running(Running {
            doing,
            done: 0,
            all: None,
            stopping: false,
        })
    }

    fn draw(&self, lang: &Lang, data: &crate::Transfer<'_>) {
        let lines = match self.doing {
            Doing::Import if self.stopping => vec![lang.say("transfer.stopping", &[])],
            _ if self.stopping => vec![lang.say("transfer.screen.ending", &[])],
            Doing::Look => vec![lang.say("transfer.screen.reading", &[])],
            Doing::Import => Import::Running {
                done: self.done,
                total: self.all,
                stopping: false,
            }
            .lines(lang),
            Doing::Export => vec![lang.say("transfer.screen.exporting", &[])],
            Doing::BackUp => vec![lang.say("transfer.screen.backing-up", &[])],
        };
        data.set_lines(strings(lines));
        data.set_stopping(self.stopping);
        data.set_progress(match self.all {
            Some(all) if all > 0 => (self.done as f64 / all as f64) as f32,
            _ => -1.0,
        });
    }
}

impl Backups {
    fn of(lang: &Lang, files: Vec<BackupFile>, now: SystemTime) -> Backups {
        let restore = restore_list(lang, files, now);
        let whens: Vec<String> = restore
            .rows
            .iter()
            .map(|row| when(lang, row.file.made))
            .collect();
        let lines = restore.rows.iter().enumerate().map(|(at, row)| {
            let is_proposed = restore.proposed == Some(at);
            let hint = restore.reason.rsplit('.').next().unwrap_or_default();
            let hint = lang.say(&format!("transfer.screen.hint-{hint}"), &[]);
            let only = |text: &str| SharedString::from(if is_proposed { text } else { "" });
            // Two of the same minute are told apart by their files.
            let is_double = whens.iter().filter(|when| **when == whens[at]).count() > 1;
            let name = row.file.path.file_name().unwrap_or_default();
            BackupLine {
                id: id_of(&row.file).into(),
                age: row.age.as_str().into(),
                when: whens[at].as_str().into(),
                file: if is_double {
                    name.to_string_lossy().as_ref().into()
                } else {
                    SharedString::new()
                },
                hint: only(&hint),
                reason: only(&restore.why),
                note: match (row.file.clips, row.file.encrypted) {
                    (Some(_), false) => format!("{} \u{b7} {}", row.clips, row.size),
                    // This version cannot ask for its password.
                    (_, true) => lang.say("transfer.screen.encrypted", &[]),
                    (None, false) => row.clips.clone(),
                }
                .into(),
                opens: row.file.clips.is_some() && !row.file.encrypted,
                encrypted: row.file.encrypted,
            }
        });
        let lines: Vec<BackupLine> = lines.collect();
        let first = lines.iter().position(|line| line.opens);
        // The reason of the proposed one stands on its row. What follows the reason stays.
        let said = lang.say(restore.reason, &[]);
        let why = match restore.why.strip_prefix(&said) {
            Some(rest) if restore.proposed.is_some() => rest.trim().to_string(),
            _ => restore.why.clone(),
        };
        Backups {
            proposed: restore.proposed.or(first).map_or(-1, index),
            rows: restore.rows,
            lines,
            why,
        }
    }
}

/// What the history was until just now, if it is a new one. An old one that waits for longer says nothing
/// about this one.
fn set_aside_now(opened: &Opened) -> Option<PathBuf> {
    opened.recovered_from.clone().filter(|_| opened.created)
}

/// The regular backup has come to something new.
pub(crate) fn refresh(view: &Rc<View>) {
    if let Some(window) = shown(view) {
        draw_settings(view, &window);
    }
}

/// The work is done, or was refused for a reason that the person was told.
fn ended(view: &Rc<View>, serial: u64, lines: Option<Vec<String>>) {
    let page = view.still_open::<Transfer>(serial);
    if let Some(page) = &page
        && matches!(&*page.step.borrow(), Step::Confirm { .. })
    {
        view.forget_pages(&**page);
    }
    match (page, shown(view)) {
        (Some(page), Some(_)) => {
            page.enter(view, lines.map_or(Step::Home, Step::Message));
        }
        (page, _) => {
            if let Some(page) = page {
                page.step.replace(Step::Home);
            }
            if let Some(lines) = lines {
                view.tell(Cause::Done, &lines.join(" "));
            }
            view.let_go();
        }
    }
}

fn shown(view: &View) -> Option<MainWindow> {
    view.window().filter(|_| view.shown() == Screen::Transfer)
}

fn change_backups(view: &Rc<View>, change: impl FnOnce(&mut ScheduledBackup)) {
    let mut settings = view.settings();
    change(&mut settings.scheduled_backup);
    view.change_settings(settings);
}

fn not_chosen(view: &View, why: &hoardling_sys::Error) {
    let (lang, why) = (view.lang(), why.to_string());
    let why = lang.english(&why);
    let said = lang.say("transfer.screen.not-chosen", &[("why", &why)]);
    view.tell(Cause::NotDone, &said);
}

fn not_open(lang: &Lang, why: &hoardling_core::Error) -> String {
    lang.say(
        "transfer.not-open",
        &[("why", &lang.english(&why.to_string()))],
    )
}

fn stopped(lang: &Lang, why: Stopped, cancelled: &str) -> String {
    match why {
        Stopped::Cancelled => lang.say(cancelled, &[]),
        Stopped::Failed(failure) => failure.sentence(lang),
    }
}

fn exported(lang: &Lang, done: Exported) -> Vec<String> {
    let mut lines = vec![export_done(lang, done.written, done.left_out)];
    if done.temporary > 0 {
        lines.push(lang.count("transfer.export.temporary", done.temporary, &[]));
    }
    lines
}

/// The clean-up goes by the limits soon after, also for clips that have just come. `clips` is how many
/// there will be, if that is known.
fn about_limits(lang: &Lang, settings: &Settings, clips: Option<u64>) -> Option<String> {
    // Nobody knows yet how large the history will be.
    let by_size = settings.max_history_mb.is_some();
    let by_age = settings.max_age_days.is_some() || settings.kind_limits != KindLimits::default();
    let is_over = |most: u32| clips.is_none_or(|clips| clips > u64::from(most));
    let goes = by_age || by_size || settings.max_clips.is_some_and(is_over);
    goes.then(|| lang.say("transfer.limits", &[]))
}

fn draw_settings(view: &View, window: &MainWindow) {
    let data = window.global::<crate::Transfer>();
    let (lang, backup) = (view.lang(), view.settings().scheduled_backup);
    let state = view.backups.state.borrow();
    let every = EVERY.iter().position(|(every, _)| *every == backup.every);
    let every = every.unwrap_or(0);
    let state_of = lang.say(&format!("choice.every.{}", EVERY[every].1), &[]);
    data.set_regular_state(state_of.into());
    data.set_every(index(every));
    data.set_keep(i32::try_from(backup.keep).unwrap_or(i32::MAX));
    let is_on = backup.every != Every::Off;
    let trouble = match state.trouble {
        _ if is_on && backup.folder.is_empty() => Some(Trouble::NoFolder),
        None if state.foreign => Some(Trouble::Foreign),
        trouble => trouble,
    };
    let problem = trouble.map(|trouble| trouble.sentence(&lang));
    data.set_problem(problem.unwrap_or_default().into());
    data.set_folder(if backup.folder.is_empty() {
        lang.say("transfer.screen.no-folder", &[]).into()
    } else {
        backup.folder.into()
    });
    let (mut last, mut short) = (String::new(), String::new());
    match state.last {
        Some(Some((made, clips))) => {
            let age = age(&lang, made, SystemTime::now());
            let clips = lang.count("clips", clips, &[]);
            last = lang.say("transfer.screen.last", &[("age", &age), ("clips", &clips)]);
            short = lang.say("transfer.screen.last-short", &[("age", &age)]);
        }
        Some(None) => last = lang.say("transfer.screen.never", &[]),
        None => {}
    }
    data.set_last(last.into());
    data.set_last_short(short.into());
}

/// What stays the same for as long as the screen is open.
fn fill_texts(lang: &Lang, window: &MainWindow) {
    let data = window.global::<crate::Transfer>();
    let say = |key: &str| SharedString::from(lang.say(&format!("transfer.screen.{key}"), &[]));
    data.set_import_ditto_help(help_of(lang, "import-ditto"));
    data.set_import_file_help(help_of(lang, "import-file"));
    data.set_export_file_help(help_of(lang, "export-file"));
    data.set_export_text_help(help_of(lang, "export-text"));
    data.set_backup_now_help(help_of(lang, "backup-now"));
    data.set_restore_help(help_of(lang, "restore-backup"));
    data.set_regular_help(help_of(lang, "scheduled-backup"));
    data.set_import_section(say("section-import"));
    data.set_export_section(say("section-export"));
    data.set_backup_section(say("section-backups"));
    data.set_open_warning(say("readable"));
    data.set_what_help(words(lang, "what", "what-about"));
    data.set_form_help(words(lang, "form", "form-about"));
    data.set_forms(strings(FORMS.map(|form| form.label(lang))));
    data.set_write_help(words(lang, "write", ""));
    data.set_backups_help(words(lang, "backups", "backups-about"));
    data.set_other_file_help(words(lang, "other-file", ""));
    data.set_choose_help(words(lang, "choose", ""));
    data.set_password_help(words(lang, "password", "password-about"));
    data.set_restore_now_help(words(lang, "restore", ""));
    data.set_restoring_words(say("restoring"));
    data.set_every_help(Help {
        label: say("every"),
        ..help_of(lang, "scheduled-backup")
    });
    let everys = EVERY.map(|(_, key)| lang.say(&format!("choice.every.{key}"), &[]));
    data.set_everys(strings(everys));
    data.set_folder_help(words(lang, "folder", "folder-about"));
    data.set_keep_help(words(lang, "keep", "keep-about"));
    data.set_keep_limits(say("keep-limits"));
}

fn help_of(lang: &Lang, id: &str) -> Help {
    let Some(entry) = help::entry(id) else {
        return Help::default();
    };
    Help {
        label: lang.label(entry).into(),
        description: lang.text(entry).into(),
        // A cost that nobody measured is not shown.
        cost: match entry.cost {
            Cost::Measured(text) => text.into(),
            _ => SharedString::new(),
        },
    }
}

/// Both are keys under `transfer.screen`, and `about` may be empty.
fn words(lang: &Lang, label: &str, about: &str) -> Help {
    let say = |key: &str| match key {
        "" => SharedString::new(),
        key => lang.say(&format!("transfer.screen.{key}"), &[]).into(),
    };
    Help {
        label: say(label),
        description: say(about),
        cost: SharedString::new(),
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn strings(items: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    model(items.into_iter().map(SharedString::from).collect())
}

fn id_of(file: &BackupFile) -> String {
    file.path.to_string_lossy().into_owned()
}

fn index(at: usize) -> i32 {
    i32::try_from(at).unwrap_or(-1)
}

fn place(at: i32) -> usize {
    usize::try_from(at).unwrap_or(0)
}

fn when(lang: &Lang, made: SystemTime) -> String {
    let since = made.duration_since(UNIX_EPOCH).unwrap_or_default();
    let ms = i64::try_from(since.as_millis()).unwrap_or(i64::MAX);
    lang.moment(ms, utc_offset_minutes(ms))
}

/// The local day as `2026-12-25`.
fn today() -> String {
    let now = now_ms();
    let stamp = timestamp(now, utc_offset_minutes(now));
    let day = stamp.split_once(' ').map(|(day, _)| day.to_string());
    day.unwrap_or(stamp)
}
