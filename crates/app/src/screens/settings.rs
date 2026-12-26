//! The settings screen in the window. `settings_view` says what it lists and what a change does.

use super::{Head, News, Page};
use crate::backups::count_removed;
use crate::commands::Here;
use crate::data_folder::HISTORY;
use crate::health::Problem;
use crate::instance::elevated;
use crate::keymap::readable;
use crate::lang::Lang;
use crate::notice_queue::Cause;
use crate::rules_view::{RuleProblem, compile};
use crate::settings as stored;
use crate::settings_view::{
    self, Fault, Field, Item, Leads, Named, New, Number, Part, Question, Section, State, ToCount,
    Widget, change_or_ask, drop_outdated, entry_problem, forget_counts, held_limit,
    leave_questions, notice, only, own_separator, part_of, place, sections, to_count,
};
use crate::transfer_view::size;
use crate::view::{View, sentence};
use crate::worker::{self, Job, now_ms};
use crate::{
    Frame, Help, KeyHint, MainWindow, Screen, SettingKind, SettingLine, SettingRow, SettingsNotice,
    SettingsSection, help,
};
use hoardling_sys::volume;
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;
use std::{fs, mem};

/// A search that finds nearly everything takes a fifth of a second, so it waits for the next key.
const PAUSE: Duration = Duration::from_millis(100);

/// Nobody notices that a question comes so much later. One that comes and goes at once would move the
/// rows for nothing, and then the next Enter does not count for a while.
const COUNTS: Duration = Duration::from_millis(100);

/// What is still there when the screen comes again.
#[derive(Default)]
pub struct Lasting {
    section: RefCell<String>,
    /// The last one of the person's own.
    separator: RefCell<String>,
    questions: RefCell<Vec<Question>>,
    /// The numbers for them are on their way.
    counting: Cell<bool>,
    /// Runs as long as a new question waits for its number before it is shown.
    waits: Timer,
    /// The person has heard of the limits that came with the settings file.
    told: Cell<bool>,
    /// The person is being asked for a file.
    pub(crate) choosing: Cell<bool>,
}

impl Lasting {
    pub(crate) fn with(questions: Vec<Question>) -> Lasting {
        Lasting {
            questions: RefCell::new(questions),
            ..Lasting::default()
        }
    }
}

/// Has the worker count what the open questions need. Belongs after every new question and after every
/// change of the settings. Nothing is asked twice: what is new meanwhile is counted afterwards.
pub(crate) fn count(view: &Rc<View>) {
    let (lasting, settings) = (&view.settings_screen, view.settings());
    let mut questions = lasting.questions.borrow_mut();
    if lasting.counting.get() {
        return drop_outdated(&settings, &mut questions);
    }
    let wanted = to_count(&settings, &mut questions, &view.lang());
    if wanted.is_empty() {
        return;
    }
    lasting.counting.set(true);
    let (mut clips, mut backups) = (Vec::new(), None);
    for with in wanted {
        match with {
            ToCount::Clips(with) => clips.push(with),
            ToCount::Backups(with) => backups = Some(with),
        }
    }
    let Some(with) = backups else {
        return count_clips(view, clips, Vec::new());
    };
    let backup = with.scheduled_backup.clone();
    count_removed(view, backup, move |view, lost| {
        count_clips(view, clips, vec![(with, lost)]);
    });
}

type Counted = (stored::Settings, Option<u64>);

fn count_clips(view: &View, wanted: Vec<stored::Settings>, mut found: Vec<Counted>) {
    view.send(Job::Read(Box::new(move |store| {
        found.extend(wanted.into_iter().map(|with| {
            let lost = store.and_then(|s| s.over_limits(&worker::limits(&with), now_ms()).ok());
            (with, lost)
        }));
        Box::new(move |view| counted(view, found))
    })));
}

fn counted(view: &Rc<View>, found: Vec<Counted>) {
    let lasting = &view.settings_screen;
    lasting.counting.set(false);
    lasting.waits.stop();
    for (with, lost) in found {
        let (settings, lang) = (view.settings(), view.lang());
        let mut questions = lasting.questions.borrow_mut();
        let taken = settings_view::counted(&settings, &mut questions, &with, lost, &lang);
        drop(questions);
        if let Some(settings) = taken {
            view.change_settings(settings);
        }
    }
    count(view);
    if view.shown() != Screen::Settings {
        leave_questions(&mut lasting.questions.borrow_mut(), lasting.counting.get());
    }
    let is_known = !lasting.counting.get() && !lasting.told.get();
    if is_known && let Some((_, text)) = held_limit(&lasting.questions.borrow(), &view.lang()) {
        lasting.told.set(true);
        view.tell(Cause::HeldLimit, &text);
    }
    refresh(view);
}

/// Something that the screen shows has changed, if it is open.
pub(crate) fn refresh(view: &Rc<View>) {
    let page = view.find_page::<Settings>(|_| true);
    if let Some((page, window)) = page.zip(view.window()) {
        page.fill(view, &window);
        view.keys_changed();
    }
}

#[derive(Default)]
pub struct Settings {
    rows: Rc<VecModel<SettingRow>>,
    left: Rc<VecModel<SettingsSection>>,
    typed: RefCell<String>,
    /// What was found when it was typed.
    hits: RefCell<Vec<&'static str>>,
    problems: RefCell<Vec<RuleProblem>>,
    /// Of the history on the disk, or empty.
    size: RefCell<String>,
    pause: Timer,
}

impl Settings {
    fn look<T>(&self, view: &View, at: impl FnOnce(&stored::Settings, State) -> T) -> T {
        let (loaded, lasting) = (view.loaded.borrow(), &view.settings_screen);
        let (questions, separator) = (lasting.questions.borrow(), lasting.separator.borrow());
        let (size, problems) = (self.size.borrow(), self.problems.borrow());
        let (faults, path) = (faults(view), view.dir.join(HISTORY));
        let state = State {
            elevated: elevated(),
            lends_rights: volume::lends_rights(),
            macos: cfg!(target_os = "macos"),
            history: Some((path.as_path(), size.as_str())),
            problems: &problems,
            unread: loaded.problem.is_some(),
            paused: loaded.pause_recording,
            never_send_is_cut: loaded.never_send_is_cut,
            unsaved: view.unsaved(),
            faults: &faults,
            questions: &questions,
            counting: lasting.waits.running(),
            separator: &separator,
        };
        at(&loaded.settings, state)
    }

    fn sections(&self, view: &View) -> Vec<Section> {
        let lang = view.lang();
        self.look(view, |settings, state| sections(settings, state, &lang))
    }

    fn notice(&self, view: &View) -> Option<settings_view::Notice> {
        self.look(view, |_, state| notice(state, &view.lang()))
    }

    fn fill(&self, view: &View, window: &MainWindow) {
        let (all, lang) = (self.sections(view), view.lang());
        let typed = self.typed.borrow();
        let searching = !typed.is_empty();
        let hits = only(&all, &self.hits.borrow());
        let same = |old: &SettingsSection, new: &SettingsSection| old.id == new.id;
        update(&self.left, left(&all, &hits, searching), same, |_, _| ());
        let section = view.settings_screen.section.borrow();
        // Another version may have called the remembered one something else.
        let at = all.iter().position(|s| s.id == *section).unwrap_or(0);
        let shown = match searching {
            true => &hits[..],
            false => &all[at..=at],
        };
        update_rows(&self.rows, rows(shown, searching, &lang));

        let screen = window.global::<crate::Settings>();
        screen.set_section(at as i32);
        screen.set_typed(typed.as_str().into());
        let say = |key| SharedString::from(lang.say(key, &[]));
        screen.set_sections_label(say("settings.sections"));
        screen.set_no_hits(say("settings.no-hits"));
        screen.set_remove(say("settings.remove"));
        screen.set_emptied(say("settings.emptied"));
        screen.set_hits(match self.hits.borrow().len() as u64 {
            0 => SharedString::new(),
            count => lang.count("settings.hits", count, &[]).into(),
        });
        let notice = self.notice(view);
        screen.set_notice(
            notice.map_or_else(SettingsNotice::default, |notice| SettingsNotice {
                text: notice.text.into(),
                word: notice.word.into(),
            }),
        );
    }

    fn compile(&self, view: &View) {
        let compiled = compile(&view.loaded.borrow(), &view.lang());
        self.problems.replace(compiled.problems);
    }

    fn measure(&self, view: &View) {
        let path = view.dir.join(HISTORY);
        let show = |view: &Rc<View>, page: &Settings, found: Option<Option<u64>>| {
            let bytes = found.flatten();
            page.size
                .replace(bytes.map_or_else(String::new, |bytes| size(&view.lang(), bytes)));
            if let Some(window) = view.window() {
                page.fill(view, &window);
            }
        };
        view.ask(self, move |_| on_disk(&path), show);
    }

    fn leave_questions(&self, view: &View) {
        let lasting = &view.settings_screen;
        leave_questions(&mut lasting.questions.borrow_mut(), lasting.counting.get());
    }

    fn pick(&self, view: &View, window: &MainWindow, section: &str) {
        // Of a setting that nobody knows there is none, and then the page stays.
        if !section.is_empty() {
            view.settings_screen.section.replace(section.into());
        }
        self.pause.stop();
        self.typed.take();
        self.hits.take();
        window.set_query("".into());
        self.leave_questions(view);
        self.fill(view, window);
    }

    fn search(&self, view: &View, window: &MainWindow, typed: &str) {
        self.typed.replace(typed.into());
        self.leave_questions(view);
        self.hits.replace(match typed {
            "" => Vec::new(),
            typed => settings_view::search(&self.sections(view), typed),
        });
        self.fill(view, window);
    }

    /// `false` when it was refused or has become a question.
    fn change(&self, view: &Rc<View>, window: &MainWindow, id: &str, new: New) -> bool {
        let (settings, lang) = (view.settings(), view.lang());
        let mut questions = view.settings_screen.questions.borrow_mut();
        let changed = change_or_ask(&settings, &mut questions, id, new.clone(), &lang);
        drop(questions);
        let changed = changed.and_then(|changed| match changed {
            Some(changed) => match stops_recording(view, id, &new, &changed) {
                Some(why) => Err(why),
                None => Ok(Some(changed)),
            },
            None => Ok(None),
        });
        let taken = matches!(changed, Ok(Some(_)));
        match changed {
            Ok(Some(changed)) => {
                if let Some(own) = own_separator(&settings) {
                    view.settings_screen.separator.replace(own.into());
                }
                view.change_settings(changed);
            }
            Ok(None) => {
                let lasting = &view.settings_screen;
                if !lasting.counting.get() {
                    let view = Rc::downgrade(view);
                    lasting.waits.start(TimerMode::SingleShot, COUNTS, move || {
                        if let Some(view) = view.upgrade() {
                            refresh(&view);
                        }
                    });
                }
                count(view);
            }
            Err(why) => {
                window
                    .global::<crate::Settings>()
                    .set_refusal(why.as_str().into());
            }
        }
        self.fill(view, window);
        taken
    }

    fn switch(&self, view: &Rc<View>, window: &MainWindow, id: &str, on: bool) {
        let was = view.settings().autostart;
        self.change(view, window, id, New::Switch(on));
        if id != "autostart" {
            return;
        }
        if was == on {
            // The switch showed what the system does, and that is not what the settings say.
            view.switch_login_entry(on);
        }
        let held = view.held.borrow();
        // The system can keep the new entry switched off.
        if on
            && held
                .login
                .as_ref()
                .is_some_and(|login| login.failed.is_none())
        {
            view.look_at_login_entry();
        }
    }

    fn answer(&self, view: &Rc<View>, window: &MainWindow, id: &str, part: &str, delete: bool) {
        let (settings, lang) = (view.settings(), view.lang());
        let mut questions = view.settings_screen.questions.borrow_mut();
        let changed = settings_view::answer(&settings, &mut questions, id, part, delete, &lang);
        drop(questions);
        match changed {
            Some(changed) => drop(view.change_settings(changed)),
            None => count(view),
        }
        self.fill(view, window);
    }

    fn follow_notice(&self, view: &Rc<View>) {
        match self.notice(view).map(|notice| notice.leads) {
            Some(Leads::Setting(id)) => view.go(Screen::Settings, id),
            Some(Leads::Status) => view.go_and_back(Screen::Status, "", ""),
            Some(Leads::Nowhere) | None => {}
        }
    }

    fn connect(self: &Rc<Self>, view: &Rc<View>, window: &MainWindow) {
        let screen = window.global::<crate::Settings>();
        macro_rules! on {
            ($callback:ident, |$page:ident, $view:ident, $window:ident $(, $arg:ident)*| $does:expr) => {{
                let (page, view) = (Rc::downgrade(self), Rc::downgrade(view));
                let window = window.as_weak();
                screen.$callback(move |$($arg),*| {
                    let open = (page.upgrade(), view.upgrade(), window.upgrade());
                    let (Some($page), Some($view), Some($window)) = open else {
                        return Default::default();
                    };
                    $does
                });
            }};
        }
        on!(on_picked, |page, view, window, section| page
            .pick(&view, &window, &section));
        on!(on_switched, |page, view, window, id, on| page
            .switch(&view, &window, &id, on));
        on!(on_numbered, |page, view, window, id, part, value| {
            page.change(
                &view,
                &window,
                &id,
                part_of(&part, New::Number(value.into())),
            )
        });
        on!(on_answered, |page, view, window, id, part, delete| {
            page.answer(&view, &window, &id, &part, delete)
        });
        on!(on_chosen, |page, view, window, id, part, name| {
            page.change(&view, &window, &id, part_of(&part, New::Text(name.into())));
        });
        on!(on_written, |page, view, window, id, part, text| {
            page.change(&view, &window, &id, part_of(&part, New::Text(text.into())))
        });
        on!(on_added, |page, view, window, id, text| {
            page.change(&view, &window, &id, New::Added(text.into()))
        });
        on!(on_rewritten, |page, view, window, id, index, was, text| {
            let (at, was, text) = (index as usize, was.into(), text.into());
            page.change(&view, &window, &id, New::Edited { at, was, text })
        });
        on!(on_removed, |page, view, window, id, index, was| {
            let (at, was) = (index as usize, was.into());
            page.change(&view, &window, &id, New::Removed { at, was });
        });
        on!(on_opened, |_page, view, _window, id, screen| {
            let to = match screen.as_str() {
                "rules" => Screen::Rules,
                "chains" => Screen::Text,
                "groups" => Screen::Groups,
                "scripts" => Screen::Scripts,
                "encryption" => Screen::Unlock,
                "machines" => Screen::Sync,
                // The recorder is there too.
                _ => Screen::Keys,
            };
            view.go_and_back(to, &id, &id);
        });
        on!(on_run, |_page, view, _window, id| {
            view.run_on(&id, &Here::default());
        });
        on!(on_noticed, |page, view, _window| page.follow_notice(&view));
        on!(on_moved, |_page, view, _window| view.keys_changed());
    }
}

impl Page for Settings {
    fn head(&self, lang: &Lang) -> Head {
        Head::Search(lang.say("screens.settings", &[]))
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, _: &str) {
        self.connect(view, window);
        let screen = window.global::<crate::Settings>();
        screen.set_rows(self.rows.clone().into());
        screen.set_sections(self.left.clone().into());
        self.compile(view);
        self.measure(view);
        forget_counts(&mut view.settings_screen.questions.borrow_mut());
        count(view);
        self.fill(view, window);
    }

    fn leave(&self, view: &Rc<View>, window: &MainWindow) {
        self.pause.stop();
        self.leave_questions(view);
        self.rows.clear();
        self.left.clear();
        let screen = window.global::<crate::Settings>();
        screen.set_rows(ModelRc::default());
        screen.set_sections(ModelRc::default());
        screen.set_typed("".into());
        screen.set_refusal("".into());
        screen.set_notice(SettingsNotice::default());
    }

    fn keys(&self, view: &View, window: &MainWindow) -> Vec<KeyHint> {
        let screen = window.global::<crate::Settings>();
        let (focused, lang) = (screen.get_focused(), view.lang());
        let hint = |key: &str, does: &str| KeyHint {
            key: key.into(),
            action: lang.say(&format!("settings.key.{does}"), &[]).into(),
            ..KeyHint::default()
        };
        let enter = |does| hint(&readable("Enter"), does);
        let entries = || {
            let row = self.rows.iter().find(|row| row.line.id == focused.id);
            row.map_or(0, |row| row.line.entries.row_count())
        };
        let mut hints = match focused.kind {
            SettingKind::Sections => vec![hint("\u{2191}\u{2193}", "section")],
            SettingKind::Switch => vec![hint(&readable("Space"), "switch")],
            SettingKind::Number => vec![hint("\u{2191}\u{2193}", "step"), enter("take")],
            SettingKind::Choice => vec![hint("\u{2190}\u{2192}", "choose")],
            SettingKind::Text => vec![enter("take")],
            SettingKind::List if screen.get_entry() as usize >= entries() => vec![enter("add")],
            SettingKind::List => vec![enter("change"), hint(&readable("Delete"), "remove")],
            SettingKind::Link | SettingKind::Key | SettingKind::Notice => vec![enter("open")],
            SettingKind::Button => vec![enter("run")],
            SettingKind::Answer => vec![hint("\u{2190}\u{2192}", "choose"), enter("take")],
            SettingKind::Nothing | SettingKind::Table => Vec::new(),
        };
        hints.push(hint("Tab", "next"));
        if focused.open {
            hints.push(hint(&readable("Escape"), "keep"));
        }
        hints
    }

    fn typed(&self, view: &Rc<View>, window: &MainWindow, text: &str) {
        let (view, window) = (Rc::downgrade(view), window.as_weak());
        let text = text.to_string();
        self.pause.start(TimerMode::SingleShot, PAUSE, move || {
            let Some((view, window)) = view.upgrade().zip(window.upgrade()) else {
                return;
            };
            if let Some(page) = view.find_page::<Settings>(|_| true) {
                page.search(&view, &window, &text);
            }
        });
    }

    fn follow(&self, view: &Rc<View>, window: &MainWindow, news: News) {
        match news {
            News::Settings => {
                self.compile(view);
                let hint = view.lang().say("screens.settings", &[]);
                window.global::<Frame>().set_hint(hint.into());
                count(view);
            }
            // Clips grow older without any news.
            News::Clips | News::Front => {
                forget_counts(&mut view.settings_screen.questions.borrow_mut());
                count(view);
                self.measure(view);
            }
            News::Hotkeys => {}
        }
        self.fill(view, window);
    }
}

/// Why an entry that was just typed is not taken: with it, nothing would be recorded.
fn stops_recording(view: &View, id: &str, new: &New, changed: &stored::Settings) -> Option<String> {
    if !matches!(new, New::Added(_) | New::Edited { .. }) {
        return None;
    }
    let mut loaded = view.loaded.borrow_mut();
    let before = mem::replace(&mut loaded.settings, changed.clone());
    let problems = compile(&loaded, &view.lang()).problems;
    loaded.settings = before;
    entry_problem(&problems, id, new, changed)
}

/// What is not as the settings say.
fn faults(view: &View) -> Vec<Fault> {
    let (lang, held) = (view.lang(), view.held.borrow());
    let health = view.health.borrow();
    let hotkeys = health.status().hotkeys.iter().filter_map(|problem| {
        let Problem::Hotkey(fault) = problem else {
            return None;
        };
        Some(Fault {
            id: help::entry(&fault.command)?.id,
            on: None,
            sentence: format!("{} {}", problem.sentence(&lang), problem.todo(&lang)),
        })
    });
    let mut faults: Vec<Fault> = hotkeys.collect();
    let settings = &view.loaded.borrow().settings;
    if settings.win_v && health.status().win_v_waits {
        faults.push(Fault {
            id: "win-v",
            on: None,
            sentence: lang.say("note.win-v-waits", &[]),
        });
    }
    if let Some(login) = &held.login {
        let note = login.note.filter(|_| !login.shows_on).unwrap_or_default();
        faults.push(Fault {
            id: "autostart",
            on: Some(login.shows_on),
            sentence: match &login.failed {
                Some((what, why)) => {
                    let said = format!("{what} {}", sentence(why));
                    lang.english(&said).into()
                }
                None => lang.english(note).into(),
            },
        });
    }
    #[cfg(windows)]
    if settings.elevated_mode {
        use crate::startup::elevation;
        use hoardling_sys::windows::elevate::can_elevate;
        let note = elevation(true, elevated(), false, can_elevate(), false).note();
        faults.extend(note.map(|note| Fault {
            id: "elevated-mode",
            on: None,
            sentence: lang.english(note).into(),
        }));
    }
    faults
}

/// With what SQLite has not moved into the file yet.
pub(crate) fn on_disk(history: &Path) -> Option<u64> {
    let mut log = history.as_os_str().to_owned();
    log.push("-wal");
    let log = fs::metadata(log).map_or(0, |log| log.len());
    Some(fs::metadata(history).ok()?.len() + log)
}

fn text_model(texts: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    let texts: Vec<SharedString> = texts.into_iter().map(SharedString::from).collect();
    ModelRc::new(VecModel::from(texts))
}

fn number_line(number: &Number) -> SettingLine {
    let asks = number.asks.as_ref();
    SettingLine {
        kind: SettingKind::Number,
        value: number.value as i32,
        minimum: number.min as i32,
        maximum: number.max as i32,
        no_limit: number.none.as_deref().unwrap_or_default().into(),
        unit: number.unit.as_str().into(),
        limits: number.refusal.as_str().into(),
        question: asks.map(|a| a.question.as_str()).unwrap_or_default().into(),
        delete: asks.map(|a| a.delete.as_str()).unwrap_or_default().into(),
        keep: asks.map(|a| a.keep.as_str()).unwrap_or_default().into(),
        ..SettingLine::default()
    }
}

fn choice_line(choices: &[Named], chosen: usize) -> SettingLine {
    SettingLine {
        kind: SettingKind::Choice,
        names: text_model(choices.iter().map(|c| c.name.to_string())),
        options: text_model(choices.iter().map(|c| c.label.clone())),
        chosen: chosen as i32,
        ..SettingLine::default()
    }
}

fn text_line(kind: SettingKind, text: &str) -> SettingLine {
    SettingLine {
        kind,
        text: text.into(),
        ..SettingLine::default()
    }
}

fn widget_line(widget: &Widget) -> SettingLine {
    match widget {
        Widget::Switch(on) => SettingLine {
            kind: SettingKind::Switch,
            on: *on,
            ..SettingLine::default()
        },
        Widget::Number(number) => number_line(number),
        Widget::Choice { choices, chosen } => choice_line(choices, *chosen),
        Widget::Text { text, hint } => SettingLine {
            hint: hint.as_str().into(),
            ..text_line(SettingKind::Text, text)
        },
        Widget::List { entries, add } => SettingLine {
            kind: SettingKind::List,
            entries: text_model(entries.iter().cloned()),
            add: add.as_str().into(),
            ..SettingLine::default()
        },
        Widget::Table => text_line(SettingKind::Table, ""),
        Widget::Key { keys, none } => SettingLine {
            screen: "recorder".into(),
            hint: none.as_str().into(),
            ..text_line(SettingKind::Key, keys)
        },
        Widget::Screen { id, state } => SettingLine {
            screen: (*id).into(),
            ..text_line(SettingKind::Link, state)
        },
        Widget::Button { state } => text_line(SettingKind::Button, state),
    }
}

fn field_line(id: &str, field: &Field) -> SettingLine {
    let line = match &field.part {
        Part::Number(number) => number_line(number),
        Part::Choice { choices, chosen } => choice_line(choices, *chosen),
        Part::Text { text, hint } => SettingLine {
            hint: hint.as_str().into(),
            ..text_line(SettingKind::Text, text)
        },
    };
    SettingLine {
        id: id.into(),
        part: field.name.as_str().into(),
        help: Help {
            label: field.label.as_str().into(),
            description: field.text.as_str().into(),
            ..Help::default()
        },
        whole: field.text.as_str().into(),
        ..line
    }
}

fn row(heading: &str, note: &str, item: &Item) -> SettingRow {
    let id = item.entry.id;
    let parts: Vec<SettingLine> = item.fields.iter().map(|f| field_line(id, f)).collect();
    SettingRow {
        heading: heading.into(),
        note: note.into(),
        line: SettingLine {
            id: id.into(),
            help: Help {
                label: item.label.as_str().into(),
                description: item.shown.as_str().into(),
                cost: item.cost.as_deref().unwrap_or_default().into(),
            },
            whole: item.text.as_str().into(),
            held: item.held.as_deref().unwrap_or_default().into(),
            problem: item.problem.as_deref().unwrap_or_default().into(),
            locked: item.locked,
            ..widget_line(&item.widget)
        },
        parts: ModelRc::new(VecModel::from(parts)),
        joined: item.joined,
    }
}

/// The rows of one section, or the hits of a search with the place of each group.
fn rows(shown: &[Section], searching: bool, lang: &Lang) -> Vec<SettingRow> {
    let mut rows = Vec::new();
    for section in shown {
        for group in &section.groups {
            let mut heading = match searching {
                true => place(section, group, lang),
                false => group.label.clone(),
            };
            let mut note = group.note.clone().unwrap_or_default();
            for item in &group.items {
                rows.push(row(&heading, &note, item));
                heading.clear();
                note.clear();
            }
        }
    }
    rows
}

/// The list on the left. In a search the arrow keys pass over the sections without a hit.
fn left(all: &[Section], hits: &[Section], searching: bool) -> Vec<SettingsSection> {
    let found = |section: &Section| hits.iter().any(|s| s.id == section.id);
    let stops = |section: &&Section| !searching || found(section);
    let id = |section: Option<&Section>| section.map(|s| s.id).unwrap_or_default().into();
    let row = |(at, section): (usize, &Section)| SettingsSection {
        id: section.id.into(),
        label: section.label.as_str().into(),
        found: searching && found(section),
        up: id(all[..at].iter().rev().find(stops)),
        down: id(all[at + 1..].iter().find(stops)),
    };
    all.iter().enumerate().map(row).collect()
}

/// Changes what differs and leaves everything else as it is, so that no control is built anew.
fn update<T: Clone + PartialEq + 'static>(
    model: &VecModel<T>,
    new: Vec<T>,
    same: impl Fn(&T, &T) -> bool,
    keep: impl Fn(&T, &mut T),
) {
    let count = model.row_count();
    let as_before = count == new.len() && model.iter().zip(&new).all(|(old, new)| same(&old, new));
    if !as_before {
        model.set_vec(new);
        return;
    }
    for (at, mut new) in new.into_iter().enumerate() {
        let Some(old) = model.row_data(at) else {
            return;
        };
        keep(&old, &mut new);
        if old != new {
            model.set_row_data(at, new);
        }
    }
}

fn update_rows(model: &VecModel<SettingRow>, new: Vec<SettingRow>) {
    let same = |old: &SettingRow, new: &SettingRow| old.line.id == new.line.id;
    update(model, new, same, |old, new| {
        let parts = old.parts.as_any().downcast_ref::<VecModel<SettingLine>>();
        if let Some(parts) = parts {
            let same = |old: &SettingLine, new: &SettingLine| old.part == new.part;
            update(parts, new.parts.iter().collect(), same, keep_texts);
            new.parts = old.parts.clone();
        }
        keep_texts(&old.line, &mut new.line);
    });
}

fn keep_texts(old: &SettingLine, new: &mut SettingLine) {
    for (old, new) in [
        (&old.names, &mut new.names),
        (&old.options, &mut new.options),
        (&old.entries, &mut new.entries),
    ] {
        if old.iter().eq(new.iter()) {
            *new = old.clone();
        }
    }
}
