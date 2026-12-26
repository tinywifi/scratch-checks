//! The screen with the keys in the app itself: the real window, worker and store.

mod desk;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use desk::{App, HOTKEY, PATIENCE, capture};
use hoardling::help;
use hoardling::hotkeys::{self, Press};
use hoardling::keymap;
use hoardling::screens::News;
use hoardling::settings::{CommandHotkey, Settings};
use hoardling::worker::Job;
use hoardling::{Clips, Frame, KeyList, KeyRow, MainWindow, Screen, Theme};
use hoardling_core::{Added, ClipId, GroupId, HotkeyTarget, Store};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, mock_elapsed_time};
use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, Model, ModelRc, PhysicalSize, PlatformError,
    Rgb8Pixel, SharedString, VecModel,
};

const WIDTH: f32 = 720.0;

fn hotkey(command: &str, keys: &str) -> CommandHotkey {
    CommandHotkey {
        command: command.into(),
        keys: keys.into(),
    }
}

struct Fixture {
    app: App,
    frame: MainWindow,
    clip: ClipId,
    group: GroupId,
    /// The key that went down last, except for modifiers.
    held: RefCell<String>,
}

impl Fixture {
    fn new() -> Self {
        Self::in_language("en")
    }

    /// With a clip and a group that have hotkeys, and the list of the keys open.
    fn in_language(language: &str) -> Self {
        let mut store = Store::in_memory().unwrap();
        let clip = match store.add(&capture("Best regards, Mira Holub")).unwrap() {
            Added::New(id) | Added::Moved(id) | Added::Restored(id) => id,
            Added::TooLarge => panic!("too large"),
        };
        let group = store.add_group(None, "Invoices").unwrap();
        let clip_keys = Some("Ctrl+Shift+F5");
        let group_keys = Some("Ctrl+Shift+F6");
        store
            .set_hotkey(HotkeyTarget::Clip(clip), clip_keys)
            .unwrap();
        store
            .set_hotkey(HotkeyTarget::Group(group), group_keys)
            .unwrap();
        let settings = Settings {
            language: language.into(),
            command_hotkeys: vec![
                hotkey("pause", "Ctrl+Alt+P"),
                hotkey("text-upper", "Ctrl+Shift+F1"),
                hotkey("text-trim", "Ctrl+Shift+F2"),
            ],
            ..Settings::default()
        };
        let app = App::with(store, settings);
        app.view.open();
        let fixture = Fixture {
            frame: app.window(),
            app,
            clip,
            group,
            held: RefCell::default(),
        };
        fixture.arrive();
        fixture.open_at("");
        fixture.resize(WIDTH, 360.0);
        fixture
    }

    fn open_at(&self, at: &str) {
        self.app.view.go(Screen::Keys, at);
        self.until(|| self.frame.global::<Frame>().get_shown() == Screen::Keys);
        self.send(WindowEvent::WindowActiveChanged(true));
        self.settle();
    }

    /// Goes to the clips.
    fn leave(&self) {
        self.app.view.go(Screen::Clips, "");
        self.until(|| self.frame.global::<Frame>().get_shown() == Screen::Clips);
        self.settle();
    }

    /// Leaves this height to the screen itself.
    fn resize(&self, width: f32, height: f32) {
        let set = |height| {
            let size = LogicalSize::new(width, height);
            self.send(WindowEvent::Resized { size });
        };
        set(height);
        set(2.0 * height - self.screen().size().height);
        self.settle();
    }

    fn screen(&self) -> ElementHandle {
        let mut screens = ElementHandle::find_by_element_type_name(&self.frame, "KeysScreen");
        screens.next().expect("the screen")
    }

    /// Where the screen ends.
    fn bottom(&self) -> f32 {
        self.screen().absolute_position().y + self.screen().size().height
    }

    fn until(&self, done: impl Fn() -> bool) {
        let end = Instant::now() + PATIENCE;
        while !done() {
            assert!(Instant::now() < end, "it does not happen");
            if let Ok(call) = self.app.calls.recv_timeout(Duration::from_millis(10)) {
                call(&self.app.view);
            }
            wait(1);
        }
        wait(1);
    }

    /// Handles what the other threads send until the worker has nothing to do.
    fn arrive(&self) {
        // One answer can ask for the next.
        for _ in 0..3 {
            let done = Arc::new(AtomicBool::default());
            let tell = done.clone();
            self.app.view.send(Job::Read(Box::new(move |_| {
                Box::new(move |_| tell.store(true, Ordering::SeqCst))
            })));
            self.until(|| done.load(Ordering::SeqCst));
        }
    }

    /// Past the half second after a change in which nothing is confirmed.
    fn settle(&self) {
        wait(1);
        self.arrive();
        wait(600);
        wait(1);
    }

    fn list(&self) -> KeyList<'_> {
        self.frame.global::<KeyList>()
    }

    fn settings(&self) -> Settings {
        self.app.view.settings()
    }

    /// Changes the settings from elsewhere.
    fn set(&self, change: impl FnOnce(&mut Settings)) {
        let mut settings = self.settings();
        change(&mut settings);
        self.app.view.change_settings(settings);
        self.settle();
    }

    /// Changes the history from elsewhere.
    fn change_history(&self, change: impl FnOnce(&mut Store) + Send + 'static) {
        self.app.view.send(Job::With(Box::new(move |store| {
            change(store);
            Box::new(|view| view.follow(News::Clips))
        })));
        self.settle();
    }

    /// The hotkeys of clips and groups as the history has them.
    fn stored(&self) -> Vec<(String, HotkeyTarget)> {
        let found = Arc::new(std::sync::Mutex::new(None));
        let answer = found.clone();
        self.app.view.send(Job::Read(Box::new(move |store| {
            let hotkeys = store.unwrap().hotkeys().unwrap();
            answer.lock().unwrap().replace(hotkeys);
            Box::new(|_| {})
        })));
        self.until(|| found.lock().unwrap().is_some());
        found.lock().unwrap().take().unwrap()
    }

    /// The keys that the system holds for Hoardling.
    fn registered(&self) -> Vec<String> {
        self.app.fake.hotkeys().into_values().collect()
    }

    fn send(&self, event: WindowEvent) {
        self.frame.window().dispatch_event(event);
        wait(1);
    }

    /// A press of a key, and the time a person takes before the next one.
    fn press(&self, key: impl Into<SharedString>) {
        self.tap(key);
        self.settle();
    }

    fn tap(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.send(WindowEvent::KeyPressed { text: text.clone() });
        self.send(WindowEvent::KeyReleased { text });
    }

    fn with(&self, held: Key, key: impl Into<SharedString>) {
        self.send(WindowEvent::KeyPressed { text: held.into() });
        self.press(key);
        self.send(WindowEvent::KeyReleased { text: held.into() });
    }

    fn type_text(&self, text: &str) {
        for letter in text.chars() {
            self.press(letter);
        }
    }

    /// Writes over all that stands in the search field.
    fn search(&self, text: &str) {
        self.frame.invoke_write_query(text.into());
        self.frame.global::<Clips>().invoke_search(text.into());
        wait(1);
    }

    fn record(&self, code: &str, ctrl: bool, alt: bool, shift: bool) {
        self.down(code, ctrl, alt, shift, false);
    }

    fn down(&self, code: &str, ctrl: bool, alt: bool, shift: bool, repeat: bool) {
        let press = Press {
            code,
            ctrl,
            alt,
            shift,
            ..Press::default()
        };
        self.strike(press, repeat);
    }

    /// With the key that a window's commands are held with: Command on a Mac.
    fn record_command(&self, code: &str, shift: bool) {
        let mac = cfg!(target_os = "macos");
        let press = Press {
            code,
            ctrl: !mac,
            meta: mac,
            shift,
            ..Press::default()
        };
        self.strike(press, false);
    }

    /// A key goes down while the recorder is open, as winit reports it.
    fn strike(&self, press: Press, repeat: bool) {
        assert!(self.app.view.on_press(press, repeat), "{}", press.code);
        if !["Control", "Alt", "Shift", "Super"]
            .iter()
            .any(|name| press.code.starts_with(name))
        {
            self.held.replace(press.code.into());
        }
        wait(1);
    }

    /// Lets go of the key that is held, and waits.
    fn release(&self) {
        self.up(&self.held.take());
        self.settle();
    }

    fn up(&self, code: &str) {
        self.app.view.on_release(code);
        wait(1);
    }

    fn rows(&self) -> Vec<KeyRow> {
        self.list().get_rows().iter().collect()
    }

    fn row(&self, id: &str) -> KeyRow {
        let mut rows = self.rows().into_iter();
        rows.find(|row| row.id == id).expect(id)
    }

    fn marked(&self) -> KeyRow {
        self.rows()[self.list().get_current() as usize].clone()
    }

    /// Marks a row with the arrow keys.
    fn go_to(&self, id: &str) {
        let at = self.rows().iter().position(|row| row.id == id).unwrap();
        self.tap(Key::Home);
        for _ in 0..at {
            self.tap(Key::DownArrow);
        }
        self.settle();
        assert_eq!(self.marked().id, id);
    }

    fn key(&self, id: &str) -> String {
        self.row(id).key.into()
    }

    fn group_row(&self) -> String {
        format!("global/group/{}", self.group.0)
    }

    fn clip_row(&self) -> String {
        format!("global/clip/{}", self.clip.0)
    }

    fn say(&self, key: &str) -> String {
        self.app.view.lang().say(key, &[])
    }

    fn rows_in_view(&self) -> Vec<ElementHandle> {
        let rows = self.screen().query_descendants();
        rows.match_accessible_role(AccessibleRole::ListItem)
            .find_all()
    }

    fn parts(&self, label: &str) -> Vec<ElementHandle> {
        let parts = self.screen().query_descendants();
        parts.match_accessible_label(label).find_all()
    }

    fn part(&self, label: &str) -> ElementHandle {
        self.parts(label).into_iter().next().expect(label)
    }

    /// What the footer says that the keys do.
    fn footer(&self) -> Vec<String> {
        let keys = self.frame.get_keys();
        keys.iter().map(|key| key.action.into()).collect()
    }

    /// The sentence in the footer.
    fn told(&self) -> String {
        self.frame.get_notice().into()
    }
}

/// What a person reads differs on a Mac.
fn on(other: &'static str, mac: &'static str) -> &'static str {
    if cfg!(target_os = "macos") {
        mac
    } else {
        other
    }
}

thread_local! {
    /// How long the test has waited so far.
    static WAITED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

fn wait(millis: u64) {
    let time = Duration::from_millis(millis);
    WAITED.set(WAITED.get() + time);
    mock_elapsed_time(time);
}

#[test]
fn the_keyboard_records_removes_and_goes_back() {
    let fixture = Fixture::new();
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.marked().id, "global/command/pause");
    fixture.press(Key::Return);
    assert_eq!(fixture.list().get_recording(), "global/command/pause");

    // Neither Tab nor the arrows nor Delete act on anything while it records.
    fixture.press(Key::Tab);
    fixture.press(Key::DownArrow);
    fixture.press(Key::Delete);
    assert_eq!(fixture.list().get_recording(), "global/command/pause");
    assert_eq!(fixture.marked().id, "global/command/pause");
    assert_eq!(
        fixture.key("global/command/pause"),
        on("Ctrl+Alt+P", "Control+Option+P")
    );

    fixture.press(Key::Escape);
    assert_eq!(fixture.list().get_recording(), "");
    assert_eq!(
        fixture.key("global/command/pause"),
        on("Ctrl+Alt+P", "Control+Option+P")
    );

    fixture.press(Key::Delete);
    assert_eq!(fixture.key("global/command/pause"), "");
    assert!(!fixture.list().get_can_remove());

    fixture.go_to("window/paste");
    fixture.press(Key::Delete);
    assert_eq!(fixture.key("window/paste"), "");
    assert!(fixture.list().get_can_reset());
    fixture.with(Key::Control, "r");
    assert_eq!(fixture.key("window/paste"), "Enter");
    assert!(!fixture.list().get_can_reset());

    fixture.press(Key::End);
    assert_eq!(
        fixture.list().get_current() as usize,
        fixture.rows().len() - 1
    );
    fixture.press(Key::Home);
    assert_eq!(fixture.marked().id, "global/window");
}

#[test]
fn the_recorder_shows_what_is_held_and_takes_it_on_release() {
    let fixture = Fixture::new();
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    fixture.record("ControlLeft", true, false, false);
    assert_eq!(
        fixture.list().get_pressed(),
        hotkeys::name("Ctrl", |_| None)
    );
    fixture.record("F13", true, false, true);
    assert_eq!(
        fixture.list().get_pressed(),
        hotkeys::name("Ctrl+Shift+F13", |_| None)
    );
    assert_eq!(fixture.key("global/command/skip-next"), "");
    fixture.release();
    assert_eq!(fixture.list().get_recording(), "");
    assert_ne!(fixture.key("global/command/skip-next"), "");
    assert_eq!(fixture.marked().id, "global/command/skip-next");
}

#[test]
fn a_refused_key_says_why_and_the_recorder_stays() {
    let fixture = Fixture::new();
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);

    // Taken by another command, which is named.
    fixture.record("KeyP", true, true, false);
    fixture.release();
    assert!(fixture.list().get_refused());
    let message = fixture.list().get_message();
    assert!(message.contains("Pause recording"), "{message}");

    // Refused by the system.
    fixture.app.fake.refuse("set_hotkey");
    fixture.record("KeyJ", true, false, true);
    fixture.release();
    assert!(fixture.list().get_message().contains("another program"));
    assert_eq!(fixture.list().get_recording(), "global/command/skip-next");

    // Needed in other apps.
    fixture.record("Tab", false, false, false);
    assert!(
        fixture
            .list()
            .get_message()
            .contains("needed in other apps")
    );
    fixture.record("Escape", false, false, false);
    assert_eq!(fixture.list().get_recording(), "");
}

#[test]
fn a_character_of_altgr_stays_warned_about_after_the_list_changes() {
    let fixture = Fixture::new();
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    fixture.record("KeyE", true, true, false);
    fixture.release();
    let warned = !cfg!(target_os = "macos");
    assert_eq!(fixture.marked().note.contains("AltGr"), warned);
    fixture.search("skip");
    fixture.search("");
    fixture.go_to("global/command/skip-next");
    assert_eq!(fixture.marked().note.contains("AltGr"), warned);
}

#[test]
fn keys_of_the_window_take_escape_with_a_modifier_and_name_the_holder() {
    let fixture = Fixture::new();
    fixture.go_to("window/preview");
    fixture.press(Key::Return);
    fixture.record("Enter", false, false, false);
    fixture.release();
    // Enter pastes, so no other command can have it.
    assert!(fixture.list().get_message().contains("Enter only pastes"));
    fixture.record_command("K", false);
    fixture.release();
    assert!(fixture.list().get_message().contains("already used"));
    fixture.record("Escape", false, false, true);
    fixture.release();
    assert_eq!(fixture.key("window/preview"), "Shift+Escape");
}

fn replace_the_taken_key(by_word: bool) {
    let fixture = Fixture::new();
    let keys = fixture.key("global/window");
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    let again = |fixture: &Fixture| {
        fixture.record("V", false, true, true);
        fixture.release();
    };
    again(&fixture);
    assert!(fixture.list().get_replaceable());
    assert!(fixture.list().get_message().contains("replace"));
    assert_eq!(fixture.key("global/window"), keys);
    if by_word {
        let word = fixture.say("keys.replace");
        fixture.part(&word).invoke_accessible_default_action();
        wait(1);
    } else {
        again(&fixture);
    }
    assert_eq!(fixture.list().get_recording(), "");
    assert_eq!(fixture.key("global/command/skip-next"), keys);
    assert_eq!(fixture.key("global/window"), "");
}

#[test]
fn a_taken_key_is_replaced_by_pressing_it_again() {
    replace_the_taken_key(false);
}

#[test]
fn a_taken_key_is_replaced_with_the_word() {
    replace_the_taken_key(true);
}

#[test]
fn clips_and_groups_have_a_section_of_their_own() {
    let fixture = Fixture::new();
    let heading = fixture.say("keys.clips");
    let rows = fixture.rows();
    let first = rows.iter().find(|row| row.section == heading).unwrap();
    assert_eq!(first.id, fixture.clip_row());
    assert_eq!(first.help.label, "Paste “Best regards, Mira Holub”");
    let group = fixture.row(&fixture.group_row());
    assert_eq!(group.help.label, "Open the group “Invoices”");
}

fn note(fixture: &Fixture, id: &str) -> String {
    fixture.row(id).note.into()
}

/// Opens the recorder of a row and presses Ctrl+Alt+P, which "Pause recording" has.
fn press_the_key_of_pause(fixture: &Fixture, id: &str) {
    fixture.go_to(id);
    fixture.press(Key::Return);
    fixture.record("KeyP", true, true, false);
    fixture.release();
}

#[test]
fn the_offer_to_replace_ends_with_its_row() {
    let fixture = Fixture::new();
    press_the_key_of_pause(&fixture, "global/command/skip-next");
    assert!(fixture.list().get_replaceable());
    fixture.list().invoke_record("global/command/quit".into());
    fixture.settle();
    assert!(!fixture.list().get_replaceable());
    fixture.record("KeyP", true, true, false);
    fixture.release();
    assert_eq!(fixture.key("global/command/quit"), "");
    assert_ne!(fixture.key("global/command/pause"), "");

    // Another refusal ends it as well.
    fixture.record("Tab", false, false, false);
    assert!(!fixture.list().get_replaceable());
    fixture.release();
    fixture.record("KeyP", true, true, false);
    fixture.release();
    assert_ne!(fixture.key("global/command/pause"), "");
    assert!(fixture.list().get_replaceable());
}

#[test]
fn a_second_press_at_once_takes_no_key_from_another_row() {
    let fixture = Fixture::new();
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    for _ in 0..3 {
        fixture.record("KeyP", true, true, false);
        fixture.up("KeyP");
    }
    assert_ne!(fixture.key("global/command/pause"), "");
    assert!(fixture.list().get_replaceable());
    // Nor does a click on the word, which has only just appeared.
    let word = fixture.say("keys.replace");
    let at = fixture.part(&word);
    let (from, size) = (at.absolute_position(), at.size());
    let position = LogicalPosition::new(from.x + size.width / 2.0, from.y + size.height / 2.0);
    let button = PointerEventButton::Left;
    fixture.send(WindowEvent::PointerPressed { position, button });
    fixture.send(WindowEvent::PointerReleased { position, button });
    wait(5);
    assert_ne!(fixture.key("global/command/pause"), "");
}

#[test]
fn a_row_that_lost_its_key_says_so() {
    let fixture = Fixture::new();
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    fixture.record("KeyV", false, true, true);
    fixture.release();
    let offer = fixture.list().get_message();
    assert!(
        offer.ends_with("Then opening the window has no key."),
        "{offer}"
    );
    fixture.record("KeyV", false, true, true);
    fixture.release();
    let said = note(&fixture, "global/window");
    assert!(said.contains("Skip the next copy"), "{said}");
    assert!(said.contains("start it again"), "{said}");

    // A group is named.
    fixture.press(Key::Return);
    fixture.record("F6", true, false, true);
    fixture.release();
    let offer = fixture.list().get_message();
    assert!(offer.contains("the group “Invoices”"), "{offer}");
}

#[test]
fn a_standard_key_that_is_taken_is_offered() {
    let fixture = Fixture::new();
    let keys = fixture.key("global/window");
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    for _ in 0..2 {
        fixture.record("KeyV", false, true, true);
        fixture.release();
    }
    fixture.list().invoke_reset("global/window".into());
    fixture.settle();
    assert_eq!(fixture.list().get_recording(), "global/window");
    assert!(fixture.list().get_replaceable());
    assert_eq!(fixture.key("global/command/skip-next"), keys);
}

#[test]
fn the_recorder_closes_when_its_row_is_gone() {
    let fixture = Fixture::new();
    fixture.go_to(&fixture.group_row());
    fixture.press(Key::Return);
    assert_eq!(fixture.list().get_recording(), fixture.group_row());
    let group = HotkeyTarget::Group(fixture.group);
    fixture.change_history(move |store| store.set_hotkey(group, None).unwrap());
    assert_eq!(fixture.list().get_recording(), "");
    assert!(
        !fixture
            .rows()
            .iter()
            .any(|row| row.id == fixture.group_row())
    );
}

#[test]
fn keys_are_recorded_in_whatever_order_they_are_let_go() {
    let fixture = Fixture::new();
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    // An Enter that is still held from opening the recorder only repeats.
    fixture.down("Enter", false, false, false, true);
    fixture.up("Enter");
    assert!(!fixture.list().get_refused());
    fixture.record("KeyK", true, false, true);
    // Shift goes up first.
    fixture.record("ShiftLeft", true, false, false);
    fixture.up("ShiftLeft");
    fixture.up("KeyK");
    assert_eq!(
        fixture.key("global/command/skip-next"),
        on("Ctrl+Shift+K", "Control+Shift+K")
    );
}

#[test]
fn the_recorder_ends_when_the_focus_leaves_and_tab_stays_in_it() {
    let fixture = Fixture::new();
    fixture.press(Key::Return);
    fixture.press(Key::Tab);
    assert!(!fixture.frame.get_searching());
    assert_eq!(fixture.list().get_recording(), "global/window");
    fixture.frame.invoke_focus_search();
    wait(5);
    assert_eq!(fixture.list().get_recording(), "");
}

#[test]
fn the_marked_row_and_what_its_recorder_says_stay_in_view() {
    let fixture = Fixture::new();
    fixture.press(Key::End);
    let marked = || {
        let mut rows = fixture.rows_in_view().into_iter();
        let row = rows.find(|row| row.accessible_item_selected() == Some(true))?;
        Some(row.absolute_position().y + row.size().height)
    };
    let bottom = fixture.bottom();
    assert!(marked().is_some_and(|end| end <= bottom), "{:?}", marked());
    fixture.press(Key::Return);
    fixture.record("KeyP", true, true, false);
    fixture.release();
    let message = fixture.list().get_message();
    let said = fixture.part(&message);
    let end = said.absolute_position().y + said.size().height;
    assert!(end <= bottom, "{end}");
}

#[test]
fn a_window_key_that_a_hotkey_has_says_that_it_does_nothing() {
    let fixture = Fixture::new();
    fixture.set(|settings| settings.command_hotkeys = vec![hotkey("pause", "Ctrl+P")]);
    if cfg!(not(target_os = "macos")) {
        let said = note(&fixture, "window/preview");
        assert!(said.contains("does nothing here"), "{said}");
    }
}

#[test]
fn a_hotkey_that_the_file_names_twice_can_be_removed() {
    let fixture = Fixture::new();
    let twice = |keys: &str| hotkey("quit", keys);
    let both = vec![twice("Ctrl+Alt+F1"), twice("Ctrl+Alt+F2")];
    fixture.set(|settings| settings.command_hotkeys = both);
    assert!(note(&fixture, "global/command/quit").contains("two hotkeys"));
    fixture.go_to("global/command/quit");
    fixture.press(Key::Delete);
    assert_eq!(note(&fixture, "global/command/quit"), "");
    assert_eq!(fixture.key("global/command/quit"), "");
    assert_eq!(fixture.settings().command_hotkeys, []);
}

#[test]
fn altgr_is_named_and_its_warning_shows_while_the_keys_are_held() {
    let fixture = Fixture::new();
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    fixture.record("KeyE", true, true, false);
    if cfg!(not(target_os = "macos")) {
        assert!(fixture.list().get_message().contains("AltGr"));
    }
    fixture.record("Escape", false, false, false);
    fixture.settle();
    fixture.press(Key::Return);
    fixture.record("AltRight", false, false, false);
    fixture.record("KeyE", false, false, false);
    let said = fixture.list().get_message();
    assert!(said.starts_with("AltGr cannot"), "{said}");
}

#[test]
fn what_is_typed_narrows_the_list_and_the_marked_row_keeps_its_id() {
    let fixture = Fixture::new();
    let all = fixture.rows().len();
    fixture.search("template");
    assert!(fixture.rows().len() < all);
    assert_eq!(fixture.rows().len(), 2);
    fixture.search("nothing like this");
    assert_eq!(fixture.rows().len(), 0);
    assert_eq!(fixture.parts(&fixture.say("keys.empty")).len(), 1);
    fixture.search("");
    assert_eq!(fixture.rows().len(), all);
    // The keyboard goes on in the list.
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.list().get_current(), 1);
    assert!(!fixture.frame.get_searching());

    // A row that went in front of the marked one does not move the mark to another command.
    fixture.go_to("window/delete");
    fixture.change_history(|store| {
        let group = store.add_group(None, "Recipes").unwrap();
        let keys = Some("Ctrl+Alt+R");
        store.set_hotkey(HotkeyTarget::Group(group), keys).unwrap();
    });
    assert_eq!(fixture.rows().len(), all + 1);
    assert_eq!(fixture.marked().id, "window/delete");
    fixture.press(Key::Delete);
    assert_eq!(fixture.key("window/delete"), "");
}

#[test]
fn the_mouse_records_and_the_words_under_the_pointer_work() {
    let fixture = Fixture::new();
    let row = &fixture.rows_in_view()[1];
    let (at, size) = (row.absolute_position(), row.size());
    let position = LogicalPosition::new(at.x + 80.0, at.y + size.height / 2.0);
    fixture.send(WindowEvent::PointerMoved { position });
    let remove = fixture.say("keys.remove");
    let word = fixture.part(&remove);
    let (at, size) = (word.absolute_position(), word.size());
    let position = LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
    let button = PointerEventButton::Left;
    fixture.send(WindowEvent::PointerMoved { position });
    fixture.send(WindowEvent::PointerPressed { position, button });
    fixture.send(WindowEvent::PointerReleased { position, button });
    assert_eq!(fixture.key("global/command/pause"), "");
    assert_ne!(fixture.key("global/window"), "");
    fixture.settle();

    // A click on the keys themselves records in their place.
    let right = LogicalPosition::new(WIDTH - 40.0, row_middle(&fixture, 0));
    fixture.send(WindowEvent::PointerMoved { position: right });
    fixture.send(WindowEvent::PointerPressed {
        position: right,
        button,
    });
    fixture.send(WindowEvent::PointerReleased {
        position: right,
        button,
    });
    assert_eq!(fixture.list().get_recording(), "global/window");
}

fn row_middle(fixture: &Fixture, index: usize) -> f32 {
    let row = &fixture.rows_in_view()[index];
    row.absolute_position().y + row.size().height / 2.0
}

#[test]
fn a_screen_reader_gets_names_states_and_descriptions() {
    let fixture = Fixture::new();
    let lists = fixture.screen().query_descendants();
    let list = lists.match_accessible_role(AccessibleRole::List);
    let list = list.find_first().unwrap();
    assert_eq!(list.accessible_label().unwrap(), "Keys");
    assert_eq!(list.accessible_item_count(), Some(fixture.rows().len()));
    let rows = fixture.rows_in_view();
    assert_eq!(
        rows[0].accessible_label().unwrap(),
        on(
            "Open the window, In every app, Alt+Shift+V",
            "Open the window, In every app, Option+Shift+V"
        )
    );
    assert_eq!(rows[0].accessible_item_selected(), Some(true));
    assert_eq!(rows[1].accessible_item_selected(), Some(false));
    let pause = help::entry("pause").unwrap().text;
    // Outside macOS the key of pause is a character with AltGr, and the warning is read with it.
    let described = rows[1].accessible_description().unwrap();
    assert!(described.starts_with(pause), "{described}");
    assert!(rows[2].accessible_label().unwrap().ends_with(", no key"));
    rows[1].invoke_accessible_default_action();
    wait(1);
    assert_eq!(fixture.list().get_recording(), "global/command/pause");
}

#[test]
fn only_the_rows_in_view_are_built_and_long_words_keep_their_height() {
    let fixture = Fixture::new();
    let row = fixture.rows()[0].clone();
    let rows: Vec<KeyRow> = (0..10_000)
        .map(|at| {
            let mut row = row.clone();
            row.id = format!("global/clip/{at}").into();
            row.help.label = "A label that goes on and on ".repeat(10).into();
            row
        })
        .collect();
    fixture.list().set_rows(ModelRc::new(VecModel::from(rows)));
    wait(1);
    let shown = fixture.rows_in_view();
    assert!(shown.len() < 30, "{}", shown.len());
    assert!(
        shown
            .iter()
            .all(|row| row.size().height == fixture.frame.global::<Theme>().get_row())
    );
    fixture.press(Key::End);
    assert_eq!(fixture.list().get_current(), 9999);
    assert!(fixture.rows_in_view().len() < 30);
}

/// Gives the key of the window to "Skip the next copy", and marks the row that lost it.
fn replace_the_window_key(fixture: &Fixture) {
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    for _ in 0..2 {
        fixture.record("KeyV", false, true, true);
        fixture.release();
    }
    fixture.go_to("global/window");
}

/// Takes the window's key for "Skip the next copy".
fn take_the_window_key(fixture: &Fixture) {
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    for _ in 0..2 {
        fixture.record("KeyV", false, true, true);
        fixture.release();
    }
}

fn hover_word(fixture: &Fixture, row: usize, word: &str) -> LogicalPosition {
    let row = &fixture.rows_in_view()[row];
    let at = row.absolute_position();
    fixture.send(WindowEvent::PointerMoved {
        position: LogicalPosition::new(at.x + 80.0, at.y + row.size().height / 2.0),
    });
    let word = fixture.part(word);
    let (at, size) = (word.absolute_position(), word.size());
    LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0)
}

fn click_at(fixture: &Fixture, position: LogicalPosition) {
    let button = PointerEventButton::Left;
    fixture.send(WindowEvent::PointerMoved { position });
    fixture.send(WindowEvent::PointerPressed { position, button });
    fixture.send(WindowEvent::PointerReleased { position, button });
}

#[test]
fn a_refused_move_shows_on_the_row_that_is_left_without_its_key() {
    let fixture = Fixture::new();
    // The system hands the key to nobody once the window has given it up.
    fixture.app.fake.refuse("set_hotkey");
    take_the_window_key(&fixture);
    assert!(fixture.list().get_message().contains("another program"));
    let window = fixture.rows()[0].clone();
    assert!(window.broken, "{}", window.note);
}

#[test]
fn a_standard_key_by_mouse_opens_the_recorder_in_view() {
    let fixture = Fixture::new();
    // The window loses its key, and then another row is marked, far from it.
    take_the_window_key(&fixture);
    fixture.go_to("global/command/skip-next");
    let standard = fixture.say("keys.standard");
    let at = hover_word(&fixture, 0, &standard);
    click_at(&fixture, at);
    fixture.settle();
    assert_eq!(fixture.list().get_recording(), "global/window");
    assert_eq!(fixture.marked().id, "global/window");
}

#[test]
fn a_second_click_does_not_hit_the_word_that_moved_under_the_pointer() {
    let fixture = Fixture::new();
    let standard = fixture.key("global/window");
    fixture.go_to("global/window");
    fixture.press(Key::Return);
    fixture.record("KeyJ", true, false, true);
    fixture.release();
    // "Remove" moves to where "Standard key" was.
    let word = fixture.say("keys.standard");
    let at = hover_word(&fixture, 0, &word);
    click_at(&fixture, at);
    wait(100);
    click_at(&fixture, at);
    wait(5);
    assert_eq!(fixture.key("global/window"), standard);
}

#[test]
fn a_click_on_another_row_ends_the_recorder() {
    let fixture = Fixture::new();
    fixture.press(Key::Return);
    let row = &fixture.rows_in_view()[2];
    let at = row.absolute_position();
    click_at(&fixture, LogicalPosition::new(at.x + 80.0, at.y + 10.0));
    wait(5);
    assert_eq!(fixture.list().get_recording(), "");
}

#[test]
fn a_quick_second_enter_is_not_recorded_as_the_key() {
    let fixture = Fixture::new();
    // Nobody has Enter.
    fixture.go_to("window/paste");
    fixture.press(Key::Delete);
    fixture.go_to("window/paste-plain");
    fixture.list().invoke_record("window/paste-plain".into());
    wait(5);
    fixture.down("Enter", false, false, false, false);
    fixture.up("Enter");
    assert_eq!(fixture.list().get_recording(), "window/paste-plain");
    assert_eq!(fixture.key("window/paste-plain"), "Shift+Enter");
}

#[test]
fn a_key_that_the_search_field_edits_with_is_taken_with_a_warning() {
    let fixture = Fixture::new();
    fixture.go_to("window/delete");
    fixture.press(Key::Return);
    fixture.record_command("KeyV", false);
    assert!(fixture.list().get_message().contains("text field"));
    fixture.release();
    assert!(note(&fixture, "window/delete").contains("text field"));
}

#[test]
fn the_window_row_says_how_to_open_it_once_its_key_is_removed() {
    let fixture = Fixture::new();
    fixture.press(Key::Delete);
    let said = note(&fixture, "global/window");
    assert!(said.contains("start it again"), "{said}");
}

#[test]
fn a_key_that_cannot_be_released_shows_after_a_refused_move() {
    let fixture = Fixture::new();
    fixture.app.fake.refuse("clear_hotkey");
    take_the_window_key(&fixture);
    assert!(fixture.rows()[0].clone().broken);
    fixture.record("Escape", false, false, false);
    assert!(note(&fixture, "global/window").contains("could not be released"));
}

#[test]
fn a_key_pressed_right_after_the_recorder_opened_is_recorded() {
    let fixture = Fixture::new();
    fixture.go_to("window/preview");
    fixture.tap(Key::Return);
    fixture.record("F7", false, false, false);
    fixture.release();
    assert_eq!(fixture.key("window/preview"), "F7");
}

#[test]
fn a_quick_second_enter_of_the_number_pad_is_not_recorded_either() {
    let fixture = Fixture::new();
    fixture.go_to("window/paste");
    fixture.press(Key::Delete);
    fixture.go_to("window/paste-plain");
    fixture.tap(Key::Return);
    fixture.record("NumpadEnter", false, false, false);
    fixture.up("NumpadEnter");
    assert_eq!(fixture.key("window/paste-plain"), "Shift+Enter");
}

#[test]
fn a_key_that_does_nothing_says_so_before_any_warning() {
    let fixture = Fixture::new();
    let keys = on("Ctrl+V", "Cmd+V");
    fixture.set(|settings| {
        settings.keys.bind("delete", Some(keys)).unwrap();
        settings.command_hotkeys = vec![hotkey("pause", keys)];
    });
    let said = note(&fixture, "window/delete");
    assert!(said.contains("does nothing here"), "{said}");
}

#[test]
fn a_red_row_without_a_key_offers_remove_to_the_mouse() {
    let fixture = Fixture::new();
    let same = |command: &str| hotkey(command, "Ctrl+Alt+F1");
    let both = vec![same("pause"), same("skip-next")];
    fixture.set(|settings| settings.command_hotkeys = both);
    let row = fixture.rows()[2].clone();
    assert!(row.broken && row.key.is_empty(), "{} {}", row.key, row.note);
    let remove = fixture.say("keys.remove");
    let at = hover_word(&fixture, 2, &remove);
    click_at(&fixture, at);
    assert_eq!(note(&fixture, "global/command/skip-next"), "");
}

#[test]
fn a_key_of_the_system_is_refused_while_it_is_held() {
    let fixture = Fixture::new();
    fixture.go_to("window/delete");
    fixture.press(Key::Return);
    fixture.record("F4", false, true, false);
    assert!(fixture.list().get_refused());
    fixture.release();
    assert_eq!(fixture.key("window/delete"), "Delete");
}

#[test]
fn every_key_that_corrects_the_search_is_warned_about() {
    use hoardling::keymap::Warning::Field;
    let held = on("Ctrl", "Cmd");
    let mut silent = Vec::new();
    for keys in [
        "Backspace",
        "Delete",
        "Left",
        "Right",
        "Shift+Z",
        "Shift+Left",
    ] {
        let chord = match keys.strip_prefix("Shift+") {
            Some(key) => on("Ctrl+Shift+", "Shift+Cmd+").to_string() + key,
            None => format!("{held}+{keys}"),
        };
        if keymap::window_warning("keep", &chord) != Some(Field) {
            silent.push(chord);
        }
    }
    assert!(silent.is_empty(), "{silent:?}");
}

#[test]
fn the_window_row_stays_in_a_narrowed_list_when_it_loses_its_key() {
    let fixture = Fixture::new();
    let keys = fixture.key("global/window");
    fixture.search(&keys);
    fixture.press(Key::Delete);
    assert!(note(&fixture, "global/window").contains("start it again"));
}

#[test]
fn a_refused_editing_key_leads_to_no_other_editing_key() {
    let fixture = Fixture::new();
    fixture.go_to("window/delete");
    fixture.press(Key::Return);
    fixture.record("Backspace", false, false, false);
    let said = fixture.list().get_message();
    assert!(said.ends_with("Choose another key."), "{said}");
    assert!(!said.contains("Ctrl") && !said.contains("Cmd"), "{said}");
}

#[test]
fn the_window_row_says_how_to_open_it_after_the_screen_was_left() {
    let fixture = Fixture::new();
    fixture.press(Key::Delete);
    fixture.leave();
    fixture.open_at("");
    let said = note(&fixture, "global/window");
    assert!(said.contains("start it again"), "{said}");
}

#[test]
fn the_footer_says_what_the_keys_do_to_the_marked_row() {
    let fixture = Fixture::new();
    assert_eq!(fixture.footer(), ["change the keys", "remove", "back"]);
    fixture.press(Key::Delete);
    assert_eq!(
        fixture.footer(),
        ["change the keys", "standard key", "back"]
    );
    fixture.go_to("global/command/skip-next");
    assert_eq!(fixture.footer(), ["change the keys", "back"]);
    fixture.press(Key::Return);
    assert_eq!(fixture.footer(), ["leave as it is"]);
    fixture.record("Escape", false, false, false);
    assert_eq!(fixture.footer(), ["change the keys", "back"]);

    // Delete and the others work on the row only while the keyboard is there.
    fixture.search("window");
    fixture.frame.invoke_focus_search();
    wait(5);
    assert_eq!(fixture.footer(), ["change the keys", "back"]);
    fixture.press(Key::DownArrow);
    fixture.press(Key::UpArrow);
    assert_eq!(
        fixture.footer(),
        ["change the keys", "standard key", "back"]
    );
}

/// The settings as the next start reads them.
fn on_disk(fixture: &Fixture) -> Settings {
    Settings::load(fixture.app.dir.path()).settings
}

#[test]
fn a_new_hotkey_works_at_once_and_after_the_next_start() {
    let fixture = Fixture::new();
    fixture.go_to("global/window");
    fixture.press(Key::Return);
    fixture.record("KeyH", true, true, false);
    fixture.release();
    assert!(fixture.registered().contains(&"Ctrl+Alt+H".into()));
    assert_eq!(on_disk(&fixture).hotkey, "Ctrl+Alt+H");

    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    fixture.record("F9", true, false, true);
    fixture.release();
    assert!(fixture.registered().contains(&"Ctrl+Shift+F9".into()));
    let saved = on_disk(&fixture).command_hotkeys;
    assert!(saved.contains(&hotkey("skip-next", "Ctrl+Shift+F9")));
    // The others are as they were.
    assert!(saved.contains(&hotkey("pause", "Ctrl+Alt+P")));

    fixture.go_to("window/preview");
    fixture.press(Key::Return);
    fixture.record("F7", false, false, false);
    fixture.release();
    assert_eq!(on_disk(&fixture).keys.chord("preview"), "F7");
}

#[test]
fn no_key_at_all_is_saved_too() {
    let fixture = Fixture::new();
    fixture.press(Key::Delete);
    assert_eq!(on_disk(&fixture).hotkey, "");
    fixture.go_to("global/command/pause");
    fixture.press(Key::Delete);
    fixture.go_to("window/paste");
    fixture.press(Key::Delete);
    let saved = on_disk(&fixture);
    let mut left = saved.command_hotkeys.iter();
    assert!(!left.any(|hotkey| hotkey.command == "pause"));
    assert_eq!(saved.keys.chord("paste"), "");
    let mut registered = fixture.registered();
    registered.sort();
    let others = ["F1", "F2", "F5", "F6"].map(|key| format!("Ctrl+Shift+{key}"));
    assert_eq!(registered, others);
}

#[test]
fn every_row_that_lost_its_keys_is_saved_too() {
    let fixture = Fixture::new();
    take_the_window_key(&fixture);
    let saved = on_disk(&fixture);
    let standard = Settings::default().hotkey;
    assert_eq!(saved.hotkey, "");
    assert!(
        saved
            .command_hotkeys
            .contains(&hotkey("skip-next", &standard))
    );

    // A clip gives its keys to a command.
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    for _ in 0..2 {
        fixture.record("F5", true, false, true);
        fixture.release();
    }
    let group = HotkeyTarget::Group(fixture.group);
    assert_eq!(fixture.stored(), [("Ctrl+Shift+F6".to_string(), group)]);
    assert!(note(&fixture, &fixture.clip_row()).contains("Skip the next copy"));

    // And takes those of the group.
    fixture.go_to(&fixture.clip_row());
    fixture.press(Key::Return);
    for _ in 0..2 {
        fixture.record("F6", true, false, true);
        fixture.release();
    }
    let clip = HotkeyTarget::Clip(fixture.clip);
    assert_eq!(fixture.stored(), [("Ctrl+Shift+F6".to_string(), clip)]);
    assert_eq!(fixture.key(&fixture.group_row()), "");
    let mut registered = fixture.registered().into_iter();
    assert!(registered.any(|keys| keys == "Ctrl+Shift+F6"));
}

#[test]
fn a_hotkey_that_cannot_be_saved_is_told_and_does_not_stay() {
    let fixture = Fixture::new();
    fixture.go_to(&fixture.clip_row());
    fixture.press(Key::Return);
    let clip = fixture.clip;
    // The list does not know yet that the clip is gone.
    fixture.app.view.send(Job::With(Box::new(move |store| {
        store.delete(&[clip]).unwrap();
        Box::new(|_| {})
    })));
    fixture.record("F9", true, false, true);
    fixture.release();
    let told = fixture.told();
    assert!(told.contains("could not be saved"), "{told}");
    assert!(!fixture.registered().contains(&"Ctrl+Shift+F9".into()));

    // The settings say it too.
    let path = fixture.app.dir.path().join("settings.toml");
    let _ = std::fs::remove_file(&path);
    std::fs::create_dir(path).unwrap();
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    fixture.record("F9", true, false, true);
    fixture.release();
    let told = fixture.told();
    assert!(told.contains("could not be saved"), "{told}");
}

#[test]
fn the_screen_opens_at_the_row_that_is_meant() {
    let fixture = Fixture::new();
    let clip = format!("clip {}", fixture.clip.0);
    let group = format!("group {}", fixture.group.0);
    for (at, id) in [
        ("hotkey", "global/window".to_string()),
        ("command-hotkeys", "global/command/pause".into()),
        ("skip-next", "global/command/skip-next".into()),
        (clip.as_str(), fixture.clip_row()),
        (group.as_str(), fixture.group_row()),
        ("quit", "global/command/quit".into()),
        ("win-v", "global/window".into()),
    ] {
        fixture.leave();
        fixture.open_at(at);
        assert_eq!(fixture.marked().id, id, "{at}");
        let mut rows = fixture.rows_in_view().into_iter();
        let row = rows.find(|row| row.accessible_item_selected() == Some(true));
        let end = row.map(|row| row.absolute_position().y + row.size().height);
        assert!(end.is_some_and(|end| end <= fixture.bottom()), "{at}");
    }
    fixture.leave();
    fixture.open_at("keys");
    assert!(fixture.marked().id.starts_with("window/"));
}

#[test]
fn the_search_field_leads_into_the_list() {
    let fixture = Fixture::new();
    fixture.type_text("template");
    assert!(fixture.frame.get_searching());
    assert_eq!(fixture.rows().len(), 2);
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.marked().id, "global/command/make-template");
    assert!(!fixture.frame.get_searching());

    fixture.frame.invoke_focus_search();
    wait(5);
    fixture.press(Key::Return);
    let recording = fixture.list().get_recording();
    assert_eq!(recording, "global/command/make-template");
    assert!(!fixture.frame.get_searching());
    fixture.record("F9", true, false, true);
    fixture.release();
    assert_ne!(fixture.key("global/command/make-template"), "");
}

/// Runs a command on the clip on top.
fn run_in_the_clips(fixture: &Fixture, id: &str) {
    fixture.leave();
    fixture.app.select(0);
    assert!(fixture.app.view.run(id, false), "{id}");
}

#[test]
fn a_clip_gets_its_hotkey_from_the_list_of_clips() {
    let fixture = Fixture::new();
    // One that has a hotkey keeps it until there is another.
    run_in_the_clips(&fixture, "clip-hotkey");
    fixture.until(|| fixture.app.view.shown() == Screen::Keys);
    fixture.settle();
    assert_eq!(fixture.list().get_recording(), fixture.clip_row().as_str());
    let old = on("Ctrl+Shift+F5", "Control+Shift+F5");
    assert_eq!(fixture.key(&fixture.clip_row()), old);
    fixture.press(Key::Escape);
    assert_eq!(fixture.app.view.shown(), Screen::Keys);
    assert_eq!(fixture.key(&fixture.clip_row()), old);

    fixture.change_history(|store| {
        store.add(&capture("Kind regards, Juno Falk")).unwrap();
    });
    run_in_the_clips(&fixture, "clip-hotkey");
    fixture.until(|| fixture.app.view.shown() == Screen::Keys);
    fixture.settle();
    let row = fixture.marked();
    assert_eq!(row.help.label, "Paste “Kind regards, Juno Falk”");
    assert_eq!(row.key, "");
    assert_eq!(fixture.list().get_recording(), row.id);
    fixture.record("KeyJ", true, true, false);
    fixture.release();
    assert_eq!(fixture.list().get_recording(), "");
    let keys = "Ctrl+Alt+J".to_string();
    assert!(fixture.registered().contains(&keys));
    assert!(fixture.stored().iter().any(|(held, _)| *held == keys));
    assert_eq!(fixture.marked().help.label, row.help.label);
}

#[test]
fn a_group_gets_its_hotkey_after_the_question_for_which_one() {
    let fixture = Fixture::new();
    fixture.change_history(|store| {
        store.add_group(None, "Recipes").unwrap();
    });
    run_in_the_clips(&fixture, "group-hotkey");
    fixture.until(|| fixture.app.view.shown() == Screen::Commands);
    fixture.settle();
    fixture.search("rec");
    fixture.settle();
    fixture.press(Key::Return);
    fixture.until(|| fixture.app.view.shown() == Screen::Keys);
    fixture.settle();
    let row = fixture.marked();
    assert_eq!(row.help.label, "Open the group “Recipes”");
    assert_eq!(fixture.list().get_recording(), row.id);
    fixture.record("KeyG", true, true, false);
    fixture.release();
    let mut stored = fixture.stored().into_iter();
    let owner = stored.find(|(keys, _)| keys == "Ctrl+Alt+G").unwrap().1;
    assert!(matches!(owner, HotkeyTarget::Group(id) if id != fixture.group));
}

#[test]
fn the_recorder_ends_with_the_window_and_with_the_screen() {
    let fixture = Fixture::new();
    fixture.press(Key::Return);
    fixture.record("ControlLeft", true, false, false);
    fixture.leave();
    assert_eq!(fixture.list().get_recording(), "");

    fixture.open_at("");
    fixture.press(Key::Return);
    fixture.app.view.close();
    assert_eq!(fixture.list().get_recording(), "");
    assert!(!fixture.app.view.on_press(Press::default(), false));
}

#[test]
fn an_escape_that_ends_the_recorder_leaves_the_screen_open() {
    let fixture = Fixture::new();
    fixture.press(Key::Return);
    fixture.record("Escape", false, false, false);
    fixture.down("Escape", false, false, false, true);
    fixture.up("Escape");
    fixture.settle();
    assert_eq!(fixture.app.view.shown(), Screen::Keys);
    fixture.press(Key::Escape);
    assert_eq!(fixture.app.view.shown(), Screen::Clips);
}

#[test]
fn a_hotkey_of_hoardling_can_be_recorded() {
    let fixture = Fixture::new();
    fixture.go_to("global/command/skip-next");
    fixture.press(Key::Return);
    fixture.app.view.on_event(HOTKEY);
    fixture.settle();
    assert!(fixture.app.view.is_open());
    assert!(fixture.list().get_replaceable());
    fixture.app.view.on_event(HOTKEY);
    fixture.settle();
    assert_eq!(fixture.key("global/window"), "");
    assert_ne!(fixture.key("global/command/skip-next"), "");
}

#[test]
fn the_open_screen_shows_what_was_lost_in_sleep() {
    let fixture = Fixture::new();
    fixture.app.fake.refuse("set_hotkey");
    fixture.app.view.on_woke();
    fixture.settle();
    assert!(fixture.rows()[0].broken);
    fixture.app.fake.refuse_nothing();
    fixture.app.view.on_woke();
    fixture.settle();
    assert!(!fixture.rows()[0].broken);
}

// The clips of the next history can have the same numbers.
#[test]
fn no_clip_stays_in_the_list_when_the_history_is_closed() {
    let fixture = Fixture::new();
    fixture.change_history(|store| {
        store.add(&capture("Kind regards, Juno Falk")).unwrap();
    });
    run_in_the_clips(&fixture, "clip-hotkey");
    fixture.until(|| fixture.app.view.shown() == Screen::Keys);
    fixture.settle();
    assert_ne!(fixture.list().get_recording(), "");
    let closed = Job::Reopen(Box::new(|| (None, Box::new(|_| {}))));
    fixture.app.view.send(closed);
    wait(1);
    assert_eq!(fixture.list().get_recording(), "");
    let labels = fixture.rows().into_iter().map(|row| row.help.label);
    let own: Vec<_> = labels.filter(|label| label.contains("regards")).collect();
    assert_eq!(own, [""; 0]);
    // It has a hotkey, which counts until there is another history.
    assert_eq!(
        fixture.row(&fixture.clip_row()).help.label,
        "Paste “a clip”"
    );
}

#[test]
fn another_language_changes_the_words_of_the_open_screen() {
    let fixture = Fixture::new();
    fixture.press(Key::Delete);
    fixture.set(|settings| settings.language = "de".into());
    let list = fixture.list();
    assert_eq!(list.get_words().none, "keine Taste");
    let window = fixture.row("global/window");
    assert_eq!(window.help.label, "Fenster öffnen");
    assert!(
        window.note.contains("starten Sie es erneut"),
        "{}",
        window.note
    );
    let hint = fixture.frame.global::<Frame>().get_hint();
    assert_eq!(hint, fixture.say("screens.keys"));
    assert_ne!(hint, "Find a command");
}

struct Canvas(Rc<MinimalSoftwareWindow>);

impl Platform for Canvas {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }

    /// Without this, a pause would last as long as the real clock says.
    fn duration_since_start(&self) -> Duration {
        WAITED.get()
    }
}

fn canvas() -> Rc<MinimalSoftwareWindow> {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Canvas(screen.clone()))).unwrap();
    desk::has_platform();
    screen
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

#[test]
fn the_note_about_a_key_that_does_not_work_is_red() {
    let screen = canvas();
    let fixture = Fixture::new();
    screen.set_size(PhysicalSize::new(720, 440));
    fixture
        .frame
        .global::<Theme>()
        .set_wanted(ColorScheme::Light);
    let red = |broken: bool| {
        let rows = fixture.list().get_rows();
        let mut row = rows.row_data(1).unwrap();
        row.note = "This key does not work.".into();
        row.broken = broken;
        rows.set_row_data(1, row);
        wait(1);
        let pixels = draw(&screen);
        let red = |p: &&Rgb8Pixel| p.r > 140 && p.g < 60 && p.b > 30 && p.b < 90;
        pixels.iter().filter(red).count()
    };
    let plain = red(false);
    assert!(red(true) > plain + 20);
}

fn save(screen: &MinimalSoftwareWindow, path: PathBuf) {
    let size = screen.size();
    let pixels = draw(screen);
    let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    let file = std::fs::File::create(path).unwrap();
    let mut picture = png::Encoder::new(file, size.width, size.height);
    picture.set_color(png::ColorType::Rgb);
    let mut picture = picture.write_header().unwrap();
    picture.write_image_data(&bytes).unwrap();
}

/// PICTURES=<folder> cargo test -p hoardling --test keys_screen -- --ignored
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    std::fs::create_dir_all(&folder).unwrap();
    let screen = canvas();

    type Set = fn(&Fixture);
    let states: [(&str, &str, u32, u32, Set); 17] = [
        ("clips", "en", 720, 440, |f| f.go_to(&f.group_row())),
        ("replaced", "en", 720, 440, |f| replace_the_window_key(f)),
        ("german-replaced", "de", 720, 440, |f| {
            replace_the_window_key(f)
        }),
        ("rest", "en", 720, 440, |_| ()),
        ("window-keys", "en", 720, 440, |f| f.go_to("window/paste")),
        ("hover", "en", 720, 440, |f| {
            let y = row_middle(f, 1);
            let position = LogicalPosition::new(200.0, y);
            f.send(WindowEvent::PointerMoved { position });
            wait(600);
        }),
        ("recording", "en", 720, 440, |f| {
            f.go_to("global/command/pause");
            f.press(Key::Return);
            f.record("ControlLeft", true, false, false);
        }),
        ("taken", "en", 720, 440, |f| {
            f.go_to("global/command/skip-next");
            f.press(Key::Return);
            f.record("KeyP", true, true, false);
            f.release();
        }),
        ("altgr", "en", 720, 440, |f| {
            f.go_to("global/command/skip-next");
            f.press(Key::Return);
            f.record("KeyE", true, true, false);
            f.release();
        }),
        ("searched", "en", 720, 440, |f| {
            f.search("paste");
        }),
        ("empty", "en", 720, 440, |f| {
            f.search("zz");
        }),
        ("german-narrow", "de", 480, 260, |f| {
            f.go_to("global/command/skip-next");
            f.press(Key::Return);
            f.record("KeyP", true, true, false);
            f.release();
        }),
        ("german", "de", 720, 440, |f| f.go_to("global/command/quit")),
        ("german-stuck", "de", 480, 340, |f| {
            f.app.fake.refuse("clear_hotkey");
            take_the_window_key(f);
            f.record("Escape", false, false, false);
            f.go_to("global/window");
        }),
        ("german-field", "de", 480, 260, |f| {
            f.go_to("window/delete");
            f.press(Key::Return);
            f.record_command("KeyV", false);
            f.release();
        }),
        ("german-editing", "de", 480, 260, |f| {
            f.go_to("window/delete");
            f.press(Key::Return);
            f.record("Tab", false, false, false);
        }),
        ("german-no-window-key", "de", 480, 260, |f| {
            f.press(Key::Delete);
        }),
    ];
    for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
        for scale in [1, 2] {
            for (name, language, width, height, set) in states {
                let fixture = Fixture::in_language(language);
                let scale_factor = scale as f32;
                fixture.send(WindowEvent::ScaleFactorChanged { scale_factor });
                screen.set_size(PhysicalSize::new(width * scale, height * scale));
                fixture.frame.global::<Theme>().set_wanted(scheme);
                wait(1);
                set(&fixture);
                wait(1);
                save(
                    &screen,
                    folder.join(format!("{name}-{theme}-{scale}00.png")),
                );
            }
        }
    }
}
