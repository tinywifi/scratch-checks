//! The screen with every key, and its recorder.

use super::{Head, News, Page};
use crate::help::{self, Area, Control};
use crate::hotkeys::{self, Hotkeys, Press, Problem, Refusal, Slot, Target};
use crate::keymap::{self, Keymap, readable};
use crate::keys::Stroke;
use crate::lang::Lang;
use crate::settings::Settings;
use crate::settings_view::hotkey_warning;
use crate::view::{Owner, View};
use crate::{Frame, Help, KeyHint, KeyList, KeyRow, KeyWords, MainWindow};
use hoardling_core::ClipId;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

/// These have a row whether they have a hotkey or not.
const COMMANDS: [&str; 8] = [
    "pause",
    "skip-next",
    "buffer-copy:1",
    "buffer-copy:2",
    "buffer-copy:3",
    "buffer-paste:1",
    "buffer-paste:2",
    "buffer-paste:3",
];

/// What the rows are made of.
struct Listing<'a> {
    lang: &'a Lang,
    settings: &'a Settings,
    table: &'a Hotkeys,
    problems: Vec<Problem>,
    own: Vec<Owner>,
    notes: &'a BTreeMap<String, String>,
}

impl Listing<'_> {
    fn command_help(&self, id: &str) -> Help {
        let command = id.split(':').next().unwrap_or(id);
        let description = help::entry(command).map(|entry| self.lang.text(entry));
        Help {
            label: hotkeys::command_name(id, self.lang)
                .unwrap_or_else(|| id.into())
                .into(),
            description: description.unwrap_or_default().into(),
            cost: "".into(),
        }
    }

    fn global_row(&self, target: &Target, help: Help) -> KeyRow {
        let id = row_id(&Slot::Hotkey(target.clone()));
        let keys = self.table.keys(target);
        let shown = keys.map(|keys| keys_name(&id, keys, self.lang));
        let problem = self.problems.iter().find(|p| p.target == *target);
        // A warning comes from the key itself, so it is still there after any change.
        let warning = keys.and_then(|keys| keymap::global_hotkey(keys).ok()?.warning);
        let said = self.notes.get(&id).filter(|_| keys.is_none());
        let title = |target: &Target| title_in(&self.own, target);
        let note = match (problem, said, warning) {
            (Some(problem), ..) => problem.why.sentence_with(self.lang, &title),
            (None, Some(said), _) => said.clone(),
            (None, None, Some(warning)) => hotkey_warning(warning, self.lang),
            (None, None, None) => String::new(),
        };
        // Also after the screen was left, when the note of the change is gone.
        let note = if *target == Target::Window && keys.is_none() && said.is_none() {
            let other = window_other(self.lang);
            format!("{note} {other}").trim_start().to_owned()
        } else {
            note
        };
        let standard = Settings::default().hotkey;
        KeyRow {
            id: id.into(),
            help,
            key: shown.unwrap_or_default().into(),
            changed: *target == Target::Window && keys != Some(standard.as_str()),
            note: note.into(),
            broken: problem.is_some(),
            ..KeyRow::default()
        }
    }

    /// Why the key of a window command does nothing, if a hotkey or another command has it.
    fn used_here(&self, id: &str, chord: &str) -> Option<String> {
        let title = |target: &Target| title_in(&self.own, target);
        let keys = &self.settings.keys;
        let other = keys.command(chord).filter(|other| *other != id);
        let holder = self.table.holder(chord).cloned();
        let holder = holder.or_else(|| Some(Target::Command(other?.into())))?;
        let holder = hotkeys::holder_name(&holder, self.lang, &title);
        let keys = keys_name("window/", chord, self.lang);
        let values = [("keys", keys.as_str()), ("holder", &holder)];
        Some(self.lang.say("keys.used-here", &values))
    }

    fn window_row(&self, id: &str) -> KeyRow {
        let chord = self.settings.keys.chord(id);
        let row_id = row_id(&Slot::Window(id.into()));
        let is_bare = chord.is_empty();
        let used = (!is_bare).then(|| self.used_here(id, chord)).flatten();
        let said = self.notes.get(&row_id).filter(|_| is_bare);
        // Keys that `bind` would not take are not in the map, so this needs no look at them.
        let warned =
            keymap::window_warning(id, chord).map(|warning| hotkey_warning(warning, self.lang));
        let shown = (!is_bare).then(|| keys_name(&row_id, chord, self.lang));
        KeyRow {
            broken: used.is_some(),
            note: used
                .or_else(|| said.cloned())
                .or(warned)
                .unwrap_or_default()
                .into(),
            id: row_id.into(),
            help: self.command_help(id),
            key: shown.unwrap_or_default().into(),
            changed: chord != Keymap::default().chord(id),
            ..KeyRow::default()
        }
    }

    /// Every row that has or can have a key, narrowed by what was typed.
    fn rows(&self, typed: &str) -> Vec<KeyRow> {
        let named = |key: &str, values: &[(&str, &str)]| Help {
            label: self.lang.say(key, values).into(),
            ..Help::default()
        };
        let mut everywhere = vec![self.global_row(&Target::Window, named("keys.window", &[]))];
        let mut commands = COMMANDS.map(str::to_string).to_vec();
        for hotkey in &self.settings.command_hotkeys {
            if !commands.contains(&hotkey.command) {
                commands.push(hotkey.command.clone());
            }
        }
        commands.retain(|id| !help::is_later(id));
        for id in &commands {
            let target = Target::Command(id.clone());
            everywhere.push(self.global_row(&target, self.command_help(id)));
        }
        let own = self.own.iter().map(|owner| {
            let (key, name, nameless) = match owner.target {
                Target::Group(_) => ("keys.group", "name", "keys.holder.group"),
                _ => ("keys.clip", "title", "keys.holder.clip"),
            };
            let help = if owner.title.is_empty() {
                named(key, &[(name, &self.lang.say(nameless, &[]))])
            } else {
                named(key, &[(name, &owner.title)])
            };
            self.global_row(&owner.target, help)
        });
        let own: Vec<KeyRow> = own.collect();
        let listed = help::offered().filter(|entry| {
            entry.control == Control::None
                && entry.area != Area::CommandLine
                && !entry.id.starts_with("buffer-")
        });
        let window = listed.clone().map(|entry| self.window_row(entry.id));
        let more = listed
            // These move about in the list of clips, or in what is typed there.
            .filter(|entry| !matches!(entry.area, Area::Moving | Area::Finding))
            .filter(|entry| !commands.iter().any(|id| id == entry.id))
            .map(|entry| {
                let target = Target::Command(entry.id.into());
                self.global_row(&target, self.command_help(entry.id))
            });

        let typed = typed.to_lowercase();
        let fits = |row: &KeyRow| {
            row.help.label.to_lowercase().contains(&typed)
                || row.key.to_lowercase().contains(&typed)
                // What it says of the key it lost must not leave with it.
                || row.id == "global/window" && row.key.is_empty()
        };
        let mut rows = Vec::new();
        for (heading, section) in [
            ("keys.everywhere", everywhere),
            ("keys.clips", own),
            ("keys.in-window", window.collect()),
            ("keys.more", more.collect()),
        ] {
            let at = rows.len();
            let area = SharedString::from(self.lang.say(heading, &[]));
            rows.extend(section.into_iter().filter(|row| fits(row)).map(|mut row| {
                row.area = area.clone();
                row
            }));
            if let Some(first) = rows.get_mut(at) {
                first.section = area;
            }
        }
        rows
    }
}

/// The title of a clip or the name of a group.
fn title_in(own: &[Owner], target: &Target) -> Option<String> {
    let owner = own.iter().find(|owner| owner.target == *target)?;
    (!owner.title.is_empty()).then(|| owner.title.clone())
}

/// What a person reads for the keys of a row, or for those that are held in its recorder.
fn keys_name(row: &str, keys: &str, lang: &Lang) -> String {
    let name = if row.starts_with("window/") {
        hotkeys::name(keys, hotkeys::printed_in_window)
    } else {
        hotkeys::name(keys, hotkeys::printed)
    };
    hotkeys::localized(&name, lang)
}

/// The other ways to open the window.
fn window_other(lang: &Lang) -> String {
    let key = if cfg!(target_os = "macos") {
        "keys.window-other-mac"
    } else {
        "keys.window-other"
    };
    lang.say(key, &[])
}

fn row_id(slot: &Slot) -> String {
    match slot {
        Slot::Window(id) => format!("window/{id}"),
        Slot::Hotkey(Target::Window) => "global/window".into(),
        Slot::Hotkey(Target::Command(id)) => format!("global/command/{id}"),
        Slot::Hotkey(Target::Clip(id)) => format!("global/clip/{}", id.0),
        Slot::Hotkey(Target::Group(id)) => format!("global/group/{id}"),
    }
}

fn slot_of(row: &str) -> Slot {
    let Some(rest) = row.strip_prefix("global/") else {
        return Slot::Window(row.strip_prefix("window/").unwrap_or(row).into());
    };
    let (kind, id) = rest.split_once('/').unwrap_or((rest, ""));
    let number = id.parse().unwrap_or_default();
    Slot::Hotkey(match kind {
        "command" => Target::Command(id.into()),
        "clip" => Target::Clip(ClipId(number)),
        "group" => Target::Group(number),
        _ => Target::Window,
    })
}

/// The row that another part of the app means: a setting, a command, or what the status calls a hotkey.
fn row_for(rows: &[KeyRow], at: &str) -> Option<usize> {
    let first = |start: &str| rows.iter().position(|row| row.id.starts_with(start));
    let row = |id: String| rows.iter().position(|row| row.id == id);
    match (at, at.split_once(' ')) {
        ("", _) => None,
        ("hotkey", _) => row("global/window".into()),
        ("keys", _) => first("window/"),
        ("command-hotkeys", _) => first("global/command/"),
        (_, Some((kind, id))) => row(format!("global/{kind}/{id}")),
        _ => row(format!("global/command/{at}")),
    }
}

/// How the recorder of a row works.
fn how(id: &str, lang: &Lang) -> String {
    let message = lang.say("keys.how", &[]);
    if !id.starts_with("global/") {
        return message;
    }
    let both = if cfg!(target_os = "macos") {
        "keys.both-sides-mac"
    } else {
        "keys.both-sides"
    };
    format!("{message} {}", lang.say(both, &[]))
}

fn say_refused(list: &KeyList<'_>, sentence: &str) {
    list.set_replaceable(false);
    list.set_message(sentence.into());
    list.set_refused(true);
}

/// The standard key of a row, empty if it has none.
fn standard(slot: &Slot) -> String {
    match slot {
        Slot::Hotkey(Target::Window) => Settings::default().hotkey,
        Slot::Hotkey(_) => String::new(),
        Slot::Window(id) => Keymap::default().chord(id).to_string(),
    }
}

/// The press that is held.
struct Held {
    code: String,
    chord: String,
    /// It may take the keys from another row.
    replace: bool,
}

#[derive(Default)]
pub struct Keys {
    rows: Rc<VecModel<KeyRow>>,
    /// The clip or group that the screen was opened for, and those that lost their hotkey here. They have
    /// a row although they have no hotkey.
    bare: RefCell<Vec<Owner>>,
    held: RefCell<Option<Held>>,
    /// The keys that another row has, and that were offered to be taken over.
    offered: RefCell<Option<String>>,
    /// What a row has to say since a change, by its id.
    notes: RefCell<BTreeMap<String, String>>,
    /// AltGr is down.
    altgr: Cell<bool>,
    /// The Esc that closed the recorder is still down. It must not leave the screen too.
    escaped: Cell<bool>,
    /// What the words of the screen are in.
    lang: RefCell<Option<Arc<Lang>>>,
}

impl Keys {
    /// The screen with the recorder open for this clip or group.
    pub(crate) fn of(owner: Owner) -> Keys {
        Keys {
            bare: RefCell::new(vec![owner]),
            ..Keys::default()
        }
    }

    fn own(&self, view: &View) -> Vec<Owner> {
        let mut own = view.owners();
        for bare in &*self.bare.borrow() {
            match own.iter_mut().find(|owner| owner.target == bare.target) {
                // The history has not said it yet.
                Some(owner) if owner.title.is_empty() => owner.title.clone_from(&bare.title),
                Some(_) => {}
                None => own.push(bare.clone()),
            }
        }
        own
    }

    fn listed(&self, view: &View, typed: &str) -> Vec<KeyRow> {
        let (lang, settings, table) = (view.lang(), view.settings(), view.hotkeys());
        let listing = Listing {
            lang: &lang,
            settings: &settings,
            table: &table,
            problems: table.problems(),
            own: self.own(view),
            notes: &self.notes.borrow(),
        };
        listing.rows(typed)
    }

    /// The row of a clip or group stays once its keys are gone, so that it can get others.
    fn keep_row(&self, own: &[Owner], slot: &Slot) {
        let is_it =
            |owner: &&Owner| matches!(slot, Slot::Hotkey(target) if *target == owner.target);
        let Some(owner) = own.iter().find(is_it) else {
            return;
        };
        let mut bare = self.bare.borrow_mut();
        bare.retain(|kept| kept.target != owner.target);
        bare.push(Owner {
            keys: String::new(),
            ..owner.clone()
        });
    }

    /// Sets the key of a row. With `replace` the rows that have it lose it.
    fn take(&self, view: &Rc<View>, id: &str, keys: &str, replace: bool) -> Result<(), Refusal> {
        let own = self.own(view);
        let lost = view.give_key(&slot_of(id), keys, replace)?;
        lost.iter().for_each(|slot| self.keep_row(&own, slot));
        let lang = view.lang();
        let rows = self.listed(view, "");
        let gained = rows.iter().find(|row| row.id == id);
        let command = gained.map_or("", |row| row.help.label.as_str());
        let keys = keys_name(id, keys, &lang);
        let mut notes = self.notes.borrow_mut();
        notes.remove(id);
        for slot in lost {
            let values = [("keys", keys.as_str()), ("command", command)];
            let mut note = lang.say("keys.no-key-since", &values);
            if slot == Slot::Hotkey(Target::Window) {
                note = format!("{note} {}", window_other(&lang));
            }
            notes.insert(row_id(&slot), note);
        }
        Ok(())
    }

    fn remove(&self, view: &Rc<View>, window: &MainWindow, id: &str) {
        let slot = slot_of(id);
        self.keep_row(&self.own(view), &slot);
        self.notes.borrow_mut().remove(id);
        if let Some(problem) = view.take_key(&slot) {
            let why = problem.why.sentence(&view.lang());
            self.notes.borrow_mut().insert(id.into(), why);
        }
        self.refill(view, window);
    }

    /// Goes back to the standard key. If another row has it, the recorder opens with the offer.
    fn reset(&self, view: &Rc<View>, window: &MainWindow, id: &str) {
        let standard = standard(&slot_of(id));
        if standard.is_empty() {
            return self.remove(view, window, id);
        }
        match self.take(view, id, &standard, false) {
            Ok(()) => self.refill(view, window),
            Err(_) => {
                self.start(view, window, id);
                self.set(view, window, standard, false);
            }
        }
    }

    /// Changes the rows in place, so that the focus stays. The marked row keeps its id.
    fn refill(&self, view: &View, window: &MainWindow) {
        let list = window.global::<KeyList>();
        let marked = self.rows.row_data(list.get_current() as usize);
        let recording = list.get_recording();
        // The row that records can be gone: a group deleted elsewhere, a clip that expired.
        let is_there = |id: &SharedString| self.listed(view, "").iter().any(|row| row.id == *id);
        if !recording.is_empty() && !is_there(&recording) {
            self.stop(window);
        }
        let rows = self.listed(view, &list.get_typed());
        let current = marked.and_then(|marked| rows.iter().position(|row| row.id == marked.id));
        self.rows.set_vec(rows);
        list.set_current(current.unwrap_or_default() as i32);
    }

    /// The clips and groups that only this screen knows of can have other numbers in the next history.
    pub(crate) fn forget(&self, view: &View) {
        self.bare.take();
        // They name clips and groups too.
        self.notes.take();
        if let Some(window) = view.window() {
            self.refill(view, &window);
        }
    }

    /// Opens the recorder in a row.
    fn start(&self, view: &View, window: &MainWindow, id: &str) {
        self.held.take();
        self.offered.take();
        self.altgr.set(false);
        let list = window.global::<KeyList>();
        list.set_recording(id.into());
        list.set_replaceable(false);
        list.set_pressed("".into());
        list.set_message(how(id, &view.lang()).into());
        list.set_refused(false);
    }

    fn stop(&self, window: &MainWindow) {
        self.held.take();
        self.offered.take();
        window.global::<KeyList>().set_recording("".into());
    }

    /// A key goes down while the recorder is open. One that was down before only repeats and goes up, so
    /// it is never taken.
    fn press(&self, view: &View, window: &MainWindow, press: Press, repeat: bool) {
        if repeat {
            return;
        }
        let (list, lang) = (window.global::<KeyList>(), view.lang());
        let fresh = list.get_fresh();
        let bare = !press.ctrl && !press.alt && !press.shift && !press.meta;
        if press.code == "Escape" && bare {
            self.escaped.set(true);
            return self.stop(window);
        }
        // A second press of the Enter that opened the recorder is not meant as the key.
        if bare && fresh && matches!(press.code, "Enter" | "NumpadEnter") {
            return;
        }
        // AltGr comes without Ctrl and Alt, as a key of its own.
        if press.code == "AltRight" && !press.ctrl && !press.alt {
            self.altgr.set(true);
        }
        let id = list.get_recording();
        let recorded = match id.strip_prefix("window/") {
            Some(command) => hotkeys::record_window(command, press),
            None => hotkeys::record(press),
        };
        // Only modifiers are down. A key that is held stays held, in whatever order they are let go.
        let Some(recorded) = recorded else {
            if self.held.borrow().is_none() {
                let held = [
                    (press.ctrl, "Ctrl"),
                    (press.alt, "Alt"),
                    (press.shift, "Shift"),
                    (press.meta, "Cmd"),
                ];
                let held: Vec<_> = held.iter().filter(|h| h.0).map(|h| h.1).collect();
                list.set_pressed(keys_name(&id, &held.join("+"), &lang).into());
            }
            return;
        };
        self.held.take();
        let again = match &recorded {
            Ok(recorded) => self.offered.borrow().as_ref() == Some(&recorded.chord),
            Err(_) => false,
        };
        // The second half of a double press answers an offer that nobody has read.
        if again && fresh {
            return;
        }
        self.offered.take();
        list.set_replaceable(false);
        list.set_refused(false);
        list.set_message(how(&id, &lang).into());
        match recorded {
            Ok(recorded) => {
                list.set_pressed(keys_name(&id, &recorded.chord, &lang).into());
                if let Some(warning) = recorded.warning {
                    list.set_message(hotkey_warning(warning, &lang).into());
                }
                self.held.replace(Some(Held {
                    code: press.code.into(),
                    chord: recorded.chord,
                    replace: again,
                }));
            }
            Err(why) => {
                list.set_pressed("".into());
                let why = match why {
                    _ if self.altgr.get() && bare => lang.say("keys.refused.altgr", &[]),
                    why => why.sentence(&lang),
                };
                say_refused(&list, &why);
            }
        }
    }

    /// A key goes up while the recorder is open. Only the one that is held finishes the recording.
    fn release(&self, view: &Rc<View>, window: &MainWindow, code: &str) {
        if code == "AltRight" {
            self.altgr.set(false);
        }
        let held = self.held.borrow_mut().take_if(|held| held.code == code);
        if let Some(held) = held {
            self.set(view, window, held.chord, held.replace);
        }
    }

    fn set(&self, view: &Rc<View>, window: &MainWindow, chord: String, replace: bool) {
        let list = window.global::<KeyList>();
        match self.take(view, &list.get_recording(), &chord, replace) {
            Ok(()) => self.stop(window),
            Err(why) => {
                let (lang, own) = (view.lang(), self.own(view));
                let offer = why.offer(&lang, &|target| title_in(&own, target));
                let is_offer = offer.is_some();
                say_refused(&list, &offer.unwrap_or_else(|| why.sentence(&lang)));
                list.set_replaceable(is_offer);
                self.offered.replace(is_offer.then_some(chord));
            }
        }
        // A refused move can leave another row without its key.
        self.refill(view, window);
    }

    /// `true` when the language is another one now.
    fn set_words(&self, view: &View, window: &MainWindow) -> bool {
        let lang = view.lang();
        let old = self.lang.replace(Some(lang.clone()));
        if old.is_some_and(|old| Arc::ptr_eq(&old, &lang)) {
            return false;
        }
        let say = |key: &str| SharedString::from(lang.say(key, &[]));
        window.global::<KeyList>().set_words(KeyWords {
            list: say("keys.list"),
            press: say("keys.press"),
            remove: say("keys.remove"),
            standard: say("keys.standard"),
            cancel: say("keys.cancel"),
            replace: say("keys.replace"),
            none: say("keys.none"),
            empty: say("keys.empty"),
        });
        true
    }

    fn connect(self: &Rc<Self>, view: &Rc<View>, window: &MainWindow) {
        let list = window.global::<KeyList>();
        let (page, view) = (Rc::downgrade(self), Rc::downgrade(view));
        let with = move |does: &dyn Fn(&Keys, &Rc<View>, &MainWindow)| {
            let (Some(page), Some(view)) = (page.upgrade(), view.upgrade()) else {
                return;
            };
            if let Some(window) = view.window() {
                does(&page, &view, &window);
                view.keys_changed();
            }
        };
        let on = with.clone();
        list.on_marked_changed(move || on(&|_, _, _| ()));
        let on = with.clone();
        list.on_search(move |_| on(&|page, view, window| page.refill(view, window)));
        let on = with.clone();
        list.on_record(move |id| on(&|page, view, window| page.start(view, window, &id)));
        let on = with.clone();
        list.on_cancel(move || on(&|page, _, window| page.stop(window)));
        let on = with.clone();
        list.on_remove(move |id, _| on(&|page, view, window| page.remove(view, window, &id)));
        let on = with.clone();
        list.on_reset(move |id| on(&|page, view, window| page.reset(view, window, &id)));
        list.on_replace(move || {
            with(&|page, view, window| {
                let offered = page.offered.borrow().clone();
                if let Some(chord) = offered {
                    page.set(view, window, chord, true);
                }
            });
        });
    }
}

impl Page for Keys {
    fn head(&self, lang: &Lang) -> Head {
        Head::Search(lang.say("screens.keys", &[]))
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, at: &str) {
        self.connect(view, window);
        self.set_words(view, window);
        self.stop(window);
        let list = window.global::<KeyList>();
        list.set_typed("".into());
        let rows = self.listed(view, "");
        let owner = self.bare.borrow().first().map(|o| o.target.clone());
        let asked = owner.map(|target| row_id(&Slot::Hotkey(target)));
        let marked = match &asked {
            Some(id) => rows.iter().position(|row| row.id == *id),
            None => row_for(&rows, at),
        };
        list.set_current(marked.unwrap_or_default() as i32);
        self.rows.set_vec(rows);
        list.set_rows(self.rows.clone().into());
        if let Some(id) = asked {
            self.start(view, window, &id);
        }
    }

    fn hide(&self, _: &Rc<View>, window: &MainWindow) {
        self.stop(window);
    }

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        self.stop(window);
        self.rows.clear();
        window.global::<KeyList>().set_rows(ModelRc::default());
    }

    fn keys(&self, view: &View, window: &MainWindow) -> Vec<KeyHint> {
        let (list, lang) = (window.global::<KeyList>(), view.lang());
        let hint = |key: &str, does: &str| {
            let does = format!("keys.key.{does}");
            let action = SharedString::from(lang.say(&does, &[]));
            KeyHint {
                id: SharedString::new(),
                key: readable(key).into(),
                action: action.clone(),
                label: action,
                description: lang.say(&format!("{does}-text"), &[]).into(),
            }
        };
        if !list.get_recording().is_empty() {
            return vec![hint("Escape", "keep")];
        }
        // In the search field these belong to what is typed there.
        let acts = !window.get_searching();
        let standard = if cfg!(target_os = "macos") {
            "Cmd+R"
        } else {
            "Ctrl+R"
        };
        let hints = [
            (list.get_can_record(), "Enter", "change"),
            (acts && list.get_can_remove(), "Delete", "remove"),
            (acts && list.get_can_reset(), standard, "standard"),
        ];
        let hints = hints.iter().filter(|(works, ..)| *works);
        hints.map(|(_, key, does)| hint(key, does)).collect()
    }

    fn typed(&self, _: &Rc<View>, window: &MainWindow, text: &str) {
        window.global::<KeyList>().set_typed(text.into());
    }

    /// For the search field. The list goes on with the keyboard.
    fn run(&self, window: &MainWindow, id: &str, held: bool) -> bool {
        let list = window.global::<KeyList>();
        let (current, last) = (list.get_current(), self.rows.row_count() as i32 - 1);
        match id {
            "up" => list.set_current((current - 1).max(0)),
            "down" => list.set_current((current + 1).min(last.max(0))),
            "first" => list.set_current(0),
            "last" => list.set_current(last.max(0)),
            "page-up" | "page-down" => {}
            "paste" if !held && list.get_can_record() && !list.get_fresh() => {
                list.invoke_record(list.get_marked().id);
            }
            _ => return false,
        }
        let frame = window.global::<Frame>();
        frame.set_asks(frame.get_asks() + 1);
        true
    }

    fn record(&self, view: &Rc<View>, window: &MainWindow, stroke: Stroke) -> bool {
        let list = window.global::<KeyList>();
        if list.get_recording().is_empty() {
            return match stroke {
                Stroke::Down { press, repeat } if press.code == "Escape" => {
                    repeat && self.escaped.get()
                }
                Stroke::Up("Escape") => self.escaped.take(),
                _ => false,
            };
        }
        self.escaped.set(false);
        match stroke {
            Stroke::Down { press, repeat } => self.press(view, window, press, repeat),
            Stroke::Up(code) => self.release(view, window, code),
        }
        if list.get_recording().is_empty() {
            view.keys_changed();
        }
        true
    }

    fn follow(&self, view: &Rc<View>, window: &MainWindow, news: News) {
        if !matches!(news, News::Settings | News::Hotkeys) {
            return;
        }
        if self.set_words(view, window) {
            // They are in the old language.
            self.notes.take();
            let hint = view.lang().say("screens.keys", &[]);
            window.global::<Frame>().set_hint(hint.into());
        }
        self.refill(view, window);
    }
}
