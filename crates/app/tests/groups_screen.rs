// The groups screen in the app itself: the real window, worker and store.
#![allow(deprecated)]

mod desk;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use desk::{App, HOTKEY, capture};
use hoardling::commands::Here;
use hoardling::groups_view::Command;
use hoardling::help;
use hoardling::keymap::readable;
use hoardling::screens::News;
use hoardling::screens::groups::Groups as Page;
use hoardling::settings::Settings;
use hoardling::worker::Job;
use hoardling::{
    Clips, Describe, Frame, GroupStep, Groups, LookName, MainWindow, PickRow, Screen, Theme,
};
use hoardling_core::{Added, ClipId, GroupId, Store};
use i_slint_backend_testing::{
    AccessibleLiveness, AccessibleRole, ElementHandle, ElementQuery, mock_elapsed_time,
};
use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, Model, PhysicalSize, PlatformError, Rgb8Pixel,
    SharedString,
};

const BETWEEN: &str = " \u{203a} ";

fn isolated(name: &str) -> String {
    format!("\u{2068}{name}\u{2069}")
}

/// A group to start with. The store gives it this id.
#[derive(Clone)]
struct Group {
    id: i64,
    parent: Option<i64>,
    name: String,
    clips: u64,
}

fn group(id: i64, parent: i64, name: &str, clips: u64) -> Group {
    Group {
        id,
        parent: (parent > 0).then_some(parent),
        name: name.into(),
        clips,
    }
}

fn some_groups() -> Vec<Group> {
    vec![
        group(13, 0, "Addresses", 7),
        group(9, 0, "Recipes", 12),
        group(10, 9, "Weekdays", 6),
        group(8, 0, "Replies", 31),
        group(12, 0, "Trip to Lisbon", 24),
        group(1, 0, "Work", 3),
        group(2, 1, "Clients", 0),
        group(3, 2, "Hofmann & Söhne", 14),
        group(4, 3, "Lease 2027", 9),
        group(5, 4, "Signed", 2),
        group(6, 5, "Attachments", 11),
        group(7, 1, "Invoices", 1204),
        group(11, 0, "משפחה", 9),
    ]
}

/// The command that the screen is opened with.
#[derive(Clone, Copy, PartialEq)]
enum Pick {
    Open,
    NewParent,
    Rename,
    MoveWhich,
    MoveInto(i64),
    Delete,
    MoveClips(u32),
    Active,
}

struct State {
    pick: Pick,
    groups: Vec<Group>,
    /// Shown alone in the list of clips.
    open: Option<i64>,
    collects: Option<i64>,
}

/// What a command can change.
#[derive(Default)]
struct Snapshot {
    groups: Vec<(i64, Option<i64>, String)>,
    clips: HashMap<ClipId, Option<GroupId>>,
    collects: Option<i64>,
    open: Option<i64>,
}

fn clip(store: &mut Store, text: &str) -> ClipId {
    let Added::New(id) = store.add(&capture(text)).unwrap() else {
        panic!("not new: {text}");
    };
    id
}

/// Fills the store. An id that no group asks for goes to one that is deleted at once.
fn seed(store: &mut Store, groups: &[Group]) {
    let last = groups.iter().map(|group| group.id).max().unwrap_or(0);
    for id in 1..=last {
        let Some(group) = groups.iter().find(|group| group.id == id) else {
            let unused = store.add_group(None, "unused").unwrap();
            store.remove_group(unused, false).unwrap();
            continue;
        };
        let made = store
            .add_group(group.parent.map(GroupId), &group.name)
            .unwrap();
        assert_eq!(made, GroupId(id));
        let clips: Vec<_> = (0..group.clips)
            .map(|at| clip(store, &format!("clip {at} of {id}")))
            .collect();
        store.set_group(&clips, Some(made)).unwrap();
    }
}

struct Fixture {
    app: App,
    frame: MainWindow,
    pick: Pick,
    /// The store has not answered yet.
    held: Cell<bool>,
    last: RefCell<Snapshot>,
    /// Counts the clips that were made for a command.
    made: Cell<u32>,
}

impl Fixture {
    fn new() -> Self {
        Self::with(|_| ())
    }

    fn with(set: impl Fn(&mut State)) -> Self {
        Self::on_this_platform("en", set)
    }

    fn on_this_platform(language: &str, set: impl Fn(&mut State)) -> Self {
        let mut state = State {
            pick: Pick::Open,
            groups: some_groups(),
            open: None,
            collects: Some(7),
        };
        set(&mut state);
        let mut store = Store::in_memory().unwrap();
        seed(&mut store, &state.groups);
        let mut settings = Settings {
            language: language.into(),
            // The places and sizes here are those of this look.
            ..desk::sheet()
        };
        for (command, key) in [
            ("rename-group", "F2"),
            ("scroll-up", "F7"),
            ("scroll-down", "F8"),
        ] {
            settings.keys.bind(command, Some(key)).unwrap();
        }
        let mut at = state.collects;
        while let Some(group) = at.and_then(|id| state.groups.iter().find(|g| g.id == id)) {
            settings.active_group.insert(0, group.name.clone());
            at = group.parent;
        }
        let app = App::with(store, settings);
        app.view.on_event(HOTKEY);
        let frame = app.window();
        let fixture = Self {
            app,
            frame,
            pick: state.pick,
            held: Cell::default(),
            last: RefCell::default(),
            made: Cell::default(),
        };
        fixture.send(WindowEvent::WindowActiveChanged(true));
        fixture.resize(720.0, 440.0);
        if let Some(open) = state.open {
            fixture.open_screen(Pick::Open);
            wait(PAUSE);
            fixture.screen().invoke_choose(open.to_string().into());
            fixture.sync();
            wait(PAUSE);
        }
        fixture.open_screen(state.pick);
        // The store lists the groups before the page comes.
        fixture
            .app
            .until("the groups", |app| app.view.shown() == Screen::Groups);
        // Only the list of clips says which group is open, and it is not shown here.
        fixture.last.borrow_mut().open = state.open;
        fixture.last.replace(fixture.snapshot());
        fixture
    }

    /// Asks for the command, as from the list of commands.
    fn open_screen(&self, pick: Pick) {
        let id = match pick {
            Pick::Open => "open-group",
            Pick::NewParent => "new-group",
            Pick::Rename => "rename-group",
            Pick::MoveWhich | Pick::MoveInto(_) => "move-group",
            Pick::Delete => "delete-group",
            Pick::Active => "active-group",
            // More than one clip cannot be marked yet, so these are made for it.
            Pick::MoveClips(count) => {
                let from = self.made.replace(self.made.get() + count);
                let (send, rows) = std::sync::mpsc::channel();
                self.app.view.send(Job::With(Box::new(move |store| {
                    let ids: Vec<_> = (from..from + count)
                        .map(|at| clip(store, &format!("to move {at}")))
                        .collect();
                    let rows = ids.iter().map(|id| store.row(*id).unwrap().unwrap());
                    send.send(rows.collect::<Vec<_>>()).unwrap();
                    Box::new(|_| {})
                })));
                self.sync();
                let page = Page::on(Command::MoveTo, rows.recv().unwrap());
                self.app.view.go_with(Screen::Groups, Rc::new(page));
                self.sync();
                return;
            }
        };
        assert!(self.app.view.run_on(id, &Here::default()), "{id}");
        self.sync();
        if let Pick::MoveInto(moved) = pick {
            wait(PAUSE);
            self.screen().invoke_choose(moved.to_string().into());
            self.sync();
        }
    }

    /// The screen with the same command again, after an answer that closed it.
    fn again(&self) {
        wait(PAUSE);
        self.open_screen(self.pick);
        self.last.replace(self.snapshot());
    }

    /// Lets the store answer all that it was asked, and the window take it in.
    fn sync(&self) {
        if self.held.get() {
            return;
        }
        // Twice, because an answer can ask for more.
        for _ in 0..3 {
            let done = Arc::new(AtomicBool::new(false));
            let tell = done.clone();
            self.app.view.send(Job::With(Box::new(move |_| {
                Box::new(move |_| tell.store(true, Ordering::SeqCst))
            })));
            self.app.until("the store", |_| done.load(Ordering::SeqCst));
        }
        wait(1);
    }

    fn snapshot(&self) -> Snapshot {
        let (send, read) = std::sync::mpsc::channel();
        self.app.view.send(Job::With(Box::new(move |store| {
            let groups = store.groups().unwrap();
            let rows = store.recent(10_000, None).unwrap();
            send.send((groups, rows)).unwrap();
            Box::new(|_| {})
        })));
        self.sync();
        let (groups, rows) = read.recv().unwrap();
        let named: Vec<_> = groups
            .iter()
            .map(|g| (g.id.0, g.parent.map(|p| p.0), g.name.clone()))
            .collect();
        let mut collects = None;
        for name in self.app.view.settings().active_group {
            let found = named.iter().find(|g| g.1 == collects && g.2 == name);
            collects = found.map(|g| g.0);
        }
        // Only the list of clips says which group it shows.
        let mut open = self.last.borrow().open;
        if self.app.view.shown() == Screen::Clips {
            let hint = self.frame.global::<Frame>().get_hint();
            let name = hint.split(['“', '”', '„']).nth(1);
            open = name.map(|name| named.iter().find(|g| g.2 == name).unwrap().0);
        }
        Snapshot {
            groups: named,
            clips: rows.iter().map(|row| (row.id, row.group)).collect(),
            collects,
            open,
        }
    }

    /// What has changed in the history and the settings since the last time it was asked.
    fn calls(&self) -> Vec<String> {
        let now = self.snapshot();
        let last = self.last.replace(Snapshot::default());
        let number = |id: Option<i64>| id.map_or("nowhere".into(), |id| id.to_string());
        let was = |id: i64| last.groups.iter().find(|g| g.0 == id);
        let is = |id: i64| now.groups.iter().find(|g| g.0 == id);
        let mut calls = Vec::new();
        let gone: Vec<_> = last.groups.iter().filter(|g| is(g.0).is_none()).collect();
        for group in &gone {
            if gone.iter().any(|other| Some(other.0) == group.1) {
                continue;
            }
            let went = |g: Option<GroupId>| g.is_some_and(|g| gone.iter().any(|o| o.0 == g.0));
            let held: Vec<_> = last.clips.iter().filter(|(_, g)| went(**g)).collect();
            let with = held.is_empty() || held.iter().any(|(id, _)| !now.clips.contains_key(id));
            calls.push(format!("deleted {}, clips {with}", group.0));
        }
        let mut moved_to: Vec<i64> = now
            .clips
            .iter()
            .filter(|(id, group)| {
                let before = last.clips.get(id);
                before.is_some_and(|before| before != *group) && group.is_some()
            })
            .filter_map(|(_, group)| group.map(|g| g.0))
            .collect();
        moved_to.sort_unstable();
        moved_to.dedup();
        let open = (now.open != last.open).then_some(now.open);
        let collects = (now.collects != last.collects
            && !last.collects.is_some_and(|id| is(id).is_none()))
        .then_some(now.collects);
        for (id, parent, name) in &now.groups {
            match was(*id) {
                None if moved_to.contains(id) => calls.push(format!("clips into new {name}")),
                None if open == Some(Some(*id)) => calls.push(format!("open new {name}")),
                None if collects == Some(Some(*id)) => {
                    calls.push(format!("new clips into new {name}"))
                }
                None => calls.push(format!("made {name} in {:?}", parent)),
                Some(before) => {
                    if before.2 != *name {
                        calls.push(format!("renamed {id} to {name}"));
                    }
                    if before.1 != *parent {
                        calls.push(format!("group {id} into {}", number(*parent)));
                    }
                }
            }
        }
        for id in moved_to {
            if was(id).is_some() {
                calls.push(format!("clips into {id}"));
            }
        }
        if let Some(open) =
            open.filter(|id| id.is_none_or(|id| was(id).is_some() && is(id).is_some()))
        {
            calls.push(format!("open {}", number(open)));
        }
        if let Some(collects) = collects.filter(|id| id.is_none_or(|id| was(id).is_some())) {
            calls.push(format!("new clips into {}", number(collects)));
        }
        self.last.replace(now);
        calls
    }

    fn screen(&self) -> Groups<'_> {
        self.frame.global::<Groups>()
    }

    fn lang(&self) -> std::sync::Arc<hoardling::lang::Lang> {
        self.app.view.lang()
    }

    fn actions(&self) -> usize {
        self.screen().get_actions().row_count()
    }

    fn send(&self, event: WindowEvent) {
        self.frame.window().dispatch_event(event);
        wait(1);
        self.sync();
    }

    /// Does it as a person who looks at the screen first.
    fn press(&self, key: impl Into<SharedString>) {
        wait(PAUSE);
        self.press_at_once(key);
    }

    fn press_at_once(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.send(WindowEvent::KeyPressed { text: text.clone() });
        self.send(WindowEvent::KeyReleased { text });
    }

    /// To the first or the last row. Without Control these move in the search field.
    fn ends(&self, key: Key) {
        // A Mac has Cmd with the arrows for that, which Slint calls Control.
        let key = match key {
            Key::Home if cfg!(target_os = "macos") => Key::UpArrow,
            Key::End if cfg!(target_os = "macos") => Key::DownArrow,
            key => key,
        };
        let held: SharedString = Key::Control.into();
        self.send(WindowEvent::KeyPressed { text: held.clone() });
        self.press(key);
        self.send(WindowEvent::KeyReleased { text: held });
    }

    fn tab_to(&self, label: &str) {
        for _ in 0..12 {
            if self.described() == label && !self.frame.get_searching() {
                return;
            }
            self.press(Key::Tab);
        }
        panic!("Tab does not get to {label}");
    }

    fn type_text(&self, text: &str) {
        for letter in text.chars() {
            self.press_at_once(letter);
        }
    }

    /// Writes over all of what stands in the field.
    fn write(&self, text: &str) {
        let held: SharedString = Key::Control.into();
        self.send(WindowEvent::KeyPressed { text: held.clone() });
        self.press_at_once("a");
        self.send(WindowEvent::KeyReleased { text: held });
        self.type_text(text);
    }

    fn resize(&self, width: f32, height: f32) {
        self.send(WindowEvent::Resized {
            size: LogicalSize::new(width, height),
        });
    }

    /// A place on the words of a line or a button.
    fn point_on(&self, element: &ElementHandle) -> LogicalPosition {
        let at = area_of(element);
        LogicalPosition::new(at.x + 40.0, at.y + at.height / 2.0)
    }

    fn click(&self, element: &ElementHandle) {
        let position = self.point_on(element);
        wait(PAUSE);
        self.click_at(position);
    }

    fn click_at(&self, position: LogicalPosition) {
        let button = PointerEventButton::Left;
        self.send(WindowEvent::PointerMoved { position });
        self.send(WindowEvent::PointerPressed { position, button });
        self.send(WindowEvent::PointerReleased { position, button });
        // A press acts in a later turn.
        wait(10);
        self.sync();
    }

    /// All rows have to be in view.
    fn click_row(&self, id: &str) {
        let at = self.rows().iter().position(|row| row.id == id).unwrap();
        self.click(&self.built()[at]);
    }

    fn marked(&self) -> String {
        self.screen().get_marked_id().into()
    }

    /// The marks go to that group by hand.
    fn go_to(&self, id: i64) {
        let row = self.rows().iter().position(|row| row.id == id.to_string());
        self.screen().invoke_go_to(row.unwrap() as i32);
        wait(1);
    }

    fn rows(&self) -> Vec<PickRow> {
        self.screen().get_rows().iter().collect()
    }

    fn row(&self, id: i64) -> PickRow {
        let mut rows = self.rows();
        rows.retain(|row| row.id == id.to_string());
        rows.remove(0)
    }

    fn part(&self, role: AccessibleRole, label: &str) -> ElementHandle {
        let mut found = ElementQuery::from_root(&self.frame)
            .match_accessible_role(role)
            .find_all();
        found.retain(|part| part.accessible_label().is_some_and(|name| name == label));
        assert_eq!(found.len(), 1, "{role:?} {label}");
        found.remove(0)
    }

    fn button(&self, label: &str) -> ElementHandle {
        self.part(AccessibleRole::Button, label)
    }

    fn built(&self) -> Vec<ElementHandle> {
        ElementQuery::from_root(&self.frame)
            .match_accessible_role(AccessibleRole::ListItem)
            .find_all()
    }

    fn selected(&self) -> ElementHandle {
        let mut rows = self.built();
        rows.retain(|row| row.accessible_item_selected() == Some(true));
        assert_eq!(rows.len(), 1);
        rows.remove(0)
    }

    fn by_id(&self, id: &str) -> Vec<ElementHandle> {
        ElementHandle::find_by_element_id(&self.frame, id).collect()
    }

    /// The control that got the focus last.
    fn described(&self) -> String {
        let subject = self.frame.global::<Describe>().get_subject();
        subject.help.label.into()
    }

    fn question(&self) -> Vec<String> {
        let question = self.screen().get_question();
        question.iter().map(String::from).collect()
    }

    /// What stands in the field for a name.
    fn typed_name(&self) -> String {
        let field = self.part(AccessibleRole::TextInput, "Name");
        field.accessible_value().unwrap().into()
    }

    /// The history is another one from now on, without anybody doing it here.
    fn change(&self, change: impl FnOnce(&mut Store) + Send + 'static) {
        self.app.view.send(Job::With(Box::new(move |store| {
            change(store);
            Box::new(|_| {})
        })));
        self.sync();
        self.app.view.follow(News::Clips);
        self.sync();
        self.last.replace(self.snapshot());
    }

    fn remove(&self, id: i64) {
        self.change(move |store| store.remove_group(GroupId(id), false).unwrap());
    }

    fn store_waits(&self) {
        self.held.set(true);
    }

    fn store_answers(&self) {
        self.held.set(false);
        self.sync();
    }
}

/// The name of a button with a key, as this system calls the key.
fn named(label: &str, key: &str) -> String {
    format!("{label}, {}", readable(key))
}

/// A little more than a second click or Enter is ignored for.
const PAUSE: u64 = 510;

fn wait(millis: u64) {
    mock_elapsed_time(Duration::from_millis(millis));
}

#[derive(Clone, Copy, Debug)]
struct Area {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

fn area_of(element: &ElementHandle) -> Area {
    let (at, size) = (element.absolute_position(), element.size());
    Area {
        x: at.x,
        y: at.y,
        width: size.width,
        height: size.height,
    }
}

#[test]
fn groups_stand_as_a_tree_with_their_clips() {
    let fixture = Fixture::new();
    fixture.resize(720.0, 600.0);
    let labels: Vec<_> = fixture.by_id("Entry::label").iter().map(area_of).collect();
    let rows = fixture.rows();
    assert_eq!(labels.len(), rows.len());
    for (label, row) in labels.iter().zip(&rows) {
        // A top group starts where a clip does.
        assert_eq!(label.x, 56.0 + row.depth as f32 * 14.0, "{}", row.label);
    }
    assert_eq!(rows.iter().map(|row| row.depth).max(), Some(5));
    // The number is of the group and of all inside it, in the place of the age of a clip.
    assert_eq!(fixture.row(1).number, "1243");
    let number = ElementHandle::find_by_accessible_label(&fixture.frame, "1243").next();
    let number = area_of(&number.unwrap());
    assert_eq!(number.x + number.width, 46.0);
}

#[test]
fn every_group_is_opened_by_key() {
    let fixture = Fixture::new();
    for row in fixture.rows() {
        assert_eq!(row.id, *fixture.marked());
        fixture.press(Key::Return);
        assert_eq!(fixture.calls(), [format!("open {}", row.id)]);
        fixture.again();
        fixture.press(Key::DownArrow);
    }
    fixture.ends(Key::Home);
    assert_eq!(fixture.marked(), "nowhere");
    fixture.press(Key::Escape);
    assert!(fixture.app.view.shown() == Screen::Clips);
    assert_eq!(fixture.calls(), [""; 0]);
}

#[test]
fn a_name_that_no_group_has_makes_one_at_once() {
    let fixture = Fixture::with(|state| state.pick = Pick::MoveClips(1));
    fixture.type_text("Garden");
    assert_eq!(fixture.rows().len(), 1);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["clips into new Garden"]);
}

#[test]
fn the_actions_are_reached_by_key() {
    let fixture = Fixture::new();
    fixture.go_to(12);
    let mut reached = Vec::new();
    for _ in 0..6 {
        fixture.press(Key::Tab);
        reached.push(fixture.described());
    }
    assert_eq!(
        reached,
        [
            // The button of the frame comes before the lines.
            "Settings",
            "Open",
            "New group",
            "Rename group",
            "Move group",
            "Delete group"
        ]
    );
    // Deleting is the last one, and only asks.
    fixture.press(Key::Return);
    assert_eq!(fixture.screen().get_step(), GroupStep::Ask);
    assert!(fixture.calls().is_empty());
}

#[test]
fn clips_move_with_a_part_of_the_name_and_enter() {
    let fixture = Fixture::with(|state| state.pick = Pick::MoveClips(3));
    assert_eq!(fixture.screen().get_title(), "Move 3 clips to a group");
    fixture.type_text("cli");

    // The first line makes a new group, and Enter still goes to the one that is there.
    let rows = fixture.rows();
    assert_eq!(rows[0].id, "new");
    assert!(rows[0].label.starts_with("New group “"));
    assert!(rows[1].line_above);
    assert_eq!(rows[1].label, "Clients");
    assert_eq!(fixture.marked(), "2");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["clips into 2"]);
    fixture.again();
    fixture.type_text("cli");

    // One key up from there is the new one. It stays marked while its name gets longer.
    fixture.press(Key::UpArrow);
    fixture.type_text("e");
    assert_eq!(fixture.rows().len(), 6);
    assert_eq!(fixture.marked(), "new");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["clips into new clie"]);
}

#[test]
fn typing_marks_the_best_group_wherever_the_mark_was() {
    let fixture = Fixture::with(|state| state.pick = Pick::MoveClips(3));
    fixture.press(Key::DownArrow);
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.marked(), "10");
    // "re" is in "Recipes" around it too, so it is still in the list.
    fixture.type_text("re");
    fixture.row(10);
    assert_eq!(fixture.marked(), "9");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["clips into 9"]);
    fixture.again();
    fixture.type_text("re");

    // The line for a new group was only the best one while there was no other.
    fixture.type_text("x");
    assert_eq!(fixture.marked(), "new");
    fixture.press(Key::Backspace);
    assert_eq!(fixture.marked(), "9");
}

#[test]
fn the_best_match_stands_first() {
    let fixture = Fixture::with(|state| {
        state.pick = Pick::Rename;
        state.groups = vec![
            group(1, 0, "Homework", 1),
            group(2, 0, "Old work", 1),
            group(3, 0, "Work", 1),
            group(4, 3, "Invoices", 1),
            group(5, 0, "Workshop", 1),
        ];
    });
    let typed = |text: &str| {
        fixture.frame.set_query(text.into());
        fixture.frame.global::<Clips>().invoke_search(text.into());
        let rows = fixture.rows();
        rows.iter()
            .map(|row| row.id.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(typed("WORK"), ["3", "5", "2", "1", "4"]);
    assert_eq!(typed("work inv"), ["4"]);
    assert_eq!(typed("work/inv"), ["4"]);
    assert!(typed("work zebra").is_empty());
    // Nothing is made in a list of groups to rename.
    assert!(typed("Garden").is_empty());
}

#[test]
fn a_search_shows_where_each_group_is() {
    let fixture = Fixture::new();
    fixture.type_text("signed");
    let row = fixture.row(5);
    assert_eq!(row.depth, 0);
    let around = ["Work", "Clients", "Hofmann & Söhne", "Lease 2027"].map(isolated);
    let around = around.join(" \u{203a} ");
    assert_eq!(row.beside, around);
    assert_eq!(row.spoken, format!("Signed, in {around}"));
    // The group inside it is found by its path, and stands after it.
    assert_eq!(fixture.rows()[1].id, "6");
    assert_eq!(fixture.by_id("Entry::mark").len(), 1);
}

#[test]
fn groups_with_the_same_name_are_told_apart() {
    let fixture = Fixture::with(|state| {
        state.groups = vec![
            group(1, 0, "Work", 5),
            group(2, 0, "Work", 5),
            group(3, 2, "Bills", 1),
            group(4, 0, "\u{1}", 2),
        ];
    });
    let labels: Vec<_> = fixture.rows().iter().map(|row| row.label.clone()).collect();
    assert_eq!(labels, ["(no name)", "Work", "Work (2)", "Bills"]);
    assert_eq!(fixture.row(2).spoken, "Work (2)");
    let place = format!("in {}", isolated("Work (2)"));
    assert_eq!(fixture.row(3).place, place);
    fixture.go_to(3);
    fixture.part(AccessibleRole::Text, &place);
    fixture.go_to(2);
    fixture.press(Key::Delete);
    let title = format!("Delete group “{}”", isolated("Work (2)"));
    assert_eq!(fixture.screen().get_title(), title);
    fixture.press(Key::Escape);

    // The word for a name with nothing to see does not get into the field.
    fixture.go_to(4);
    fixture.press(Key::F2);
    assert_eq!(fixture.screen().get_old_name(), "");
}

#[test]
fn every_list_says_what_it_is_for() {
    let (make, find) = ("Find or make a group", "Find a group");
    let first = isolated("Addresses");
    let into = format!(
        "Move “{}{BETWEEN}{}” into",
        isolated("Work"),
        isolated("Invoices")
    );
    for (pick, title, hint, enter, then) in [
        (
            Pick::Open,
            "Open a group",
            make,
            "Open",
            "open 13".to_string(),
        ),
        (
            Pick::NewParent,
            "Where should the new group go?",
            find,
            "Make it in here",
            "Name of the new group".into(),
        ),
        (
            Pick::Rename,
            "Rename which group?",
            find,
            "Rename it",
            format!("New name for “{first}”"),
        ),
        (
            Pick::MoveWhich,
            "Move which group?",
            find,
            "Move it",
            format!("Move “{first}” into"),
        ),
        (
            Pick::MoveInto(7),
            &into,
            find,
            "Move it here",
            "group 7 into nowhere".into(),
        ),
        (
            Pick::Delete,
            "Delete which group?",
            find,
            "Delete it",
            format!("Delete group “{first}”"),
        ),
        (
            Pick::MoveClips(1),
            "Move 1 clip to a group",
            make,
            "Move the clip here",
            "clips into 13".into(),
        ),
        (
            Pick::Active,
            "Which group should new clips go into?",
            make,
            "Put new clips in no group",
            "new clips into nowhere".into(),
        ),
    ] {
        let fixture = Fixture::on_this_platform("en", |state| state.pick = pick);
        assert_eq!(fixture.screen().get_title(), title);
        assert_eq!(fixture.frame.global::<Frame>().get_hint(), hint);
        fixture.button(&named(enter, "Enter"));
        fixture.press(Key::Return);
        // Either the next step, or what the app was asked for.
        let calls = fixture.calls().join("");
        let after = fixture.screen().get_title();
        assert_eq!(if calls.is_empty() { &after } else { &*calls }, then);
    }
}

#[test]
fn a_group_only_goes_where_it_may() {
    for (moved, places) in [
        (1, &["D", "E", "b"][..]),
        // Not where it is, and not beside one of the same name.
        (2, &["Top level", "D", "b"]),
    ] {
        let fixture = Fixture::on_this_platform("en", |state| {
            state.pick = Pick::MoveInto(moved);
            state.groups = vec![
                group(1, 0, "A", 1),
                group(2, 1, "B", 1),
                group(3, 2, "C", 1),
                group(4, 0, "D", 1),
                group(5, 0, "E", 1),
                group(6, 5, "b", 1),
            ];
        });
        let rows = fixture.rows();
        let labels: Vec<_> = rows.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(labels, places);
    }
}

#[test]
fn groups_are_changed_with_the_mouse() {
    let fixture = Fixture::new();
    fixture.resize(720.0, 600.0);
    fixture.click_row("9");
    assert_eq!(fixture.marked(), "9");

    fixture.click(&fixture.button(&named("Rename group", "F2")));
    assert_eq!(fixture.screen().get_step(), GroupStep::Name);
    fixture.write("Cooking");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["renamed 9 to Cooking"]);
    assert_eq!(fixture.marked(), "9");

    fixture.click(&fixture.button("Move group"));
    let title = format!("Move “{}” into", isolated("Cooking"));
    assert_eq!(fixture.screen().get_title(), title);
    // A group has no place in itself.
    let ids: Vec<_> = fixture.rows().iter().map(|row| row.id.clone()).collect();
    assert!(!ids.contains(&"9".into()) && !ids.contains(&"10".into()));
    fixture.click_row("8");
    fixture.click(&fixture.button(&named("Move it here", "Enter")));
    assert_eq!(fixture.calls(), ["group 9 into 8"]);
    assert_eq!(fixture.screen().get_title(), "Open a group");
    assert_eq!((fixture.marked(), fixture.row(9).depth), ("9".into(), 1));

    fixture.click(&fixture.button("Move group"));
    fixture.ends(Key::Home);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["group 9 into nowhere"]);
}

#[test]
fn a_name_is_written_and_given_up_with_the_mouse() {
    let fixture = Fixture::new();
    fixture.go_to(12);
    fixture.click(&fixture.button(&named("Rename group", "F2")));
    fixture.write("Lisbon in May");
    fixture.click(&fixture.button("Back"));
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
    assert!(fixture.calls().is_empty());
    assert_eq!(fixture.row(12).label, "Trip to Lisbon");

    // What was refused stays, and the field has the focus again to put it right.
    fixture.click(&fixture.button(&named("Rename group", "F2")));
    fixture.write("recipes");
    fixture.click(&fixture.button("Rename"));
    assert_eq!(fixture.screen().get_step(), GroupStep::Name);
    let refusal = fixture.part(AccessibleRole::Text, &fixture.screen().get_refusal());
    let live = refusal.accessible_live_region();
    assert_eq!(live, Some(AccessibleLiveness::Polite));
    assert_eq!(fixture.typed_name(), "recipes");
    assert_eq!(fixture.described(), "Name");
    fixture.write("Lisbon in May");
    fixture.click(&fixture.button("Rename"));
    assert_eq!(fixture.calls(), ["renamed 12 to Lisbon in May"]);

    // Nothing was written, so there is nothing to rename.
    fixture.click(&fixture.button(&named("Rename group", "F2")));
    fixture.click(&fixture.button("Rename"));
    assert_eq!(fixture.calls(), [""; 0]);
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);

    fixture.click(&fixture.button(&named("Delete group", "Delete")));
    fixture.click(&fixture.button("Back"));
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
    assert!(fixture.calls().is_empty());
    assert!(fixture.frame.get_searching());
}

#[test]
fn a_new_group_goes_where_the_person_says() {
    let fixture = Fixture::new();
    fixture.go_to(9);
    fixture.click(&fixture.button("New group"));
    // Starts on the group that was marked, so that Enter is enough.
    assert_eq!(fixture.marked(), "9");
    assert_eq!(fixture.rows()[0].label, "Top level");
    fixture.press(Key::Return);
    assert_eq!(fixture.screen().get_step(), GroupStep::Name);
    assert_eq!(fixture.screen().get_title(), "Name of the new group");

    // Without a name nothing happens, and the screen says why.
    fixture.press(Key::Return);
    assert!(fixture.calls().is_empty());
    assert_eq!(fixture.screen().get_step(), GroupStep::Name);
    fixture.part(AccessibleRole::Text, "A group needs a name. Type one.");
    fixture.type_text("Baking");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["made Baking in Some(9)"]);
    assert_eq!(fixture.marked(), "14");
    assert!(fixture.frame.get_searching());
}

#[test]
fn the_first_group_goes_straight_to_its_name() {
    let fixture = Fixture::with(|state| {
        state.groups.clear();
        state.pick = Pick::NewParent;
    });
    assert_eq!(fixture.screen().get_step(), GroupStep::Name);
    assert_eq!(fixture.described(), "Name");
    fixture.type_text("Work");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["made Work in None"]);
    assert_eq!(fixture.marked(), "1");
    assert!(fixture.frame.get_searching());
}

#[test]
fn a_name_is_changed_and_can_be_refused() {
    let fixture = Fixture::new();
    fixture.go_to(12);
    fixture.press(Key::F2);
    assert_eq!(fixture.typed_name(), "Trip to Lisbon");
    assert!(!fixture.frame.get_searching());

    // Enter on the old name is no change.
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [""; 0]);
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
    assert!(fixture.frame.get_searching());

    fixture.press(Key::F2);
    fixture.write("Recipes");
    fixture.press(Key::Return);
    let refusal = fixture.screen().get_refusal();
    assert!(refusal.starts_with("There is already a group called"));
    fixture.part(AccessibleRole::Text, &refusal);
    assert_eq!(fixture.typed_name(), "Recipes");
    // Every Enter gets an answer, also after Esc took the refusal away.
    fixture.press(Key::Escape);
    fixture.press(Key::Return);
    fixture.part(AccessibleRole::Text, &refusal);
    assert_eq!(fixture.screen().get_step(), GroupStep::Name);
    fixture.press(Key::Escape);
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
    assert!(fixture.calls().is_empty());
    assert_eq!(fixture.row(12).label, "Trip to Lisbon");

    fixture.press(Key::F2);
    fixture.write("Lisbon in May");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["renamed 12 to Lisbon in May"]);
    assert_eq!(fixture.marked(), "12");
    // The keys are for the list again.
    fixture.type_text("work");
    assert_eq!(fixture.frame.get_query(), "work");
}

#[test]
fn a_name_is_only_taken_with_enter_or_the_button() {
    let fixture = Fixture::new();
    fixture.go_to(12);
    fixture.press(Key::F2);
    fixture.write("Lisbon in May");
    for button in ["Back", "Rename"] {
        fixture.press(Key::Tab);
        assert_eq!(fixture.described(), button);
        assert_eq!(fixture.screen().get_step(), GroupStep::Name);
        assert!(fixture.calls().is_empty());
        assert_eq!(fixture.typed_name(), "Lisbon in May");
    }
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["renamed 12 to Lisbon in May"]);

    fixture.press(Key::F2);
    fixture.write("Porto");
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
    assert!(fixture.calls().is_empty());
    assert_eq!(fixture.row(12).label, "Lisbon in May");

    // Half of a name makes no group, and Enter in the field still takes it.
    fixture.tab_to("New group");
    fixture.press(Key::Return);
    fixture.press(Key::Return);
    fixture.type_text("Bak");
    fixture.press(Key::Tab);
    assert!(fixture.calls().is_empty());
    assert_eq!(fixture.typed_name(), "Bak");
    fixture.press(Key::Backtab);
    assert_eq!(fixture.described(), "Name");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["made Bak in Some(12)"]);
}

#[test]
fn deleting_asks_about_the_clips_and_keeps_them_first() {
    let fixture = Fixture::new();
    fixture.go_to(2);
    fixture.press(Key::Delete);
    let title = format!("Delete group “{}”", isolated("Clients"));
    assert_eq!(fixture.screen().get_title(), title);
    let path = format!("{}{BETWEEN}{}", isolated("Work"), isolated("Clients"));
    let question = fixture.question();
    assert_eq!(
        question,
        [
            format!("Delete the group “{path}”?"),
            "It holds 36 clips.".into(),
            "The 4 groups inside it are deleted too.".into(),
        ]
    );
    // The focus is on an answer, so this is how the question itself is read out.
    for sentence in &question {
        let shown = fixture.part(AccessibleRole::Text, sentence);
        let live = shown.accessible_live_region();
        assert_eq!(live, Some(AccessibleLiveness::Polite));
    }
    let does = |button: &str| fixture.button(button).accessible_description().unwrap();
    assert_eq!(
        does("Keep the clips"),
        "They are marked Keep, and the groups are gone for good."
    );
    assert_eq!(
        does("Delete the clips too"),
        "You can undo all of it for 10 minutes or until Hoardling quits."
    );
    assert_eq!(fixture.described(), "Keep the clips");
    // What it says stands beside it, so no box repeats it.
    assert!(fixture.by_id("Descriptions::box").is_empty());

    // Nothing else can be marked under the question.
    fixture.click(&fixture.built()[0]);
    assert_eq!(fixture.marked(), "2");
    fixture.press(Key::Escape);
    assert!(fixture.calls().is_empty());
    assert!(fixture.frame.get_searching());

    fixture.press(Key::Delete);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["deleted 2, clips false"]);
    assert!(fixture.frame.get_searching());
    // The group around it is marked now, and after one at the top the next one there.
    assert_eq!(fixture.marked(), "1");
    fixture.go_to(8);
    fixture.press(Key::Delete);
    fixture.press(Key::Tab);
    assert_eq!(fixture.described(), "Delete the clips too");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["deleted 8, clips true"]);
    assert_eq!(fixture.marked(), "12");
}

#[test]
fn one_clip_and_one_group_are_asked_about_in_the_singular() {
    let fixture = Fixture::with(|state| {
        state.groups = vec![
            group(1, 0, "Work", 0),
            group(2, 1, "Bills", 1),
            group(3, 0, "Trips", 5),
        ];
    });
    fixture.go_to(1);
    fixture.press(Key::Delete);
    let question = fixture.question();
    assert_eq!(
        question[1..],
        ["It holds 1 clip.", "The group inside it is deleted too."]
    );
    fixture.button("Delete the clip too");
    let keep = fixture.button("Keep the clip");
    assert_eq!(
        keep.accessible_description().unwrap(),
        "It is marked Keep, and the groups are gone for good."
    );
    fixture.press(Key::Escape);
    fixture.go_to(3);
    fixture.press(Key::Delete);
    assert_eq!(fixture.question().len(), 2);
    let keep = fixture.button("Keep the clips");
    assert_eq!(
        keep.accessible_description().unwrap(),
        "They are marked Keep, and the group is gone for good."
    );
}

#[test]
fn a_group_without_clips_is_deleted_at_once() {
    let fixture = Fixture::with(|state| {
        state.groups = vec![
            group(1, 0, "Old", 0),
            group(2, 1, "Older", 0),
            group(3, 0, "Pile", 0),
            group(4, 0, "Trips", 5),
        ];
    });
    fixture.press(Key::Delete);
    // Deleted with its clips, of which it has none, because only that can be undone.
    assert_eq!(fixture.calls(), ["deleted 1, clips true"]);
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
    // The next one took its place. Nobody has read yet that it did.
    assert_eq!(fixture.marked(), "3");
    fixture.press_at_once(Key::Delete);
    fixture.press_at_once(Key::Return);
    assert!(fixture.calls().is_empty());
    fixture.press(Key::Delete);
    assert_eq!(fixture.calls(), ["deleted 3, clips true"]);
}

/// Goes through the places where the second click of a double click on "Delete group" can land.
fn double_click_on_delete(language: &str, widths: &[f32], ids: &[i64]) {
    let twice = |fixture: &Fixture, width: f32| {
        fixture.resize(width, 440.0);
        let delete = help::entry("delete-group").unwrap();
        let line = named(fixture.lang().label(delete), "Delete");
        for &id in ids {
            fixture.go_to(id);
            let line = fixture.button(&line);
            let end = || area_of(&line).y + area_of(&line).height;
            // The letters of Windows are higher, and below a long name a person has to scroll first.
            if end() >= 408.0 {
                fixture
                    .screen()
                    .invoke_run("scroll-page-down".into(), false);
            }
            assert!(end() < 408.0, "{id} at {width}: {}", end());
            let at = fixture.point_on(&line);
            wait(PAUSE);
            fixture.click_at(at);
            assert_eq!(fixture.screen().get_step(), GroupStep::Ask);
            fixture.click_at(at);
            assert_eq!(fixture.calls(), [""; 0], "{id} at {width}");
            assert_eq!(fixture.screen().get_step(), GroupStep::Ask);
            // Nor does it get ready to answer when the pause is over.
            let keep = fixture.screen().get_keep_clips().label.to_string();
            assert_eq!(fixture.described(), keep, "{id} at {width}");
            fixture.press_at_once(Key::Escape);
            assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
        }
    };
    let fixture = Fixture::on_this_platform(language, |_| ());
    for width in widths {
        twice(&fixture, *width);
    }
    let longer = |state: &mut State| {
        for group in &mut state.groups {
            group.name = format!("{} about the roof and the heating", group.name);
        }
    };
    twice(&Fixture::on_this_platform(language, longer), 720.0);
}

#[test]
fn a_double_click_on_delete_only_asks() {
    for language in ["en", "de"] {
        double_click_on_delete(language, &[480.0, 580.0, 680.0], &[13, 2, 6]);
    }
}

#[test]
#[ignore = "takes minutes, and only shows more places of the same"]
fn a_double_click_on_delete_only_asks_at_every_width() {
    let widths: Vec<f32> = (480..=960).step_by(20).map(|width| width as f32).collect();
    let ids: Vec<i64> = some_groups().iter().map(|group| group.id).collect();
    for language in ["en", "de"] {
        double_click_on_delete(language, &widths, &ids);
    }
}

/// Does everything that leads to another step, and does it twice.
fn nothing_reaches_the_next_step(twice: &dyn Fn(&Fixture, &str)) {
    let fixture = Fixture::new();
    let is_at = |step: GroupStep, title: &str, calls: &[&str]| {
        assert_eq!(fixture.calls(), calls, "{title}");
        assert!(fixture.screen().get_step() == step, "{title}");
        let shown = fixture.screen().get_title();
        assert!(shown.starts_with(title), "{shown}, not {title}");
    };
    let start = || {
        fixture.open_screen(Pick::Open);
        fixture.go_to(12);
    };
    start();
    twice(&fixture, "New group");
    is_at(GroupStep::Pick, "Where should the new", &[]);
    fixture.press(Key::Return);
    fixture.type_text("Porto");
    twice(&fixture, "Make the group");
    is_at(GroupStep::Pick, "Open a group", &["made Porto in Some(12)"]);

    start();
    twice(&fixture, "Move group");
    is_at(GroupStep::Pick, "Move “", &[]);
    fixture.go_to(9);
    twice(&fixture, &named("Move it here", "Enter"));
    is_at(GroupStep::Pick, "Open a group", &["group 12 into 9"]);

    start();
    twice(&fixture, &named("Rename group", "F2"));
    is_at(GroupStep::Name, "New name", &[]);
    fixture.write("Lisbon");
    twice(&fixture, "Back");
    is_at(GroupStep::Pick, "Open a group", &[]);
    // Deleting the space in the search field has put the mark on the first row.
    fixture.go_to(12);
    fixture.press(Key::F2);
    fixture.write("Lisbon");
    twice(&fixture, "Rename");
    is_at(GroupStep::Pick, "Open a group", &["renamed 12 to Lisbon"]);

    twice(&fixture, &named("Delete group", "Delete"));
    is_at(GroupStep::Ask, "Delete group", &[]);
    twice(&fixture, "Back");
    is_at(GroupStep::Pick, "Open a group", &[]);
    fixture.go_to(12);
    fixture.press(Key::Delete);
    twice(&fixture, "Keep the clips");
    is_at(
        GroupStep::Pick,
        "Open a group",
        &["deleted 12, clips false"],
    );
    fixture.go_to(9);
    fixture.press(Key::Delete);
    twice(&fixture, "Delete the clips too");
    is_at(GroupStep::Pick, "Open a group", &["deleted 9, clips true"]);
}

#[test]
fn a_second_click_does_nothing_in_the_step_after_it() {
    nothing_reaches_the_next_step(&|fixture, label| {
        let at = fixture.point_on(&fixture.button(label));
        wait(PAUSE);
        fixture.click_at(at);
        fixture.click_at(at);
    });
}

#[test]
fn a_second_enter_does_nothing_in_the_step_after_it() {
    nothing_reaches_the_next_step(&|fixture, label| {
        fixture.tab_to(label.split(", ").next().unwrap());
        fixture.press(Key::Return);
        fixture.press_at_once(Key::Return);
    });
}

#[test]
fn a_second_space_does_nothing_in_the_step_after_it() {
    nothing_reaches_the_next_step(&|fixture, label| {
        fixture.tab_to(label.split(", ").next().unwrap());
        fixture.press(" ");
        fixture.press_at_once(" ");
        // In the search field it is only a letter.
        if fixture.frame.get_searching() {
            fixture.press_at_once(Key::Backspace);
        }
    });
}

#[test]
fn the_screen_does_nothing_for_half_a_second_after_it_opens() {
    // The Enter may still be for the list of commands that it was opened from.
    let fixture = Fixture::with(|state| state.pick = Pick::MoveClips(3));
    fixture.press_at_once(Key::Return);
    assert!(fixture.calls().is_empty());
    wait(PAUSE);
    fixture.press_at_once(Key::Return);
    assert_eq!(fixture.calls(), ["clips into 13"]);
}

#[test]
fn a_screen_reader_acts_like_a_key() {
    let fixture = Fixture::new();
    fixture.go_to(8);
    let act = |label: &str| {
        fixture.button(label).invoke_accessible_default_action();
        wait(1);
        fixture.sync();
    };
    // The focus stays in the field for it.
    fixture.press(Key::F2);
    fixture.write("Answers");
    act("Rename");
    assert_eq!(fixture.calls(), ["renamed 8 to Answers"]);
    wait(PAUSE);
    act(&named("Delete group", "Delete"));
    act("Keep the clips");
    act("Delete the clips too");
    assert!(fixture.calls().is_empty());
    wait(PAUSE);
    act("Keep the clips");
    assert_eq!(fixture.calls(), ["deleted 8, clips false"]);
}

#[test]
fn only_what_acts_waits_in_the_pause() {
    let fixture = Fixture::new();
    fixture.go_to(9);
    fixture.tab_to("Move group");
    fixture.press(Key::Return);
    fixture.press_at_once(Key::DownArrow);
    assert_eq!(fixture.marked(), "8");
    fixture.type_text("wo");
    assert_eq!(fixture.marked(), "1");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["group 9 into 1"]);

    fixture.press(Key::Delete);
    // Nothing looks as if it could not be used.
    let answer = |label: &str| fixture.button(label).accessible_enabled();
    assert_eq!(answer("Keep the clips"), Some(true));
    assert_eq!(answer("Delete the clips too"), Some(true));
    fixture.press_at_once(Key::Tab);
    assert_eq!(fixture.described(), "Delete the clips too");
    fixture.press_at_once(Key::Escape);
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);

    fixture.press(Key::Delete);
    wait(480);
    fixture.press_at_once(Key::Return);
    assert!(fixture.calls().is_empty());
    wait(20);
    fixture.press_at_once(Key::Return);
    assert_eq!(fixture.calls(), ["deleted 9, clips false"]);

    // A space in a name is a letter.
    fixture.press(Key::F2);
    fixture.type_text(" 2");
    assert!(fixture.typed_name().ends_with(" 2"));
}

/// Typing and the arrow keys only make sense for what stands there now. None of these takes as long as
/// the pause.
#[test]
fn whoever_goes_on_with_the_new_step_does_not_wait() {
    // Clips go into a group by a part of its name.
    let fixture = Fixture::with(|state| state.pick = Pick::MoveClips(3));
    // The frame takes no Enter for half a second after another screen has come.
    wait(PAUSE);
    fixture.type_text("cli");
    fixture.press_at_once(Key::Return);
    assert_eq!(fixture.calls(), ["clips into 2"]);

    fixture.open_screen(Pick::Open);
    wait(PAUSE);
    fixture.go_to(8);
    fixture.press(Key::F2);
    fixture.type_text(" 2");
    fixture.press_at_once(Key::Return);
    assert_eq!(fixture.calls(), ["renamed 8 to Replies 2"]);

    // Out of a question and on to the next group.
    fixture.press(Key::Delete);
    fixture.press_at_once(Key::Escape);
    fixture.press_at_once(Key::DownArrow);
    fixture.press_at_once(Key::Return);
    assert_eq!(fixture.calls(), ["open 12"]);
    fixture.open_screen(Pick::Open);
    wait(PAUSE);

    // One name after the other. What is typed for the second one is not to become a new group.
    fixture.press(Key::F2);
    fixture.write("Lisbon");
    fixture.press_at_once(Key::Return);
    fixture.press_at_once(Key::DownArrow);
    fixture.press_at_once(Key::F2);
    fixture.write("Porto 2027");
    fixture.press_at_once(Key::Return);
    let renamed = ["renamed 12 to Lisbon", "renamed 9 to Porto 2027"];
    assert_eq!(fixture.calls(), renamed);
    assert_eq!(fixture.frame.get_query(), "");
}

#[test]
fn a_held_key_or_tab_does_not_end_the_pause() {
    let fixture = Fixture::new();
    fixture.go_to(9);
    fixture.tab_to("Move group");
    fixture.press(Key::Return);
    // It was held down since the step before.
    let text: SharedString = Key::DownArrow.into();
    fixture.send(WindowEvent::KeyPressRepeated { text });
    assert_eq!(fixture.marked(), "8");
    fixture.press_at_once(Key::Return);
    assert!(fixture.calls().is_empty());

    fixture.press(Key::Escape);
    fixture.open_screen(Pick::Open);
    fixture.go_to(9);
    fixture.press(Key::F2);
    let text: SharedString = Key::F2.into();
    fixture.send(WindowEvent::KeyPressRepeated { text });
    fixture.press_at_once(Key::Tab);
    assert_eq!(fixture.described(), "Back");
    fixture.press_at_once(Key::Return);
    assert_eq!(fixture.screen().get_step(), GroupStep::Name);
}

/// Every step has the whole pause, also one that comes in the middle of another pause.
#[test]
fn the_pause_starts_anew_with_every_step() {
    let fixture = Fixture::new();
    fixture.go_to(8);
    fixture.press(Key::Delete);
    wait(300);
    fixture.press_at_once(Key::Escape);
    wait(300);
    fixture.press_at_once(Key::Return);
    assert!(fixture.calls().is_empty());
    wait(200);
    fixture.press_at_once(Key::Return);
    assert_eq!(fixture.calls(), ["open 8"]);
}

#[test]
fn the_pause_is_as_long_as_a_double_click_may_take() {
    let fixture = Fixture::new();
    fixture.screen().set_pause(900);
    wait(900);
    fixture.go_to(8);
    fixture.press_at_once(Key::Delete);
    let at = fixture.point_on(&fixture.button("Delete the clips too"));
    wait(600);
    fixture.click_at(at);
    assert!(fixture.calls().is_empty());
    wait(300);
    fixture.click_at(at);
    assert_eq!(fixture.calls(), ["deleted 8, clips true"]);
}

/// The step has not changed yet when the second one comes.
#[test]
fn a_second_click_or_enter_asks_a_slow_store_nothing() {
    let fixture = Fixture::new();
    let enter_twice = || {
        wait(PAUSE);
        fixture.store_waits();
        fixture.press_at_once(Key::Return);
        wait(100);
        fixture.press_at_once(Key::Return);
        fixture.store_answers();
    };
    let click_twice = |label: &str| {
        let at = fixture.point_on(&fixture.button(label));
        wait(PAUSE);
        fixture.store_waits();
        fixture.click_at(at);
        wait(100);
        fixture.click_at(at);
        fixture.store_answers();
    };
    fixture.go_to(8);
    fixture.tab_to("Delete group");
    enter_twice();
    assert_eq!(fixture.screen().get_step(), GroupStep::Ask);
    assert!(fixture.calls().is_empty());
    click_twice("Keep the clips");
    assert_eq!(fixture.calls(), ["deleted 8, clips false"]);
    // Nothing says that the group is gone, which the second answer would have found.
    assert_eq!(fixture.screen().get_notice(), "");

    fixture.go_to(9);
    click_twice("Move group");
    fixture.go_to(1);
    enter_twice();
    assert_eq!(fixture.calls(), ["group 9 into 1"]);
    assert_eq!(fixture.screen().get_notice(), "");
}

#[test]
fn a_click_that_began_in_the_pause_does_nothing_after_it() {
    let fixture = Fixture::new();
    let button = PointerEventButton::Left;
    let slow_click = |position: LogicalPosition| {
        fixture.send(WindowEvent::PointerMoved { position });
        fixture.send(WindowEvent::PointerPressed { position, button });
        wait(PAUSE);
        // No hand keeps still for so long.
        let position = LogicalPosition::new(position.x + 1.0, position.y);
        fixture.send(WindowEvent::PointerMoved { position });
        fixture.send(WindowEvent::PointerReleased { position, button });
        wait(10);
    };
    fixture.go_to(8);
    fixture.press(Key::Delete);
    let position = fixture.point_on(&fixture.button("Delete the clips too"));
    slow_click(position);
    assert!(fixture.calls().is_empty());
    assert_eq!(fixture.described(), "Keep the clips");
    fixture.press(Key::Escape);

    // The lines begin a little further left than the answers.
    let line = area_of(&fixture.button("New group"));
    slow_click(LogicalPosition::new(line.x + 2.0, line.y + 14.0));
    assert_eq!(fixture.screen().get_title(), "Open a group");

    fixture.press(Key::Delete);
    fixture.click(&fixture.button("Delete the clips too"));
    assert_eq!(fixture.calls(), ["deleted 8, clips true"]);
}

#[test]
fn a_question_that_does_not_hold_any_more_is_asked_again() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 260.0);
    fixture.go_to(8);
    fixture.press(Key::Delete);
    fixture.press(Key::Tab);
    // Another computer put a clip into it.
    fixture.change(|store| {
        let new = clip(store, "from elsewhere");
        store.set_group(&[new], Some(GroupId(8))).unwrap();
    });
    fixture.press(Key::Return);
    assert!(fixture.calls().is_empty());
    assert_eq!(fixture.question()[1], "It holds 32 clips.");
    assert_eq!(fixture.described(), "Keep the clips");
    wait(10);
    let keep = area_of(&fixture.button("Keep the clips"));
    assert!(keep.y > 49.0 && keep.y + 28.0 <= 260.0 - 33.0, "{keep:?}");
    // The second Enter was still for the first question.
    fixture.press_at_once(Key::Return);
    assert!(fixture.calls().is_empty());
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["deleted 8, clips true"]);
}

#[test]
fn an_answer_is_for_the_group_that_the_question_names() {
    let fixture = Fixture::new();
    fixture.go_to(12);
    fixture.press(Key::Delete);
    fixture.go_to(8);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["deleted 12, clips false"]);
}

#[test]
fn a_click_into_the_search_field_leaves_a_name_and_a_question() {
    let fixture = Fixture::new();
    // Another group each time, as the one that is open cannot be opened again.
    for (key, typed, found) in [(Key::Delete, "inv", "7"), (Key::F2, "cli", "2")] {
        fixture.go_to(12);
        fixture.press(key);
        assert!(fixture.screen().get_step() != GroupStep::Pick);
        fixture.click(&fixture.by_id("MainWindow::input")[0]);
        assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
        assert!(fixture.frame.get_searching());
        fixture.type_text(typed);
        assert_eq!(fixture.marked(), found);
        assert_eq!(fixture.screen().get_title(), "Open a group");
        fixture.press(Key::Return);
        assert_eq!(fixture.calls(), [format!("open {found}")]);
        fixture.again();
    }
    // Tab gets there too. The question ends with the first letter.
    fixture.go_to(12);
    fixture.press(Key::Delete);
    while !fixture.frame.get_searching() {
        fixture.press(Key::Tab);
    }
    assert_eq!(fixture.screen().get_step(), GroupStep::Ask);
    fixture.type_text("i");
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
    assert_eq!(fixture.screen().get_title(), "Open a group");
}

#[test]
fn a_step_ends_when_its_group_is_gone() {
    let fixture = Fixture::new();
    let gone = "That group is not there any more. Choose another one.";
    for (id, key) in [(12, Key::Delete), (8, Key::F2)] {
        fixture.go_to(id);
        fixture.press(key);
        fixture.remove(id);
        assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
        fixture.part(AccessibleRole::Text, gone);
        fixture.press_at_once(Key::Return);
        assert!(fixture.calls().is_empty());
        assert!(fixture.frame.get_searching());
    }
    // It was only found out with the answer.
    fixture.go_to(9);
    fixture.press(Key::Delete);
    fixture.app.view.send(Job::With(Box::new(|store| {
        store.remove_group(GroupId(9), false).unwrap();
        Box::new(|_| {})
    })));
    fixture.sync();
    fixture.last.replace(fixture.snapshot());
    fixture.press(Key::Return);
    assert!(fixture.calls().is_empty());
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
    fixture.part(AccessibleRole::Text, gone);

    // So does a list of places for a group.
    fixture.go_to(13);
    fixture.tab_to("Move group");
    fixture.press(Key::Return);
    fixture.remove(13);
    assert_eq!(fixture.screen().get_title(), "Open a group");
    fixture.part(AccessibleRole::Text, gone);
}

#[test]
fn a_refusal_stands_above_the_list_until_the_next_key() {
    let fixture = Fixture::with(|state| {
        state.groups = vec![group(1, 0, "Only", 3)];
        state.pick = Pick::MoveWhich;
    });
    let before = area_of(&fixture.selected());
    fixture.press(Key::Return);
    assert_eq!(fixture.screen().get_title(), "Move which group?");
    let why = format!(
        "There is nowhere to move “{}” to. Make a new group, or rename the one with the same name.",
        isolated("Only")
    );
    let shown = fixture.part(AccessibleRole::Text, &why);
    let live = shown.accessible_live_region();
    assert_eq!(live, Some(AccessibleLiveness::Polite));
    // Where the names stand, and nothing lies under it.
    let place = area_of(&shown);
    assert_eq!(place.x, 56.0);
    let list = area_of(&fixture.selected());
    assert!(list.y > before.y && list.y >= place.y + place.height);
    let title = fixture.part(AccessibleRole::Text, "Move which group?");
    assert!(area_of(&title).y >= place.y + place.height);
    fixture.ends(Key::Home);
    assert_eq!(fixture.screen().get_notice(), "");
    assert_eq!(area_of(&fixture.selected()).y, before.y);

    // A typed name can be too long too.
    fixture.open_screen(Pick::MoveClips(2));
    fixture.type_text(&"a".repeat(101));
    fixture.press(Key::Return);
    assert!(fixture.calls().is_empty());
    let why = "That name is too long. Use at most 100 characters.";
    fixture.part(AccessibleRole::Text, why);
    fixture.type_text("a");
    assert_eq!(fixture.screen().get_notice(), "");
    fixture.press(Key::Return);
    fixture.part(AccessibleRole::Text, why);
    fixture.open_screen(Pick::Open);
    assert_eq!(fixture.screen().get_notice(), "");
}

#[test]
fn a_click_leaves_a_refusal_so_that_no_row_moves_under_it() {
    let fixture = Fixture::new();
    fixture.screen().set_notice("Why not.".into());
    wait(1);
    let rows = fixture.rows();
    let row = rows.iter().position(|row| row.id == "12").unwrap();
    let at = fixture.point_on(&fixture.built()[row]);
    wait(PAUSE);
    fixture.click_at(at);
    assert_eq!(fixture.marked(), "12");
    assert_eq!(fixture.screen().get_notice(), "Why not.");
    fixture.click_at(at);
    assert_eq!(fixture.calls(), ["open 12"]);
    assert_eq!(fixture.screen().get_notice(), "");
}

#[test]
fn a_list_of_no_groups_is_refused() {
    let fixture = Fixture::with(|state| {
        state.groups.clear();
        state.pick = Pick::Delete;
    });
    let why = "There is no group yet. Make a group first.";
    fixture.part(AccessibleRole::Text, why);
    fixture.type_text("Work");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["open new Work"]);
}

#[test]
fn a_held_key_acts_once() {
    let fixture = Fixture::with(|state| {
        for id in 20..26 {
            state.groups.push(group(id, 0, &format!("Empty {id}"), 0));
        }
    });
    let hold = |key: Key| {
        wait(PAUSE);
        let text: SharedString = key.into();
        fixture.send(WindowEvent::KeyPressed { text: text.clone() });
        // Longer than the pause.
        for _ in 0..3 {
            wait(PAUSE);
            fixture.send(WindowEvent::KeyPressRepeated { text: text.clone() });
        }
        fixture.send(WindowEvent::KeyReleased { text });
    };
    fixture.go_to(2);
    hold(Key::Return);
    assert_eq!(fixture.calls(), ["open 2"]);
    fixture.again();
    fixture.go_to(20);
    hold(Key::Delete);
    assert_eq!(fixture.calls(), ["deleted 20, clips true"]);
    fixture.go_to(2);
    for command in ["new-group", "rename-group", "move-group", "delete-group"] {
        assert!(fixture.screen().invoke_run(command.into(), true));
        assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
        assert_eq!(fixture.screen().get_title(), "Open a group");
    }
    // It opens the question, and does not answer it as well.
    fixture.tab_to("Delete group");
    hold(Key::Return);
    assert_eq!(fixture.screen().get_step(), GroupStep::Ask);
    assert!(fixture.calls().is_empty());
}

#[test]
fn an_action_is_for_the_group_and_not_for_its_row() {
    let fixture = Fixture::new();
    fixture.go_to(8);
    // Another computer sent a group that stands above it.
    fixture.change(|store| add(store, "Aquarium"));
    assert_eq!(fixture.marked(), "8");
    assert_eq!(fixture.selected().accessible_label().unwrap(), "Replies");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["open 8"]);
    fixture.again();

    // The same while a line on the right has the focus, which keeps it.
    fixture.tab_to("Rename group");
    fixture.change(|store| add(store, "Allotment"));
    assert_eq!(fixture.described(), "Rename group");
    assert!(!fixture.frame.get_searching());
    fixture.press(Key::Return);
    assert_eq!(fixture.screen().get_old_name(), "Replies");

    // And while the name is being written.
    fixture.write("Answers");
    fixture.remove(14);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["renamed 8 to Answers"]);

    // The group itself is gone, so the first one is marked and nothing is done to it.
    fixture.remove(8);
    // It was open, so the line that led back to all clips is gone with it.
    assert_eq!(fixture.marked(), "13");
    fixture.press_at_once(Key::Return);
    fixture.press_at_once(Key::Delete);
    assert!(fixture.calls().is_empty());
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
}

#[test]
fn a_click_in_the_list_gives_the_keys_back_to_it() {
    let fixture = Fixture::with(|state| state.open = Some(2));
    fixture.resize(720.0, 600.0);
    fixture.tab_to("New group");
    // This one has no such line.
    fixture.click_row("nowhere");
    assert!(fixture.frame.get_searching());
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["open nowhere"]);
    fixture.again();
    // These two have the same lines.
    fixture.click_row("8");
    fixture.tab_to("Rename group");
    fixture.click_row("12");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["open 12"]);
    fixture.again();
    // Nothing changes with a click on the marked one, and the keys go back all the same.
    fixture.tab_to("Rename group");
    fixture.click_row("12");
    fixture.press(Key::Return);
    assert!(fixture.app.view.shown() == Screen::Clips);
    fixture.again();

    // The group is gone, and with the last one all the lines.
    fixture.tab_to("Rename group");
    fixture.remove(12);
    assert!(fixture.frame.get_searching());
    fixture.tab_to("Rename group");
    fixture.change(|store| {
        for group in store.groups().unwrap() {
            if group.parent.is_none() {
                store.remove_group(group.id, false).unwrap();
            }
        }
    });
    fixture.type_text("Work");
    assert_eq!(fixture.frame.get_query(), "Work");
}

#[test]
fn the_mark_is_in_view_wherever_it_goes_by_itself() {
    let fixture = Fixture::with(|state| state.groups = many_groups());
    let scroll = |by: f32| {
        fixture.send(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(100.0, 200.0),
            delta_x: 0.0,
            delta_y: by,
        });
    };
    let in_view = || {
        let row = area_of(&fixture.selected());
        assert!(row.y >= 49.0 && row.y + row.height <= 408.0, "{row:?}");
    };
    // The list of places opens on "Top level", far above what was clicked.
    scroll(-4000.0);
    fixture.click(&fixture.built()[5]);
    fixture.click(&fixture.button("Move group"));
    assert_eq!(fixture.marked(), "nowhere");
    in_view();

    // The group around the deleted one is marked, which was scrolled away.
    fixture.open_screen(Pick::Open);
    scroll(-4000.0);
    let id = |row: &ElementHandle| {
        let label = row.accessible_label().unwrap();
        let name = label.split(", ").next().unwrap().to_string();
        name.trim_start_matches("Project ").parse::<i64>().unwrap()
    };
    let is_well_in_view = |row: &ElementHandle| (100.0..250.0).contains(&area_of(row).y);
    let last = (0..10).find_map(|_| {
        scroll(-90.0);
        let mut rows = fixture.built().into_iter();
        rows.find(|row| id(row) % 10 == 0 && is_well_in_view(row))
    });
    let last = last.unwrap();
    fixture.click(&last);
    let last = id(&last);
    scroll(-900.0);
    fixture.press(Key::Delete);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [format!("deleted {last}, clips false")]);
    assert_eq!(fixture.marked(), (last - 1).to_string());
    in_view();
}

#[test]
fn a_click_leaves_the_list_where_it_is() {
    let fixture = Fixture::with(|state| state.groups = many_groups());
    // The one below it is cut, and would be brought into view by a key.
    let place = |row: &ElementHandle| area_of(row).y;
    let rows = fixture.built();
    let last = rows.iter().rfind(|row| place(row) + 36.0 <= 408.0).unwrap();
    let (label, before) = (last.accessible_label(), place(last));
    assert!(before > 408.0 - 72.0, "{before}");
    fixture.click(last);
    let marked = fixture.selected();
    assert_eq!((marked.accessible_label(), place(&marked)), (label, before));
}

#[test]
fn the_wheel_stops_the_list_from_following_the_mark() {
    let fixture = Fixture::with(|state| state.groups = many_groups());
    fixture.go_to(3);
    fixture.send(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(100.0, 200.0),
        delta_x: 0.0,
        delta_y: -900.0,
    });
    // The marked group stands one row further down now.
    fixture.change(|store| add(store, "Aquarium"));
    assert_eq!(fixture.marked(), "3");
    let marked = |row: &ElementHandle| row.accessible_item_selected() == Some(true);
    assert!(!fixture.built().iter().any(marked));
    // The next key brings it back.
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.marked(), "4");
    fixture.selected();
}

#[test]
fn another_group_is_shown_from_its_top() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 260.0);
    fixture.go_to(7);
    fixture.press(Key::F8);
    assert!(fixture.screen().get_text_y() < 0.0);
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.screen().get_text_y(), 0.0);
}

#[test]
fn the_group_for_new_clips_is_marked_in_words() {
    let fixture = Fixture::with(|state| state.open = Some(2));
    fixture.resize(720.0, 600.0);
    assert_eq!(fixture.marked(), "2");
    let notes: Vec<_> = fixture
        .by_id("Entry::note")
        .iter()
        .filter_map(|note| note.accessible_label())
        .collect();
    assert_eq!(notes, ["open", "new clips"]);
    let place = format!("in {}", isolated("Work"));
    assert_eq!(fixture.row(2).spoken, format!("Clients, {place}, open"));
    // The text says the rest, and is read out right after it.
    assert_eq!(fixture.row(7).spoken, format!("Invoices, {place}"));
    fixture.go_to(7);
    fixture.part(
        AccessibleRole::Text,
        "1,204 clips\nNew clips go into this group.",
    );
    // With a group open, the first line leads back to all clips.
    assert_eq!(fixture.rows()[0].label, "All clips");
    fixture.ends(Key::Home);
    // Such a line can only be opened, and the footer offers nothing else.
    let keys = fixture.frame.get_keys();
    assert_eq!(
        keys.iter().map(|hint| hint.key).collect::<Vec<_>>(),
        [readable("Enter"), readable("Escape")]
    );
    fixture.press(Key::Delete);
    assert_eq!(fixture.screen().get_step(), GroupStep::Pick);
    assert_eq!(fixture.actions(), 1);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["open nowhere"]);
}

#[test]
fn a_screen_reader_is_told_all_of_it_once() {
    let fixture = Fixture::new();
    let list = fixture.part(AccessibleRole::List, "Groups");
    assert_eq!(list.accessible_item_count(), Some(13));
    fixture.go_to(4);
    let row = fixture.selected();
    let around = ["Work", "Clients", "Hofmann & Söhne"].map(isolated);
    let name = format!("Lease 2027, in {}", around.join(BETWEEN));
    assert_eq!(row.accessible_label().unwrap(), name);
    assert_eq!(row.accessible_item_index(), Some(8));
    let about = row.accessible_description().unwrap();
    assert_eq!(about, "22 clips, 2 groups inside");
    let news = &fixture.by_id("PickList::news")[0];
    assert_eq!(
        news.accessible_live_region(),
        Some(AccessibleLiveness::Polite)
    );
    let said = news.accessible_label().unwrap();
    assert_eq!(said, format!("{name}. {about}"));
    let rename = fixture.button(&named("Rename group", "F2"));
    let text = help::entry("rename-group").unwrap().text;
    assert_eq!(rename.accessible_description().unwrap(), text);
    wait(PAUSE);
    row.invoke_accessible_default_action();
    fixture.sync();
    assert_eq!(fixture.calls(), ["open 4"]);
}

/// A new top group with two clips.
fn add(store: &mut Store, name: &str) {
    let made = store.add_group(None, name).unwrap();
    let clips = [0, 1].map(|at| clip(store, &format!("{name} {at}")));
    store.set_group(&clips, Some(made)).unwrap();
}

fn many_groups() -> Vec<Group> {
    (1..=300)
        .map(|id| {
            let parent = if id % 10 == 1 { 0 } else { id - 1 };
            let parent = if id % 10 > 6 {
                id - id % 10 + 1
            } else {
                parent
            };
            group(
                id,
                parent.max(0),
                &format!("Project {id:03}"),
                1 + id as u64 % 3,
            )
        })
        .collect()
}

#[test]
fn only_the_groups_in_view_are_built() {
    let fixture = Fixture::with(|state| state.groups = many_groups());
    assert_eq!(fixture.rows().len(), 300);
    assert!((8..20).contains(&fixture.built().len()));
    fixture.ends(Key::End);
    assert_eq!(fixture.marked(), "300");
    assert!((8..20).contains(&fixture.built().len()));
    let last = area_of(&fixture.selected());
    assert!(last.y > 300.0 && last.y + last.height < 408.0, "{last:?}");
    fixture.type_text("project 129");
    assert_eq!(fixture.marked(), "129");
    let first = area_of(&fixture.selected());
    assert!(first.y < 120.0, "{first:?}");
}

#[test]
fn no_groups_yet_says_how_to_begin() {
    let fixture = Fixture::with(|state| state.groups.clear());
    let nothing = "Groups keep clips together. Type a name to make the first one.";
    let shown = ElementHandle::find_by_accessible_label(&fixture.frame, nothing).count();
    assert_eq!(shown, 2);
    assert_eq!(fixture.frame.get_keys().row_count(), 1);
    fixture.press(Key::Return);
    fixture.press(Key::Delete);
    assert!(fixture.calls().is_empty());
    fixture.type_text("Work");
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), ["open new Work"]);
}

/// Every name in a path of six levels has as many letters.
fn long_names(letters: usize) -> impl Fn(&mut State) {
    let name = "Correspondence with the landlord about the roof and the heating ".repeat(4);
    move |state| {
        for group in &mut state.groups {
            if [1, 2, 3, 4, 5, 6].contains(&group.id) {
                group.name = format!("{} {}", name[..letters - 2].trim(), group.id);
            }
        }
    }
}

#[test]
fn names_of_any_length_leave_room_for_the_rest() {
    let fixture = Fixture::with(long_names(200));
    for (width, height) in [(720.0, 440.0), (480.0, 260.0)] {
        fixture.resize(width, height);
        fixture.go_to(6);
        let list = (width * 0.4_f32).round();
        for label in fixture.by_id("Entry::label") {
            let cut = label.accessible_label().unwrap().len() > 100;
            let label = area_of(&label);
            assert!(label.x + label.width <= list - 22.0, "{label:?}");
            // Six levels in, there is still something to read. A short name takes no more than it needs.
            assert!(!cut || label.width > 40.0, "{label:?}");
        }
        for text in ElementHandle::find_by_element_type_name(&fixture.frame, "Paragraph") {
            let text = area_of(&text);
            assert!(text.x + text.width <= width, "{text:?}");
        }
    }
    fixture.resize(720.0, 440.0);
    fixture.press(Key::Delete);
    let last = area_of(&fixture.button("Back"));
    assert!(last.y + last.height < 408.0, "{last:?}");
}

#[test]
fn a_long_path_is_cut_in_front_of_the_group_itself() {
    let fixture = Fixture::with(long_names(40));
    let name = fixture.row(6).label;
    let shown = format!("“\u{2026}{BETWEEN}{}”", isolated(&name));
    fixture.go_to(6);
    fixture.press(Key::F2);
    let title = fixture.screen().get_title();
    assert_eq!(title, format!("New name for {shown}"));
    fixture.press(Key::Escape);
    fixture.press(Key::Delete);
    // The title does not scroll, so it is there however small the window is.
    let title = fixture.screen().get_title();
    assert_eq!(title, format!("Delete group “{}”", isolated(&name)));
    assert_eq!(fixture.question()[0], format!("Delete the group {shown}?"));
    fixture.press(Key::Escape);
    fixture.tab_to("Move group");
    fixture.press(Key::Return);
    let title = fixture.screen().get_title();
    assert_eq!(title, format!("Move {shown} into"));

    // On the right stands all of it.
    fixture.open_screen(Pick::Open);
    fixture.go_to(6);
    let place = fixture.row(6).place;
    assert!(place.chars().count() > 200);
    let place = area_of(&fixture.part(AccessibleRole::Text, &place));
    assert!(place.height > 3.5 * 11.0 * 1.2, "{place:?}");
}

#[test]
fn a_name_that_is_too_long_for_a_title_is_cut_in_the_middle() {
    let fixture = Fixture::with(long_names(100));
    for id in [5, 6] {
        fixture.go_to(id);
        fixture.press(Key::Delete);
        let title = fixture.screen().get_title();
        assert!(title.starts_with("Delete group “\u{2068}Correspondence"));
        assert!(title.ends_with(&format!(" {id}\u{2069}”")), "{title}");
        assert!(title.chars().count() < 80, "{title}");
        fixture.press(Key::Escape);
    }
}

#[test]
fn a_small_window_shows_the_answer_in_focus() {
    let fixture = Fixture::with(long_names(200));
    fixture.resize(480.0, 260.0);
    fixture.go_to(2);
    fixture.press(Key::Delete);
    wait(10);
    let keep = area_of(&fixture.button("Keep the clips"));
    assert!(keep.y > 49.0 && keep.y + 28.0 <= 260.0 - 33.0, "{keep:?}");
    // The next step starts at its top again.
    fixture.press(Key::Escape);
    assert_eq!(fixture.screen().get_text_y(), 0.0);
}

#[test]
fn the_focus_brings_a_control_into_view() {
    let fixture = Fixture::new();
    fixture.resize(480.0, 260.0);
    fixture.go_to(7);
    let end = 260.0 - 33.0;
    fixture.tab_to("Delete group");
    let last = area_of(&fixture.button(&named("Delete group", "Delete")));
    assert!(last.y > 49.0 && last.y + last.height <= end, "{last:?}");
    // Beside the scroll mark, not under it.
    assert_eq!(last.x + last.width, 480.0 - 12.0);

    fixture.press(Key::Return);
    for answer in ["Keep the clips", "Delete the clips too", "Back"] {
        assert_eq!(fixture.described(), answer);
        let button = area_of(&fixture.button(answer));
        assert!(button.y > 49.0 && button.y + 28.0 <= end, "{button:?}");
        fixture.press(Key::Tab);
    }
}

struct Canvas(Rc<MinimalSoftwareWindow>);

impl Platform for Canvas {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

fn draw(screen: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    slint::platform::update_timers_and_animations();
    screen.request_redraw();
    let size = screen.size();
    let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
    screen.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, size.width as usize);
    });
    pixels
}

/// Whether the last thing to see in a stretch of a line is the mark for a text that goes on. All of
/// its ink is below the middle of the line, and every letter reaches above it.
fn ends_with_dots(picture: &[Rgb8Pixel], width: usize, area: Area) -> bool {
    let (left, right) = (area.x as usize, (area.x + area.width) as usize);
    let rows = area.y as usize + 2..(area.y + area.height) as usize - 2;
    let paper = picture[rows.start * width + left];
    let inked: Vec<(usize, usize)> = (left..right)
        .flat_map(|x| rows.clone().map(move |y| (x, y)))
        .filter(|(x, y)| picture[y * width + x] != paper)
        .collect();
    let last = inked.iter().map(|(x, _)| *x).max().unwrap();
    let middle = (area.y + area.height / 2.0) as usize;
    // One dot and the gap before it. In some fonts all three are not much wider than a letter.
    let mut end = inked.iter().filter(|(x, _)| x + 4 > last);
    end.all(|(_, y)| *y > middle)
}

#[test]
fn a_name_that_is_too_long_ends_with_a_mark() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Canvas(screen.clone()))).unwrap();
    desk::has_platform();
    let fixture = Fixture::on_this_platform("en", long_names(200));
    screen.set_size(PhysicalSize::new(720, 440));
    let theme = fixture.frame.global::<Theme>();
    theme.set_wanted(ColorScheme::Light);
    wait(1);
    let picture = draw(&screen);
    let labels = fixture.by_id("Entry::label");
    for (label, row) in labels.iter().zip(fixture.rows()).skip(1) {
        let cut = row.label.len() > 100;
        let area = area_of(label);
        if area.y + area.height < 390.0 {
            assert_eq!(ends_with_dots(&picture, 720, area), cut, "{}", row.label);
        }
    }
}

#[test]
fn a_list_that_goes_on_fades_out() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Canvas(screen.clone()))).unwrap();
    desk::has_platform();
    let fixture = Fixture::on_this_platform("en", |state| state.groups = many_groups());
    screen.set_size(PhysicalSize::new(720, 440));
    fixture
        .frame
        .global::<Theme>()
        .set_wanted(ColorScheme::Light);
    wait(1);
    draw(&screen);
    let picture = draw(&screen);
    // How far the darkest point of the names is from the paper, at a height in the window.
    let ink = |rows: Range<usize>| {
        let paper = picture[rows.start * 720 + 200].r;
        let points = rows.flat_map(|y| (56..200).map(move |x| y * 720 + x));
        points
            .map(|at| paper.abs_diff(picture[at].r))
            .max()
            .unwrap()
    };
    let mut rows = fixture.built().into_iter().map(|row| area_of(&row));
    let cut = rows.rfind(|row| row.y + 8.0 < 407.0).unwrap();
    assert!(cut.y + cut.height > 407.0, "no row is cut: {cut:?}");
    // The letters of a whole row are dark, and of the last one there is only a trace at the edge.
    let (whole, last) = (cut.y as usize - 28, 404..407);
    assert!(ink(whole + 6..whole + 20) > 150);
    assert!(ink(last.clone()) < 60, "{}", ink(last));
}

fn save(screen: &MinimalSoftwareWindow, path: std::path::PathBuf) {
    let size = screen.size();
    let pixels = draw(screen);
    let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    let file = std::fs::File::create(path).unwrap();
    let mut picture = png::Encoder::new(file, size.width, size.height);
    picture.set_color(png::ColorType::Rgb);
    let mut picture = picture.write_header().unwrap();
    picture.write_image_data(&bytes).unwrap();
}

/// PICTURES=<folder> cargo test -p hoardling --test groups_screen -- --ignored
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = std::path::PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Canvas(screen.clone()))).unwrap();
    desk::has_platform();

    let nothing = |_: &mut State| ();
    let moving = |state: &mut State| state.pick = Pick::MoveClips(3);
    let german = |state: &mut State| {
        let names = [
            (1, "Arbeit"),
            (2, "Kundinnen und Kunden"),
            (4, "Mietvertrag 2027"),
            (5, "Unterschrieben"),
            (6, "Anhänge"),
            (7, "Rechnungen"),
            (8, "Antworten"),
            (9, "Rezepte"),
            (10, "Unter der Woche"),
            (12, "Reise nach Lissabon"),
            (13, "Adressen"),
        ];
        for (id, name) in names {
            let group = state.groups.iter_mut().find(|group| group.id == id);
            group.unwrap().name = name.into();
        }
    };
    let hebrew = |state: &mut State| {
        for (id, name) in [(1, "עבודה"), (2, "לקוחות"), (4, "חוזה 2027")] {
            let group = state.groups.iter_mut().find(|group| group.id == id);
            group.unwrap().name = name.into();
        }
    };
    let many = |state: &mut State| {
        let clients = [
            "Hofmann & Söhne",
            "Brightwater",
            "Atelier Nord",
            "Kestrel",
            "Ostwind",
        ];
        state.groups = (0..300)
            .map(|at: i64| match at % 5 {
                0 => {
                    let name = format!("{} {}", clients[(at / 5 % 5) as usize], 2027 - at / 25);
                    group(at + 1, 0, &name, 4)
                }
                1 => group(at + 1, at, "Offers", 12 + at as u64 % 7),
                2 => group(at + 1, at - 1, "Invoices", 30 + at as u64 % 11),
                3 => group(at + 1, at, "Reminders", 2),
                _ => group(at + 1, at - 3, "Plans", at as u64 % 23),
            })
            .collect();
        state.collects = Some(153);
    };
    type Before<'a> = &'a dyn Fn(&mut State);
    type Set<'a> = &'a dyn Fn(&Fixture);
    type Picture<'a> = (&'a str, &'a str, (u32, u32), Before<'a>, Set<'a>);
    let long = long_names(100);
    let lone = |state: &mut State| {
        state.groups = vec![group(1, 0, "Photos from the garden", 12)];
        state.pick = Pick::MoveWhich;
    };
    let deep = |state: &mut State| {
        for (id, name) in [
            (3, "Flat in the old town"),
            (4, "Damage in the bathroom"),
            (5, "Letters to the insurance company"),
            (6, "Photos of the damage in the bathroom"),
        ] {
            let group = state.groups.iter_mut().find(|group| group.id == id);
            group.unwrap().name = name.into();
        }
    };
    let move_it = |fixture: &Fixture| {
        fixture.go_to(6);
        fixture.tab_to("Move group");
        fixture.press(Key::Return);
        wait(PAUSE);
    };
    let states: [Picture; 22] = [
        ("tree", "en", (720, 440), &nothing, &|fixture| {
            fixture.go_to(2)
        }),
        ("deep", "en", (720, 440), &nothing, &|fixture| {
            fixture.go_to(6)
        }),
        ("active", "en", (720, 440), &nothing, &|fixture| {
            fixture.go_to(7)
        }),
        ("move-clips", "en", (720, 440), &moving, &|fixture| {
            fixture.type_text("in")
        }),
        ("move-clips-new", "en", (720, 440), &moving, &|fixture| {
            fixture.type_text("Garden")
        }),
        ("move-into", "en", (720, 440), &nothing, &|fixture| {
            fixture.go_to(3);
            fixture.click(&fixture.button("Move group"));
            fixture.go_to(8);
        }),
        ("rename", "en", (720, 440), &nothing, &|fixture| {
            fixture.go_to(12);
            fixture.press(Key::F2);
        }),
        ("rename-refused", "en", (720, 440), &nothing, &|fixture| {
            fixture.go_to(12);
            fixture.press(Key::F2);
            fixture.write("Recipes");
            fixture.press(Key::Return);
        }),
        ("delete", "en", (720, 440), &nothing, &|fixture| {
            fixture.go_to(2);
            fixture.press(Key::Delete);
        }),
        ("delete-small", "en", (480, 260), &nothing, &|fixture| {
            fixture.go_to(2);
            fixture.press(Key::Delete);
        }),
        ("move-into-long", "en", (720, 440), &deep, &move_it),
        ("move-into-long-small", "en", (480, 260), &deep, &move_it),
        ("refused", "en", (720, 440), &lone, &|fixture| {
            fixture.press(Key::Return)
        }),
        ("focus", "en", (720, 440), &nothing, &|fixture| {
            fixture.go_to(12);
            fixture.tab_to("Move group");
        }),
        ("many", "en", (720, 440), &many, &|fixture| {
            fixture.go_to(153)
        }),
        (
            "empty",
            "en",
            (720, 440),
            &|state| state.groups.clear(),
            &|_| (),
        ),
        ("long", "en", (720, 440), &long, &|fixture| fixture.go_to(4)),
        ("right-to-left", "en", (720, 440), &hebrew, &|fixture| {
            fixture.go_to(4)
        }),
        ("german", "de", (720, 440), &german, &|fixture| {
            fixture.go_to(7)
        }),
        ("german-delete", "de", (720, 440), &german, &|fixture| {
            fixture.go_to(2);
            fixture.press(Key::Delete);
        }),
        ("small", "de", (480, 260), &german, &|fixture| {
            fixture.go_to(6)
        }),
        ("small-delete", "de", (480, 260), &german, &|fixture| {
            fixture.go_to(2);
            fixture.press(Key::Delete);
        }),
    ];
    for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
        for scale in [1, 2] {
            for (name, language, (width, height), before, set) in states {
                let fixture = Fixture::on_this_platform(language, before);
                fixture.send(WindowEvent::ScaleFactorChanged {
                    scale_factor: scale as f32,
                });
                screen.set_size(PhysicalSize::new(width * scale, height * scale));
                fixture.frame.global::<Theme>().set_wanted(scheme);
                wait(1);
                // One pass lays the lists out, so that they can bring a row into view.
                draw(&screen);
                set(&fixture);
                draw(&screen);
                wait(10);
                let file = format!("{name}-{theme}-{scale}00.png");
                save(&screen, folder.join(file));
            }
        }
    }
}

#[test]
fn a_slow_store_is_asked_only_once() {
    let fixture = Fixture::with(|state| state.pick = Pick::Delete);
    wait(PAUSE);
    let asked = fixture.screen().get_asked();
    fixture.store_waits();
    fixture.press(Key::Return);
    fixture.press(Key::Return);
    fixture.store_answers();
    assert_eq!(fixture.screen().get_step(), GroupStep::Ask);
    assert_eq!(fixture.screen().get_asked(), asked + 1);
}

#[test]
fn the_menu_look_has_room_for_the_answers() {
    let fixture = Fixture::new();
    fixture.frame.global::<Theme>().set_look(LookName::Menu);
    fixture.resize(380.0, 460.0);
    fixture.go_to(8);
    fixture.press(Key::Delete);
    fixture.button("Keep the clips");
    fixture.button("Delete the clips too");
    fixture.button("Back");
}
