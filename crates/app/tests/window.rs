// Many texts here have one match.
#![allow(clippy::single_range_in_vec_init)]

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use hoardling::cues::{hints, key_hint, primary, row_keys, spans, wrap_code};
use hoardling::direction::is_rtl;
use hoardling::keymap::Keymap;
use hoardling::lang::Lang;
use hoardling::settings::{EnterDoes, Settings};
use hoardling::{
    ClipRow, Clips, Frame, KeyHint, LookName, MainWindow, Palette, PreviewData, PreviewFile,
    PreviewKind, Screen, Theme, hands, shape,
};
use i_slint_backend_testing::{AccessibleLiveness, AccessibleRole, ElementHandle, ElementQuery};
use i_slint_core::input::{InternalKeyEvent, KeyEventType};
use slint::language::ColorScheme;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{
    Color, ComponentHandle, Image, LogicalPosition, LogicalSize, Model, ModelRc, ModelTracker,
    Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel,
};

#[derive(Debug, PartialEq)]
enum Call {
    Search(String),
    Chosen(i32, bool),
    Removed(i32),
    Command(String),
    Dismissed,
}

struct Fixture {
    window: MainWindow,
    keys: Keymap,
    calls: Rc<RefCell<Vec<Call>>>,
}

impl Fixture {
    fn new(rows: Vec<ClipRow>) -> Self {
        Self::with_keys(rows, Keymap::default())
    }

    fn with_keys(rows: Vec<ClipRow>, keys: Keymap) -> Self {
        i_slint_backend_testing::init_no_event_loop();
        let window = MainWindow::new().unwrap();
        window.set_rows(ModelRc::new(VecModel::from(rows)));
        window.set_row_keys(row_keys(&keys));
        window.set_settings(key_hint("settings", "", &keys));
        window.global::<Clips>().on_wrap_code(wrap_code);
        window.global::<Clips>().on_backwards(shape::backwards);

        let weak = window.as_weak();
        let map = keys.clone();
        window.on_key(move |text, held, repeated| {
            let window = weak.unwrap();
            let on_clips = window.global::<Frame>().get_shown() == Screen::Clips;
            let run = |id: &str| shape::run(&window, id);
            on_clips && hands::take(&window, &text, &held, repeated)
                || map.pressed(&text, &held).is_some_and(run)
        });

        let calls = Rc::new(RefCell::new(Vec::new()));
        let log = calls.clone();
        window
            .global::<Clips>()
            .on_search(move |query| log.borrow_mut().push(Call::Search(query.into())));
        let log = calls.clone();
        window
            .global::<Clips>()
            .on_chosen(move |index, plain| log.borrow_mut().push(Call::Chosen(index, plain)));
        let log = calls.clone();
        window
            .global::<Clips>()
            .on_removed(move |index| log.borrow_mut().push(Call::Removed(index)));
        let log = calls.clone();
        window
            .global::<Clips>()
            .on_command(move |id| log.borrow_mut().push(Call::Command(id.into())));
        let log = calls.clone();
        window.on_dismissed(move || log.borrow_mut().push(Call::Dismissed));

        window.show().unwrap();
        let fixture = Self {
            window,
            keys,
            calls,
        };
        fixture.send(WindowEvent::WindowActiveChanged(true));
        fixture
    }

    fn send(&self, event: WindowEvent) {
        self.window.window().dispatch_event(event);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.send(WindowEvent::KeyPressed { text: text.clone() });
        self.send(WindowEvent::KeyReleased { text });
    }

    fn press_with(&self, modifier: Key, key: Key) {
        self.send(WindowEvent::KeyPressed {
            text: modifier.into(),
        });
        self.press(key);
        self.send(WindowEvent::KeyReleased {
            text: modifier.into(),
        });
    }

    /// The first press and `times` repeats.
    fn hold(&self, key: Key, times: usize) {
        let text = SharedString::from(key);
        self.send(WindowEvent::KeyPressed { text: text.clone() });
        for _ in 0..times {
            self.send(WindowEvent::KeyPressRepeated { text: text.clone() });
        }
        self.send(WindowEvent::KeyReleased { text });
    }

    fn type_text(&self, text: &str) {
        for letter in text.chars() {
            self.press(letter);
        }
    }

    fn scroll(&self, x: f32, y: f32, by: f32) {
        self.send(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(x, y),
            delta_x: 0.0,
            delta_y: by,
        });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(1));
    }

    fn top_of(&self, label: &str) -> f32 {
        let mut found = ElementHandle::find_by_accessible_label(&self.window, label);
        let element = found.next().unwrap_or_else(|| panic!("no {label}"));
        element.absolute_position().y
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.take()
    }

    /// As the app does it.
    fn show_keys(&self) {
        self.window.set_keys(self.hints());
        let english = Lang::new("en", &[]);
        let paste = primary(None, &self.picked(), &self.settings(), &english);
        self.window.global::<Clips>().set_primary(paste);
    }

    fn texts(&self) -> Vec<String> {
        self.show_keys();
        self.with_role(AccessibleRole::Text)
            .iter()
            .filter_map(|text| text.accessible_label())
            .map(String::from)
            .collect()
    }

    fn set_rows(&self, rows: Vec<ClipRow>) {
        self.window.set_rows(ModelRc::new(VecModel::from(rows)));
    }

    fn hints(&self) -> ModelRc<KeyHint> {
        self.hints_with(&self.settings())
    }

    fn hints_with(&self, settings: &Settings) -> ModelRc<KeyHint> {
        let searches = !self.window.get_query().is_empty();
        let english = Lang::new("en", &[]);
        hints(
            &self.picked(),
            searches,
            LookName::Sheet,
            settings,
            &english,
        )
    }

    fn settings(&self) -> Settings {
        Settings {
            keys: self.keys.clone(),
            ..Settings::default()
        }
    }

    fn picked(&self) -> Vec<ClipRow> {
        let open = self.window.get_selected() as usize;
        let rows = self.window.get_rows();
        let rows = rows.iter().enumerate();
        let picked = rows.filter(|(at, row)| row.marked || *at == open);
        picked.map(|(_, row)| row).collect()
    }

    /// What the footer offers.
    fn actions(&self) -> String {
        let hints = self.hints();
        let actions = hints.iter().map(|hint| hint.action);
        actions.collect::<Vec<_>>().join(", ")
    }

    fn with_role(&self, role: AccessibleRole) -> Vec<ElementHandle> {
        ElementQuery::from_root(&self.window)
            .match_accessible_role(role)
            .find_all()
    }

    /// How far down the rows are that show the digit of their key.
    fn numbers(&self) -> Vec<f32> {
        let clips = self.window.global::<Clips>();
        if !(clips.get_control_held() && clips.get_numbered()) {
            return Vec::new();
        }
        let shown = clips.get_first_row() as usize..=clips.get_last_row() as usize;
        let has_key = |index: usize| {
            shown.contains(&index)
                && (clips.get_row_keys())
                    .row_data(index - shown.start())
                    .is_some_and(|key| !key.is_empty())
        };
        let rows = self.built_rows().into_iter();
        rows.filter(|row| has_key(row.accessible_item_index().unwrap()))
            .map(|row| row.absolute_position().y)
            .collect()
    }

    /// From where to where the list goes.
    fn list(&self) -> (f32, f32) {
        let list = &self.with_role(AccessibleRole::List)[0];
        let top = list.absolute_position().y;
        (top, top + list.size().height)
    }

    fn open(&self, screen: Screen) {
        self.window.global::<Frame>().set_shown(screen);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(1));
    }

    fn key_down(&self, key: Key) {
        self.send(WindowEvent::KeyPressed { text: key.into() });
    }

    fn key_up(&self, key: Key) {
        self.send(WindowEvent::KeyReleased { text: key.into() });
    }

    fn heard(&self) -> String {
        let found = ElementHandle::find_by_element_id(&self.window, "MainWindow::spoken");
        let found: Vec<_> = found.collect();
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].accessible_live_region(),
            Some(AccessibleLiveness::Polite)
        );
        found[0].accessible_label().unwrap().into()
    }

    fn click(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        self.send(WindowEvent::PointerPressed { position, button });
        self.send(WindowEvent::PointerReleased { position, button });
    }

    /// As before each of the next pictures, which nobody draws here.
    fn draw(&self) {
        for _ in 0..2 {
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(16));
            self.built_rows();
        }
    }

    fn built_rows(&self) -> Vec<ElementHandle> {
        self.with_role(AccessibleRole::ListItem)
    }
}

const LOOKS: [LookName; 6] = [
    LookName::Sheet,
    LookName::Menu,
    LookName::Workbench,
    LookName::Glide,
    LookName::Still,
    LookName::Inset,
];

fn clips(count: usize) -> Vec<ClipRow> {
    (1..=count)
        .map(|n| ClipRow {
            id: n.to_string().into(),
            age: "3".into(),
            age_unit: "m".into(),
            spoken_age: "3 minutes ago".into(),
            line: format!("clip {n}").into(),
            ..Default::default()
        })
        .collect()
}

#[test]
fn typing_searches() {
    let fixture = Fixture::new(clips(3));
    fixture.type_text("ab");
    assert_eq!(
        fixture.calls(),
        [Call::Search("a".into()), Call::Search("ab".into())]
    );
    assert_eq!(fixture.window.get_query(), "ab");
}

#[test]
fn enter_chooses_selected() {
    let fixture = Fixture::new(clips(3));
    fixture.press(Key::DownArrow);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), [Call::Chosen(1, false)]);
}

#[test]
fn shift_enter_chooses_plain() {
    let fixture = Fixture::new(clips(3));
    fixture.press_with(Key::Shift, Key::Return);
    assert_eq!(fixture.calls(), [Call::Chosen(0, true)]);
}

#[test]
fn enter_does_nothing_without_a_clip() {
    let fixture = Fixture::new(Vec::new());
    fixture.press(Key::Return);
    fixture.press(Key::Delete);

    fixture
        .window
        .set_rows(ModelRc::new(VecModel::from(clips(2))));
    fixture.window.set_selected(2);
    fixture.press(Key::Return);
    fixture.press(Key::Delete);
    assert_eq!(fixture.calls(), []);
}

#[test]
fn arrows_stop_at_both_ends() {
    let fixture = Fixture::new(clips(3));
    fixture.press(Key::UpArrow);
    assert_eq!(fixture.window.get_selected(), 0);
    for _ in 0..5 {
        fixture.press(Key::DownArrow);
    }
    assert_eq!(fixture.window.get_selected(), 2);
}

#[test]
fn pages_and_both_ends_are_one_key_away() {
    let fixture = Fixture::new(clips(1000));
    let selected = || fixture.window.get_selected();
    fixture.press(Key::PageDown);
    let page = selected();
    assert!((8..13).contains(&page), "{page} rows");
    fixture.press(Key::PageDown);
    assert_eq!(selected(), 2 * page);
    fixture.press(Key::PageUp);
    assert_eq!(selected(), page);

    // Slint says Control for Cmd on macOS.
    let (first, last) = if cfg!(target_os = "macos") {
        (Key::UpArrow, Key::DownArrow)
    } else {
        (Key::Home, Key::End)
    };
    fixture.press_with(Key::Control, last);
    assert_eq!(selected(), 999);
    fixture.press(Key::PageDown);
    assert_eq!(selected(), 999);
    fixture.press_with(Key::Control, first);
    assert_eq!(selected(), 0);
}

#[test]
fn home_and_end_move_in_the_search() {
    let fixture = Fixture::new(clips(3));
    fixture.window.set_selected(1);
    let go = |held: bool, key: Key| match held {
        true => fixture.press_with(Key::Control, key),
        false => fixture.press(key),
    };
    // Slint says Control for Cmd on macOS. Elsewhere Control goes to the end of a word, and here that is
    // the same. On macOS, Home and End do nothing in a text field.
    let mut ways = vec![(true, Key::LeftArrow, Key::RightArrow)];
    if !cfg!(target_os = "macos") {
        ways.push((false, Key::Home, Key::End));
    }
    for (held, start, end) in ways {
        fixture.window.set_query("".into());
        fixture.type_text("bc");
        go(held, start);
        fixture.type_text("a");
        go(held, end);
        fixture.type_text("d");
        assert_eq!(fixture.window.get_query(), "abcd");
        assert_eq!(fixture.window.get_selected(), 1);
    }
}

#[test]
fn keys_can_be_changed() {
    let mut keys = Keymap::default();
    keys.bind("down", Some("F2")).unwrap();
    keys.bind("delete", None).unwrap();
    keys.bind("paste", Some("Ctrl+Insert")).unwrap();
    let fixture = Fixture::with_keys(clips(3), keys);

    fixture.press(Key::F2);
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.window.get_selected(), 1);
    fixture.press(Key::Delete);
    fixture.press(Key::Return);
    assert_eq!(fixture.calls(), []);

    fixture.show_keys();
    let paste = if cfg!(target_os = "macos") {
        Key::Meta
    } else {
        Key::Control
    };
    let buttons = fixture.with_role(AccessibleRole::Button);
    let key_of = |label: &str| {
        let button = buttons
            .iter()
            .find(|button| button.accessible_label().is_some_and(|l| l == label))?;
        button.accessible_description()
    };
    assert!(key_of("Paste").unwrap().starts_with("Ctrl+Insert "));
    assert_eq!(key_of("Remove"), None);
    fixture.press_with(paste, Key::Insert);
    assert_eq!(fixture.calls(), [Call::Chosen(1, false)]);
}

#[test]
fn only_a_person_moves_the_selection() {
    let fixture = Fixture::new(clips(3));
    let moves = Rc::new(RefCell::new(Vec::new()));
    let log = moves.clone();
    fixture
        .window
        .global::<Clips>()
        .on_moved(move |index, held| {
            log.borrow_mut().push((index, held.shift, held.control));
        });

    fixture.press(Key::DownArrow);
    fixture.press_with(Key::Shift, Key::DownArrow);
    fixture.press(Key::DownArrow);
    assert_eq!(
        moves.take(),
        [(1, false, false), (2, true, false), (2, false, false)]
    );

    let click = |row: usize| fixture.built_rows()[row].mock_single_click(PointerEventButton::Left);
    fixture.send(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    click(0);
    click(0);
    fixture.send(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    click(1);
    assert_eq!(
        moves.take(),
        [(0, false, true), (0, false, true), (1, false, false)]
    );

    fixture.window.set_selected(2);
    fixture
        .window
        .set_rows(ModelRc::new(VecModel::from(clips(2))));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    assert_eq!(moves.take(), []);
}

#[test]
fn several_clips_can_be_selected() {
    let mut rows = clips(4);
    rows[1].marked = true;
    rows[2].marked = true;
    let fixture = Fixture::new(rows);
    fixture.window.set_selected(2);
    let selected = fixture.built_rows().into_iter();
    let selected: Vec<_> = selected.map(|row| row.accessible_item_selected()).collect();
    assert_eq!(selected, [false, true, true, false].map(Some));
}

#[test]
fn the_size_of_the_preview_is_known() {
    let fixture = Fixture::new(clips(1));
    let resized = Rc::new(RefCell::new(0));
    let count = resized.clone();
    fixture
        .window
        .on_preview_resized(move || *count.borrow_mut() += 1);
    let before = (
        fixture.window.get_preview_width(),
        fixture.window.get_preview_height(),
    );
    assert!(before.0 > 300.0 && before.1 > 200.0, "{before:?}");

    fixture.send(WindowEvent::Resized {
        size: slint::LogicalSize::new(900.0, 600.0),
    });
    assert!(fixture.window.get_preview_width() > before.0);
    assert!(fixture.window.get_preview_height() > before.1);
    assert!(resized.take() > 0);

    let (width, height) = (
        fixture.window.get_preview_width(),
        fixture.window.get_preview_height(),
    );
    fixture.send(WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    assert_eq!(fixture.window.get_preview_width(), 2.0 * width);
    assert_eq!(fixture.window.get_preview_height(), 2.0 * height);

    // The size of a window that was never shown.
    fixture.send(WindowEvent::Resized {
        size: slint::LogicalSize::new(0.0, 0.0),
    });
    assert_eq!(fixture.window.get_preview_width(), 0.0);
    assert_eq!(fixture.window.get_preview_height(), 0.0);
}

#[test]
fn an_image_keeps_its_pixels() {
    let fixture = Fixture::new(clips(1));
    let shown = |width, height| {
        let pixels = SharedPixelBuffer::<Rgb8Pixel>::new(width, height);
        fixture.window.set_preview(PreviewData {
            kind: PreviewKind::Image,
            image: Image::from_rgb8(pixels),
            ..Default::default()
        });
        let mut found = ElementHandle::find_by_accessible_label(&fixture.window, "Copied image");
        let size = found.next().unwrap().size();
        let scale = fixture.window.window().scale_factor();
        (size.width * scale, size.height * scale)
    };
    for scale_factor in [1.0, 2.0] {
        fixture.send(WindowEvent::ScaleFactorChanged { scale_factor });
        assert_eq!(shown(64, 40), (64.0, 40.0));

        let room = (
            fixture.window.get_preview_width(),
            fixture.window.get_preview_height(),
        );
        assert_eq!(shown(room.0 as u32, room.1 as u32), room);
        assert_eq!(shown(4 * room.0 as u32, 4), (room.0, 1.0));
    }
}

#[test]
fn esc_clears_then_dismisses() {
    let fixture = Fixture::new(clips(3));
    fixture.type_text("a");
    fixture.calls();

    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), [Call::Search(String::new())]);
    assert_eq!(fixture.window.get_query(), "");

    fixture.press(Key::Escape);
    assert_eq!(fixture.calls(), [Call::Dismissed]);
}

#[test]
fn delete_removes_selected() {
    let fixture = Fixture::new(clips(3));
    fixture.type_text("ab");
    fixture.calls();
    fixture.press(Key::Delete);
    assert_eq!(fixture.calls(), [Call::Removed(0)]);
}

#[test]
fn delete_edits_the_search_when_text_follows_the_cursor() {
    let fixture = Fixture::new(clips(3));
    fixture.type_text("a\u{e9}\u{4e16}b");
    fixture.press(Key::LeftArrow);
    fixture.press(Key::LeftArrow);
    fixture.calls();

    fixture.press(Key::Delete);
    assert_eq!(fixture.calls(), [Call::Search("a\u{e9}b".into())]);
    fixture.press(Key::Delete);
    assert_eq!(fixture.calls(), [Call::Search("a\u{e9}".into())]);
    fixture.press(Key::Delete);
    assert_eq!(fixture.calls(), [Call::Removed(0)]);
}

#[test]
fn holding_delete_removes_one_clip() {
    let fixture = Fixture::new(clips(3));
    fixture.hold(Key::Delete, 5);
    assert_eq!(fixture.calls(), [Call::Removed(0)]);

    fixture.hold(Key::DownArrow, 1);
    assert_eq!(fixture.window.get_selected(), 2);
}

#[test]
fn delete_with_a_modifier_removes_nothing() {
    let fixture = Fixture::new(clips(3));
    fixture.type_text("ab");
    fixture.calls();
    for modifier in [Key::Control, Key::Shift, Key::Alt, Key::Meta] {
        fixture.press_with(modifier, Key::Delete);
    }
    assert_eq!(fixture.calls(), []);
}

fn opened() -> Call {
    Call::Command("settings".into())
}

#[test]
fn the_gear_opens_the_settings() {
    let fixture = Fixture::new(clips(3));
    fixture.open(Screen::Commands);
    let mut found = ElementHandle::find_by_element_id(&fixture.window, "MainWindow::gear");
    let gear = found.next().unwrap();
    assert_eq!(gear.accessible_label().unwrap(), "Settings");
    let chord = fixture.keys.chord("settings");
    let words = format!("Opens the settings. {chord}");
    assert_eq!(gear.accessible_description().unwrap(), words);
    gear.invoke_accessible_default_action();
    assert_eq!(fixture.calls(), [opened()]);

    // A click leaves the focus in the search.
    let (at, size) = (gear.absolute_position(), gear.size());
    fixture.click(at.x + size.width / 2.0, at.y + size.height / 2.0);
    fixture.type_text("a");
    assert_eq!(fixture.calls(), [opened(), Call::Search("a".into())]);

    let mut keys = Keymap::default();
    keys.bind("settings", None).unwrap();
    fixture.window.set_settings(key_hint("settings", "", &keys));
    assert_eq!(
        gear.accessible_description().unwrap(),
        "Opens the settings."
    );
}

#[test]
fn tab_goes_to_the_gear_and_back() {
    let fixture = Fixture::new(clips(3));
    fixture.open(Screen::Commands);
    let ring = || ElementHandle::find_by_element_id(&fixture.window, "MainWindow::ring").count();
    assert_eq!(ring(), 0);
    fixture.press(Key::Tab);
    assert_eq!(ring(), 1);
    // The keys of the window go on, except for the two that press a button.
    fixture.press(Key::Return);
    fixture.press(' ');
    fixture.press_with(Key::Shift, Key::Return);
    let plain = Call::Chosen(0, true);
    assert_eq!(fixture.calls(), [opened(), opened(), plain]);
    fixture.hold(Key::Return, 5);
    assert_eq!(fixture.calls(), [opened()]);
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.window.get_selected(), 1);

    for back in [Key::Tab, Key::Backtab] {
        fixture.press(back);
        assert_eq!(ring(), 0);
        fixture.type_text("a");
        assert_eq!(fixture.calls().len(), 1);
        fixture.press(Key::Tab);
        assert_eq!(ring(), 1);
    }

    // The window that comes back is ready for a search.
    fixture.press(Key::Tab);
    assert_eq!(fixture.calls(), []);
    fixture.send(WindowEvent::WindowActiveChanged(false));
    assert_eq!(fixture.calls(), [Call::Dismissed]);
    fixture.send(WindowEvent::WindowActiveChanged(true));
    assert_eq!(ring(), 0);
    fixture.type_text("a");
    assert_eq!(fixture.calls().len(), 1);
}

#[test]
fn losing_focus_dismisses() {
    let fixture = Fixture::new(clips(3));
    fixture.send(WindowEvent::WindowActiveChanged(false));
    assert_eq!(fixture.calls(), [Call::Dismissed]);
}

#[test]
fn clicking_selects_and_double_clicking_chooses() {
    let fixture = Fixture::new(clips(3));
    let row = &fixture.built_rows()[1];
    row.mock_single_click(PointerEventButton::Left);
    assert_eq!(fixture.window.get_selected(), 1);
    assert_eq!(fixture.calls(), []);

    row.mock_single_click(PointerEventButton::Left);
    assert_eq!(fixture.calls(), [Call::Chosen(1, false)]);
}

#[test]
fn changing_look_keeps_the_search_and_picks() {
    let mut rows = clips(30);
    rows[17].marked = true;
    let fixture = Fixture::new(rows);
    let window = &fixture.window;
    fixture.type_text("note");
    window.set_selected(17);
    for look in [
        LookName::Menu,
        LookName::Workbench,
        LookName::Glide,
        LookName::Still,
        LookName::Inset,
        LookName::Sheet,
    ] {
        window.global::<Theme>().set_look(look);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(10));
        assert!(window.get_searching());
        assert_eq!(window.get_query(), "note");
        assert_eq!(window.get_selected(), 17);
        assert!(window.get_rows().row_data(17).unwrap().marked);
        let has_preview = matches!(look, LookName::Sheet | LookName::Workbench);
        assert_eq!(window.global::<Clips>().get_wants_preview(), has_preview);
        let search = ElementHandle::find_by_accessible_label(window, "Search clips")
            .next()
            .unwrap();
        assert_eq!(
            search.absolute_position().y > 200.,
            matches!(look, LookName::Still | LookName::Inset)
        );
        let lists = fixture.with_role(AccessibleRole::List).into_iter();
        let of_clips = lists.filter(|list| list.accessible_label().unwrap() == "Clips");
        assert_eq!(of_clips.count(), 1);
        assert!(
            fixture
                .built_rows()
                .iter()
                .any(|r| r.accessible_item_index() == Some(17))
        );
    }
}

#[test]
fn still_moves_towards_older_clips_on_up() {
    let fixture = Fixture::new(clips(40));
    fixture.window.global::<Theme>().set_look(LookName::Still);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(5));
    let run = |command: &str| {
        fixture.window.invoke_run(command.into());
        fixture.window.get_selected()
    };
    assert_eq!(run("up"), 1);
    assert!(run("page-up") > 1);
    assert_eq!(run("page-down"), 1);
    assert_eq!(run("first"), 39);
    assert_eq!(run("down"), 38);
    assert_eq!(run("last"), 0);
    assert_eq!(run("paste-row:1"), 0);
    assert_eq!(fixture.calls(), [Call::Chosen(0, false)]);
}

#[test]
fn both_clicks_are_for_one_clip_while_a_picture_folds_away() {
    let mut rows = clips(20);
    rows[3].kind = PreviewKind::Image;
    let fixture = Fixture::new(rows);
    for look in LOOKS {
        fixture.window.global::<Theme>().set_look(look);
        for index in [2, 4] {
            fixture.window.set_selected(3);
            // Only the keys bring the list back after a click.
            fixture.window.invoke_run("up".into());
            fixture.window.invoke_run("down".into());
            fixture.draw();
            i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(1));
            let mut rows = fixture.built_rows().into_iter();
            let of_index = Some(index as usize);
            let row = rows.find(|row| row.accessible_item_index() == of_index);
            let row = row.unwrap();
            let (at, size) = (row.absolute_position(), row.size());
            let (x, y) = (at.x + 60.0, at.y + size.height / 2.0);
            fixture.click(x, y);
            assert_eq!(fixture.window.get_selected(), index, "{look:?}");
            fixture.click(x, y);
            let calls = fixture.calls();
            assert_eq!(calls, [Call::Chosen(index, false)], "{look:?}");
        }
    }
}

#[test]
fn two_clicks_on_different_clips_in_the_same_slot_do_not_paste() {
    let fixture = Fixture::new(clips(3));
    let row = &fixture.built_rows()[0];
    let y = row.absolute_position().y + 10.;
    fixture.click(60., y);
    let mut rows = clips(3);
    rows.swap(0, 1);
    fixture.window.set_rows(ModelRc::new(VecModel::from(rows)));
    fixture.click(60., y);
    assert!(fixture.calls().is_empty());
}

#[test]
fn a_page_and_its_digits_allow_for_the_taller_selection() {
    let fixture = Fixture::new(clips(50));
    fixture.window.global::<Theme>().set_look(LookName::Menu);
    fixture.send(WindowEvent::Resized {
        size: LogicalSize::new(480.0, 260.0),
    });
    let list = &fixture.with_role(AccessibleRole::List)[0];
    let rows = fixture.built_rows();
    let full =
        1 + ((list.size().height - rows[0].size().height) / rows[1].size().height).floor() as i32;
    assert!((2..9).contains(&full));
    fixture
        .window
        .invoke_run(format!("paste-row:{}", full + 1).into());
    assert!(fixture.calls().is_empty());
    fixture.window.invoke_run("page-down".into());
    assert_eq!(fixture.window.get_selected(), full);
    fixture.window.invoke_run("last".into());
    fixture.draw();
    let rows = fixture.built_rows();
    let bottom = list.absolute_position().y + list.size().height;
    let last = rows
        .iter()
        .find(|r| r.accessible_item_index() == Some(49))
        .unwrap();
    let end = last.absolute_position().y + last.size().height;
    assert!(end <= bottom + 0.5, "{end} in a list to {bottom}");
    let first = rows
        .iter()
        .filter(|r| r.absolute_position().y >= list.absolute_position().y - 0.5)
        .filter_map(|r| r.accessible_item_index())
        .min()
        .unwrap() as i32;
    assert_eq!(first, 50 - full);
    fixture.window.invoke_run("paste-row:1".into());
    assert_eq!(fixture.calls(), [Call::Chosen(first, false)]);
}

#[test]
fn empty_history_says_so() {
    let fixture = Fixture::new(Vec::new());
    assert!(fixture.texts().contains(&"Nothing copied yet".into()));

    fixture.type_text("a");
    let texts = fixture.texts();
    assert!(texts.contains(&"No matches".into()));
    assert!(!texts.contains(&"Nothing copied yet".into()));

    // A translation may be longer.
    fixture.send(WindowEvent::Resized {
        size: LogicalSize::new(480.0, 260.0),
    });
    let mut found = ElementHandle::find_by_accessible_label(&fixture.window, "No matches");
    let label = found.next().unwrap();
    let end = label.absolute_position().x + label.size().width;
    assert!(end <= 480.0, "{end}");

    // It would contradict the notice about a search that cannot be read.
    fixture.window.set_notice("That is not a pattern.".into());
    assert!(!fixture.texts().contains(&"No matches".into()));
}

fn of_kind(kind: PreviewKind) -> ClipRow {
    ClipRow {
        kind,
        ..clips(1).remove(0)
    }
}

// Sheet shows the clip all the time, so nothing offers a preview.
const WAYS: &str = "Places, Commands, Actions";

#[test]
fn footer_follows_the_selected_clip() {
    use PreviewKind::{Code, Colour, Files, Image, Nothing, Prose};
    let ctrl = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    let fixture = Fixture::new(Vec::new());
    assert_eq!(fixture.actions(), "Places, Commands, Close");
    for (kind, pinned, actions) in [
        (Prose, false, "Paste plain, Keep, Remove"),
        (Prose, true, "Paste plain, Stop keeping, Remove"),
        (Code, false, "Paste plain, Keep, Remove"),
        (Colour, false, "Paste plain, Keep, Remove"),
        (Files, false, "Paste paths, Keep, Remove"),
        (Image, false, "Keep, Remove"),
        (Nothing, false, "Keep, Remove"),
    ] {
        let mut row = of_kind(kind);
        row.pinned = pinned;
        fixture.set_rows(vec![of_kind(Prose), row]);
        fixture.window.set_selected(1);
        let all = format!("{actions}, {WAYS}, Close");
        assert_eq!(fixture.actions(), all, "{kind:?}");
        let keep = fixture.hints().iter().find(|hint| hint.id == "keep");
        assert_eq!(keep.unwrap().key, format!("{ctrl}+K"));
    }

    fixture.set_rows(Vec::new());
    fixture.type_text("a");
    assert_eq!(fixture.actions(), "Places, Commands, Clear search");
}

#[test]
fn footer_says_what_enter_does() {
    let fixture = Fixture::new(Vec::new());
    let actions = |change: fn(&mut Settings), kinds: &[PreviewKind]| {
        let row = |kind: &PreviewKind| ClipRow {
            marked: true,
            ..of_kind(*kind)
        };
        fixture.set_rows(kinds.iter().map(row).collect());
        let mut settings = Settings::default();
        change(&mut settings);
        let enter = primary(None, &fixture.picked(), &settings, &Lang::new("en", &[]));
        let hints = fixture.hints_with(&settings);
        let actions = std::iter::once(enter).chain(hints.iter());
        let actions: Vec<_> = actions.map(|hint| hint.action).collect();
        actions.join(", ")
    };
    use PreviewKind::{Image, Prose};
    let plain: fn(&mut Settings) = |s| s.enter_does = EnterDoes::PastePlain;
    let enter: fn(&mut Settings) = |s| s.enter_does = EnterDoes::PasteEnter;
    let copy: fn(&mut Settings) = |s| s.enter_does = EnterDoes::CopyOnly;
    let swapped: fn(&mut Settings) = |s| s.plain_by_default = true;
    for (change, kinds, start) in [
        (plain, &[Prose][..], "Paste plain, Keep"),
        (enter, &[Prose], "Paste, then Enter, Paste plain, Keep"),
        (
            enter,
            &[Prose; 2],
            "Paste 2, then Enter, Paste 2 plain, Keep 2",
        ),
        (copy, &[Image], "Copy, Keep"),
        // Only one clip can be copied, which the command says.
        (copy, &[Image; 2], "Copy, Keep 2"),
        (swapped, &[Prose], "Paste plain, Paste formatted, Keep"),
        (swapped, &[Image], "Paste, Keep"),
    ] {
        let all = actions(change, kinds);
        assert!(all.starts_with(start), "{all}");
    }
}

#[test]
fn footer_speaks_of_all_selected_clips() {
    use PreviewKind::{Code, Files, Image, Prose};
    let fixture = Fixture::new(Vec::new());
    for (kinds, kept, actions) in [
        (
            [Prose, Code, Prose],
            [false; 3],
            "Paste 3 plain, Keep 3, Remove 3",
        ),
        (
            [Files; 3],
            [true; 3],
            "Paste paths of 3, Stop keeping 3, Remove 3",
        ),
        ([Prose, Files, Prose], [true, true, false], "Remove 3"),
        ([Prose, Image, Prose], [false; 3], "Keep 3, Remove 3"),
    ] {
        let mut rows: Vec<ClipRow> = kinds.map(of_kind).into();
        for (row, pinned) in rows.iter_mut().zip(kept) {
            row.pinned = pinned;
            row.marked = true;
        }
        rows.push(of_kind(Image));
        // The current row is one of the selection, marked or not.
        rows[1].marked = false;
        fixture.set_rows(rows);
        fixture.window.set_selected(1);
        let all = format!("{actions}, {WAYS}, Clear selection");
        assert_eq!(fixture.actions(), all);
    }
}

#[test]
fn footer_leaves_out_whole_hints_from_the_end() {
    let fixture = Fixture::new(vec![of_kind(PreviewKind::Prose)]);
    fixture.open(Screen::Status);
    let size = LogicalSize::new(720.0, 440.0);
    fixture.window.window().set_size(size);
    fixture.send(WindowEvent::Resized { size });
    let words = ["paste", "plain", "keep", "remove", "close"];
    let mut last = 5;
    for stretch in 1..13 {
        let hints = words.map(|word| KeyHint {
            key: "Ctrl+Shift+X".into(),
            action: word.repeat(stretch).into(),
            ..Default::default()
        });
        fixture
            .window
            .set_keys(ModelRc::new(VecModel::from(hints.to_vec())));
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        let size = fixture.window.window().size();
        assert_eq!(size.width, 720, "the hints must not widen the window");

        let shown = fixture.with_role(AccessibleRole::Text).into_iter();
        let shown: Vec<_> = shown
            .filter(|text| text.absolute_position().y >= size.height as f32 - 32.0)
            .collect();
        let count = shown.len() / 2;
        assert!((1..=last).contains(&count), "{count} after {last}");
        last = count;
        for (text, word) in shown.iter().skip(1).step_by(2).zip(words) {
            let label = text.accessible_label().unwrap();
            assert_eq!(label, word.repeat(stretch));
            assert!(text.absolute_position().x + text.size().width <= 720.0 - 16.0);
        }
    }
    assert_eq!(last, 1);
}

#[test]
fn the_count_never_meets_the_search() {
    let fixture = Fixture::new(clips(1));
    fixture.type_text(&"long search ".repeat(20));
    for look in LOOKS {
        fixture.window.global::<Theme>().set_look(look);
        for count in ["", "12 / 140", "200+ / 14,000"] {
            fixture.window.set_count(count.into());
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
            let input = &fixture.with_role(AccessibleRole::TextInput)[0];
            let (from, to) = (input.absolute_position().x, input.size().width);
            let end = from + to;
            assert!(to > 80.0, "{look:?} {count} leaves {to}");
            let labels = ElementHandle::find_by_accessible_label(&fixture.window, count);
            for label in labels.filter(|_| !count.is_empty()) {
                let at = label.absolute_position().x;
                assert!(end <= at, "{look:?} {count}: {end} and {at}");
            }
        }
    }
}

#[test]
fn numbers_show_while_control_is_held() {
    let wait = |ms| i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
    let fixture = Fixture::new(clips(30));
    let spoken = fixture.texts();

    fixture.key_down(Key::Control);
    wait(150);
    assert_eq!(fixture.numbers().len(), 0);
    // Windows repeats a modifier too.
    fixture.send(WindowEvent::KeyPressRepeated {
        text: Key::Control.into(),
    });
    wait(60);
    let numbers = fixture.numbers();
    assert_eq!(numbers.len(), 9);
    for (n, y) in numbers.iter().enumerate() {
        let row = fixture.top_of(&format!("clip {}, 3 minutes ago", n + 1));
        assert!((row..row + fixture.window.global::<Theme>().get_row()).contains(y));
    }
    assert_eq!(fixture.texts(), spoken, "a screen reader hears nothing");
    // A French keyboard has the digits on Shift.
    fixture.key_down(Key::Shift);
    fixture.key_up(Key::Shift);
    assert_eq!(fixture.numbers().len(), 9);
    fixture.key_up(Key::Control);
    assert_eq!(fixture.numbers().len(), 0);

    let others = [Key::Backspace, Key::Alt, Key::RightArrow].map(SharedString::from);
    for other in others.into_iter().chain(["c".into()]) {
        fixture.key_down(Key::Control);
        fixture.press(other.clone());
        wait(1000);
        assert_eq!(fixture.numbers().len(), 0, "{other:?}");
        fixture.key_up(Key::Control);
    }

    fixture.key_down(Key::Control);
    fixture.built_rows()[2].mock_single_click(PointerEventButton::Left);
    wait(1000);
    assert_eq!(fixture.numbers().len(), 0, "a click adds to the selection");
    fixture.key_up(Key::Control);

    for before in [100, 300] {
        fixture.key_down(Key::Control);
        wait(before);
        fixture.send(WindowEvent::WindowActiveChanged(false));
        wait(1000);
        fixture.send(WindowEvent::WindowActiveChanged(true));
        wait(1000);
        assert_eq!(fixture.numbers().len(), 0, "lost after {before} ms");
        fixture.key_up(Key::Control);
    }
}

#[test]
fn a_number_pastes_the_clip_in_that_row() {
    let mut rows = clips(40);
    for (at, row) in rows.iter_mut().enumerate() {
        row.pinned = at < 3;
        row.starts_section = at == 0 || at == 3;
    }
    let fixture = Fixture::new(rows);
    let moves = Rc::new(RefCell::new(Vec::new()));
    let log = moves.clone();
    fixture
        .window
        .global::<Clips>()
        .on_moved(move |index, held| log.borrow_mut().push((index, held.shift, held.control)));

    let on_screen = || {
        let whole = |row: &ElementHandle| {
            let top = row.absolute_position().y;
            let (from, to) = fixture.list();
            top > from - 1.0 && top + row.size().height < to + 1.0
        };
        let rows = fixture.built_rows().into_iter().filter(whole);
        let mut rows: Vec<usize> = rows.map(|r| r.accessible_item_index().unwrap()).collect();
        rows.sort();
        rows
    };
    let check = |step: &str| {
        let rows = on_screen();
        // At minimum height, the kept heading and its three clips fill the list.
        assert!(rows.len() >= 3, "{step}");
        fixture.key_down(Key::Control);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
        assert_eq!(fixture.numbers().len(), rows.len().min(9), "{step}");
        for n in 1..=9 {
            fixture.press(char::from(b'0' + n as u8));
            let expected = rows.get(n - 1).map(|index| *index as i32);
            let pasted = expected.map(|index| Call::Chosen(index, false));
            assert_eq!(fixture.calls(), Vec::from_iter(pasted), "{n} at {step}");
            let moved = expected.map(|index| (index, false, false));
            assert_eq!(moves.take(), Vec::from_iter(moved));
        }
        fixture.key_up(Key::Control);
        assert_eq!(on_screen(), rows, "nothing moves");
    };
    for height in [440.0, 260.0] {
        fixture.send(WindowEvent::Resized {
            size: LogicalSize::new(720.0, height),
        });
        for step in 0..12 {
            check(&format!("{step} times 13 px"));
            fixture.scroll(100.0, 100.0, -13.0);
        }
        // These bring a row exactly to one of the edges.
        for command in ["last", "page-up", "page-up", "page-down", "first"] {
            fixture.window.invoke_run(command.into());
            // The active arrangement follows a request at the next event loop turn.
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
            moves.take();
            check(command);
        }
        fixture.scroll(100.0, 100.0, 5000.0);
    }
}

/// Marks where the kept clips begin and end, as the app does.
fn mark_sections(rows: &VecModel<ClipRow>) {
    let mut kept = false;
    for (at, mut row) in rows.iter().enumerate() {
        let starts = row.pinned != kept;
        kept = row.pinned;
        if row.starts_section != starts {
            row.starts_section = starts;
            rows.set_row_data(at, row);
        }
    }
}

#[test]
fn the_first_number_stands_at_the_first_whole_row() {
    let settle = |ms| i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(ms));
    let fixture = Fixture::new(Vec::new());
    let show = |count| {
        let mut clips = clips(count);
        clips[..3].iter_mut().for_each(|clip| clip.pinned = true);
        let rows = Rc::new(VecModel::from(clips));
        mark_sections(&rows);
        fixture.window.set_rows(rows.clone().into());
        fixture.window.set_selected(0);
        settle(1);
        rows
    };
    // The rows tell the window which of them is the first. Here one of them does so, and then the one
    // that was it before takes that back.
    show(30);
    fixture.scroll(100.0, 100.0, -240.0);
    show(18);
    let rows = show(31);
    rows.remove(0);
    mark_sections(&rows);
    settle(1);

    let list = fixture.with_role(AccessibleRole::List)[0].absolute_position();
    let tops = fixture.built_rows().into_iter();
    let tops = tops.map(|row| row.absolute_position().y);
    let tops = tops.filter(|y| *y > list.y - 1.0);
    let first = tops.min_by(f32::total_cmp).unwrap();
    fixture.key_down(Key::Control);
    settle(250);
    let numbers = fixture.numbers().into_iter();
    let highest = numbers.min_by(f32::total_cmp).unwrap();
    assert!(
        (first..first + fixture.window.global::<Theme>().get_row()).contains(&highest),
        "{highest}, not {first}"
    );
}

#[test]
fn numbers_follow_the_keys() {
    let main = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    let mut keys = Keymap::default();
    keys.bind("paste-row:1", None).unwrap();
    keys.bind("paste-row:2", Some(&format!("{main}+J")))
        .unwrap();
    keys.bind("paste-row:3", Some("F3")).unwrap();
    keys.bind("copy-only", Some(&format!("{main}+4"))).unwrap();
    let labels: Vec<_> = row_keys(&keys).iter().map(String::from).collect();
    assert_eq!(labels, ["", "J", "", "", "5", "6", "7", "8", "9"]);

    let fixture = Fixture::with_keys(clips(30), keys);
    fixture.press(Key::F3);
    fixture.key_down(Key::Control);
    fixture.press("1");
    fixture.press("j");
    fixture.key_up(Key::Control);
    assert_eq!(
        fixture.calls(),
        [Call::Chosen(2, false), Call::Chosen(1, false)]
    );

    fixture.key_down(Key::Control);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(250));
    assert_eq!(fixture.numbers().len(), 6);
}

#[test]
fn notice_takes_the_footer() {
    let fixture = Fixture::new(clips(1));
    fixture
        .window
        .set_notice("Copied. Paste it yourself.".into());
    let texts = fixture.texts();
    assert!(texts.contains(&"Copied. Paste it yourself.".into()));
    assert!(!texts.contains(&"remove".into()));
}

#[test]
fn only_visible_rows_are_built() {
    let fixture = Fixture::new(clips(1000));
    let built = fixture.built_rows().len();
    assert!((10..30).contains(&built), "{built} rows");
}

#[test]
fn the_selection_keeps_clear_of_both_edges() {
    let fixture = Fixture::new(clips(1000));
    let clear = |index: i32| {
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        assert_eq!(fixture.window.get_selected(), index);
        let list = &fixture.with_role(AccessibleRole::List)[0];
        let (top, bottom) = (
            list.absolute_position().y,
            list.absolute_position().y + list.size().height,
        );
        let rows = fixture.built_rows();
        let row = rows
            .iter()
            .find(|row| row.accessible_item_selected() == Some(true));
        let row = row.unwrap_or_else(|| panic!("{index} is not built"));
        let at = row.absolute_position().y;
        // Sheet keeps the gap above the viewport so even a partial row clears search.
        let field = ElementHandle::find_by_element_id(&fixture.window, "SheetSearch::field")
            .next()
            .unwrap();
        assert!(at >= field.absolute_position().y + field.size().height + 4.0);
        let inset = if index == 0 { 0.0 } else { 8.0 };
        assert!(at >= top + inset, "{index} at {at}, the list at {top}");
        let end = at + row.size().height;
        assert!(
            end <= bottom - 8.0,
            "{index} to {end}, the list to {bottom}"
        );
    };
    for height in [440.0, 333.0] {
        fixture.send(WindowEvent::Resized {
            size: slint::LogicalSize::new(720.0, height),
        });
        for index in [700, 0, 999, 12, 11] {
            fixture.window.set_selected(index);
            clear(index);
        }
        for step in 0..15 {
            fixture.press(Key::DownArrow);
            clear(12 + step);
        }
        for step in 0..15 {
            fixture.press(Key::UpArrow);
            clear(25 - step);
        }
        fixture.set_rows(clips(1000));
        clear(11);
    }
    fixture.send(WindowEvent::Resized {
        size: LogicalSize::new(720.0, 260.0),
    });
    clear(11);
}

#[test]
fn a_double_click_on_a_row_that_is_cut_is_for_that_row() {
    let fixture = Fixture::new(clips(1000));
    let last = fixture.built_rows().pop().unwrap();
    let label = last.accessible_label().unwrap();
    let top = fixture.top_of(&label);
    let list = &fixture.with_role(AccessibleRole::List)[0];
    let bottom = list.absolute_position().y + list.size().height;
    assert!(top + last.size().height > bottom, "the last row is cut");

    // The selected row above it becomes lower, and still the second half of a double click is for the same
    // clip.
    for _ in 0..2 {
        fixture.click(100.0, bottom - 2.0);
    }
    let index = last.accessible_item_index().unwrap() as i32;
    assert_eq!(fixture.calls(), [Call::Chosen(index, false)]);
}

#[test]
fn more_below_fades_out() {
    let fixture = Fixture::new(clips(1000));
    let fades = || ElementHandle::find_by_element_id(&fixture.window, "Fade::shade").count();
    let above = || ElementHandle::find_by_element_id(&fixture.window, "Preview::above").count();
    let preview = |kind, lines: usize| {
        let file = PreviewFile {
            name: "file".into(),
            folder: "".into(),
            ..Default::default()
        };
        fixture.window.set_preview(PreviewData {
            kind,
            text: "line\n".repeat(lines).into(),
            files: ModelRc::new(VecModel::from(vec![file; lines])),
            ..Default::default()
        });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    };
    let show = |lines| preview(PreviewKind::Prose, lines);
    let marks = || ElementHandle::find_by_element_id(&fixture.window, "ScrollMark::mark").count();
    show(3);
    assert_eq!((fades(), marks()), (1, 1), "the list goes on");
    let longer = |lines: &usize| {
        show(*lines);
        assert_eq!(fades(), marks(), "{lines} lines");
        fades() == 2
    };
    let cut = (4..60).find(longer).unwrap();
    assert!(cut > 8, "{cut} lines");
    show(200);
    assert_eq!((fades(), above()), (2, 0), "so does the text");
    fixture.scroll(500.0, 200.0, -100_000.0);
    assert_eq!((fades(), above()), (1, 1), "the text is at its end");
    preview(PreviewKind::Files, 200);
    assert_eq!((fades(), above()), (2, 0), "files start at the top");
    fixture.scroll(500.0, 200.0, -100_000.0);
    assert_eq!((fades(), above()), (1, 1));
    fixture.window.set_selected(999);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    assert_eq!(fades(), 0, "and the list as well");
    fixture.set_rows(clips(5));
    assert_eq!(fades(), 0);
}

#[test]
fn a_scrolled_list_stays_until_the_person_goes_on() {
    let fixture = Fixture::new(Vec::new());
    let first_built = || fixture.built_rows()[0].accessible_label().unwrap();
    let show = |selected| {
        let rows = Rc::new(VecModel::from(clips(1000)));
        fixture.window.set_rows(rows.clone().into());
        fixture.window.set_selected(selected);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        rows
    };
    let search = || fixture.type_text("a");
    let press = || fixture.press(Key::UpArrow);
    let reopen = || {
        fixture.send(WindowEvent::WindowActiveChanged(false));
        fixture.send(WindowEvent::WindowActiveChanged(true));
    };
    for go_on in [&search as &dyn Fn(), &press, &reopen] {
        let rows = show(0);
        fixture.scroll(100.0, 200.0, -5000.0);
        let first = first_built();
        assert_ne!(first, "clip 1, 3 minutes ago");
        let top = fixture.top_of(&first);

        // Something was copied.
        rows.insert(0, ClipRow::default());
        fixture.window.set_selected(1);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        assert_eq!(first_built(), first);
        assert_eq!(fixture.top_of(&first), top);
        show(0);
        assert_ne!(first_built(), "clip 1, 3 minutes ago");

        go_on();
        show(0);
        assert_eq!(first_built(), "clip 1, 3 minutes ago");
    }
}

#[test]
fn sheet_keeps_the_scrolling_rows_clear_of_the_search_field() {
    let fixture = Fixture::new(clips(100));
    fixture.scroll(100.0, 200.0, -105.0);
    let field = ElementHandle::find_by_element_id(&fixture.window, "SheetSearch::field")
        .next()
        .unwrap();
    assert!(fixture.list().0 > field.absolute_position().y + field.size().height);
}

#[test]
fn the_scroll_marks_can_be_dragged() {
    let fixture = Fixture::new(clips(1000));
    fixture.window.set_selected(0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    fixture.window.set_preview(PreviewData {
        kind: PreviewKind::Prose,
        text: "line\n".repeat(200).into(),
        ..Default::default()
    });
    let marks: Vec<_> =
        ElementHandle::find_by_element_id(&fixture.window, "ScrollMark::mark").collect();
    assert_eq!(marks.len(), 2);
    let text = "line\n".repeat(200);
    let (row, line) = (
        fixture.top_of("clip 1, 3 minutes ago"),
        fixture.top_of(&text),
    );

    for mark in &marks {
        let from = mark.absolute_position();
        let to = LogicalPosition::new(from.x, from.y + 2000.0);
        mark.mock_drag(to, PointerEventButton::Left);
    }
    let last = fixture.built_rows().pop().unwrap();
    assert_eq!(last.accessible_item_index(), Some(999));
    assert!(last.absolute_position().y < 600.0);
    assert!(fixture.top_of(&text) < line - 1000.0);

    // The rows stay under the mark, and the wheel and the search still work.
    fixture.window.set_selected(1);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    assert_eq!(
        fixture.built_rows().pop().unwrap().accessible_item_index(),
        Some(999)
    );
    let at = marks[0].absolute_position();
    fixture.scroll(at.x + 1.0, at.y + 1.0, 100_000.0);
    assert_eq!(fixture.top_of("clip 1, 3 minutes ago"), row);
    fixture.calls();
    fixture.type_text("a");
    assert_eq!(fixture.calls(), [Call::Search("a".into())]);
}

#[test]
fn a_dragged_mark_stays_where_it_was_gripped() {
    let fixture = Fixture::new(clips(1000));
    fixture.window.set_selected(0);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    let mut found = ElementHandle::find_by_element_id(&fixture.window, "ScrollMark::mark");
    let mark = found.next().unwrap();
    let from = mark.absolute_position();
    let middle = LogicalPosition::new(from.x + 1.0, from.y + mark.size().height / 2.0);
    let open = &fixture.built_rows()[0];
    let top = open.absolute_position().y;
    assert!((top..top + open.size().height).contains(&middle.y));
    let to = LogicalPosition::new(middle.x, middle.y + 100.0);
    mark.mock_drag(to, PointerEventButton::Left);
    assert!((mark.absolute_position().y - from.y - 100.0).abs() < 1.0);

    let list = fixture.with_role(AccessibleRole::List)[0].size().height;
    let row = fixture.window.global::<Theme>().get_row();
    let hidden = 1000.0 * row + 16.0 - list;
    let track = list - 16.0 - mark.size().height;
    let expected = (100.0 / track * hidden / row) as usize;
    let first = fixture.built_rows()[0].accessible_item_index().unwrap();
    assert!(first.abs_diff(expected) < 5, "{first}, not {expected}");
}

#[test]
fn a_key_shows_the_selection_even_if_it_stays() {
    let fixture = Fixture::new(clips(1000));
    fixture.scroll(100.0, 200.0, -5000.0);
    fixture.press(Key::UpArrow);
    let rows = fixture.built_rows();
    assert_eq!(rows[0].accessible_item_index(), Some(0));
}

#[test]
fn every_preview_starts_at_the_top() {
    let fixture = Fixture::new(clips(1));
    let long = |kind, name: &str| {
        let files = (0..200).map(|n| PreviewFile {
            name: format!("{name} {n}").into(),
            folder: "/tmp".into(),
            ..Default::default()
        });
        PreviewData {
            kind,
            text: format!("{name}\n").repeat(200).into(),
            files: ModelRc::new(files.collect::<VecModel<_>>()),
            ..Default::default()
        }
    };
    let show = |preview| {
        fixture.window.set_preview(preview);
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    };

    show(long(PreviewKind::Files, "old"));
    let top = fixture.top_of("old 0");
    let tenth = fixture.top_of("old 10");
    fixture.scroll(500.0, 200.0, -100.0);
    assert!(fixture.top_of("old 10") < tenth);
    show(long(PreviewKind::Files, "new"));
    assert_eq!(fixture.top_of("new 0"), top);

    show(long(PreviewKind::Prose, "old"));
    let top = fixture.top_of(&"old\n".repeat(200));
    fixture.scroll(500.0, 200.0, -300.0);
    assert!(fixture.top_of(&"old\n".repeat(200)) < top);
    show(long(PreviewKind::Prose, "new"));
    assert_eq!(fixture.top_of(&"new\n".repeat(200)), top);
}

#[test]
fn keys_scroll_the_preview() {
    let fixture = Fixture::new(clips(3));
    let files = (0..200).map(|n| PreviewFile {
        name: format!("file {n}").into(),
        folder: "".into(),
        ..Default::default()
    });
    let text = "line\n".repeat(200);
    let mut preview = PreviewData {
        kind: PreviewKind::Prose,
        text: text.as_str().into(),
        files: ModelRc::new(files.collect::<VecModel<_>>()),
        ..Default::default()
    };
    for (kind, label) in [
        (PreviewKind::Prose, text.as_str()),
        (PreviewKind::Files, "file 5"),
    ] {
        preview.kind = kind;
        fixture.window.set_preview(preview.clone());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        let top = fixture.top_of(label);
        fixture.press_with(Key::Alt, Key::UpArrow);
        assert_eq!(fixture.top_of(label), top);
        fixture.press_with(Key::Alt, Key::DownArrow);
        let scrolled = top - 2.0 * fixture.window.global::<Theme>().get_row();
        assert_eq!(fixture.top_of(label), scrolled);
        fixture.press_with(Key::Alt, Key::PageDown);
        fixture.press_with(Key::Alt, Key::PageUp);
        assert_eq!(fixture.top_of(label), scrolled);
        fixture.press_with(Key::Alt, Key::PageUp);
        assert_eq!(fixture.top_of(label), top);
    }
    assert_eq!(fixture.window.get_selected(), 0);
}

#[test]
fn code_goes_on_below_where_its_words_end() {
    let fixture = Fixture::new(clips(1));
    let text = "    let shown = first_of_all(&words, columns) + second(1, 2);\n".repeat(3);
    let show = |kind, text: &str| {
        fixture.window.set_preview(PreviewData {
            kind,
            text: text.into(),
            ..Default::default()
        });
        let mut found = ElementHandle::find_by_accessible_label(&fixture.window, text);
        found.next().unwrap().size()
    };
    let asked = Rc::new(RefCell::new(Vec::new()));
    let log = asked.clone();
    fixture
        .window
        .global::<Clips>()
        .on_wrap_code(move |text, matches, columns| {
            log.borrow_mut().push(columns);
            wrap_code(text, matches, columns)
        });

    let mut last = 0;
    for width in [480.0, 720.0, 1100.0] {
        fixture.send(WindowEvent::Resized {
            size: LogicalSize::new(width, 440.0),
        });
        let one = show(PreviewKind::Code, "a").height;
        asked.take();
        let size = show(PreviewKind::Code, &text);
        let columns = asked.borrow()[0];
        assert!(columns > last, "{columns} columns after {last}");
        last = columns;
        // Slint found no line that it had to break once more, and one more letter has no room.
        let rows = wrap_code(text.as_str().into(), ModelRc::default(), columns).text;
        let rows = rows.split('\n').count();
        let line = show(PreviewKind::Code, "a\na").height - one;
        assert_eq!(((size.height - one) / line).round() as usize + 1, rows);
        assert_eq!(
            show(PreviewKind::Code, &"a".repeat(columns as usize)).height,
            one
        );
        let more = show(PreviewKind::Code, &"a".repeat(columns as usize + 1));
        assert!(more.height > one);
    }

    asked.take();
    show(PreviewKind::Prose, "Not code");
    assert_eq!(asked.take(), []);
}

/// From where to where what the search found is marked, and how far down.
fn marks(fixture: &Fixture) -> Vec<(f32, f32, f32)> {
    let found = ElementHandle::find_by_element_id(&fixture.window, "Found::mark");
    let place = |mark: ElementHandle| {
        let at = mark.absolute_position();
        (at.x, at.x + mark.size().width, at.y)
    };
    found.map(place).collect()
}

fn row_with(line: &str, part: &str) -> ClipRow {
    let start = line.find(part).unwrap();
    ClipRow {
        line: line.into(),
        matches: spans(line, &[start..start + part.len()]),
        ..Default::default()
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1.5
}

#[test]
fn high_contrast_underlines_matches_in_every_list() {
    let fixture = Fixture::new(clips(2));
    let theme = fixture.window.global::<Theme>();
    fixture.window.set_selected(0);
    for look in hoardling::settings::Look::ALL {
        hoardling::themes::apply(
            &fixture.window,
            &hoardling::settings::Settings {
                look,
                ..Default::default()
            },
            &Lang::new("en", &[]),
        );
        theme.set_hc(true);
        let mut rows = clips(2);
        for row in &mut rows {
            row.matches = spans(&row.line, &[0..2, 3..4]);
        }
        fixture.set_rows(rows);
        let marks: Vec<_> =
            ElementHandle::find_by_element_id(&fixture.window, "Found::mark").collect();
        assert!(!marks.is_empty(), "{look:?}");
        for mark in marks {
            assert_eq!(mark.size().height, 2.0, "{look:?}");
        }
    }
}

#[test]
fn matches_are_marked_in_the_rows() {
    let fixture = Fixture::new(Vec::new());
    let of = |line: &str, part: &str| {
        fixture.set_rows(vec![row_with(line, part)]);
        let found = marks(&fixture);
        assert_eq!(found.len(), 1, "{part} in {line}: {found:?}");
        found[0]
    };
    let whole = of("one two three", "one two three");
    let mut line = ElementHandle::find_by_element_id(&fixture.window, "SheetRow::title");
    assert_eq!(whole.0, line.next().unwrap().absolute_position().x);
    let (one, two, three) = (
        of("one two three", "one"),
        of("one two three", "two"),
        of("one two three", "three"),
    );
    assert_eq!(one.0, whole.0);
    assert!(
        one.1 < two.0 && two.1 < three.0,
        "{one:?} {two:?} {three:?}"
    );
    assert!(near(three.1, whole.1), "{three:?} in {whole:?}");

    // Hebrew starts at its right end, and a name in it still runs to the right.
    fixture.set_rows(vec![row_with("שלום Leipzig מחר", "שלום Leipzig מחר")]);
    let all = marks(&fixture);
    let whole = (
        all.iter().map(|mark| mark.0).fold(f32::MAX, f32::min),
        all.iter().map(|mark| mark.1).fold(0.0, f32::max),
    );
    let (first, name, last) = (
        of("שלום Leipzig מחר", "שלום"),
        of("שלום Leipzig מחר", "Leipzig"),
        of("שלום Leipzig מחר", "מחר"),
    );
    assert!(
        last.1 < name.0 && name.1 < first.0,
        "{last:?} {name:?} {first:?}"
    );
    assert!(near(first.1, whole.1) && near(last.0, whole.0));
    let alone = of("Leipzig", "Leipzig");
    let (width, expected) = (name.1 - name.0, alone.1 - alone.0);
    assert!(
        (width - expected).abs() < 3.0,
        "{width} instead of {expected}"
    );
    // One letter knows no other to go by.
    for letter in ["ל", "e"] {
        let mark = of("שלום Leipzig מחר", letter);
        assert!((1.0..12.0).contains(&(mark.1 - mark.0)), "{mark:?}");
    }

    // A sign can be twice as wide as the font is high.
    let line = "\u{1f44d}\u{1f3fd}b";
    let (hand, next) = (of(line, "\u{1f44d}\u{1f3fd}"), of(line, "b"));
    assert!(near(hand.1, next.0), "{hand:?} before {next:?}");

    // Behind the end of the text, for a row that shows only a part of what was searched.
    let mut row = row_with("one two three", "three");
    row.line = "one".into();
    fixture.set_rows(vec![row]);
    assert_eq!(marks(&fixture), []);

    // The same row for another clip, and for none that matches.
    fixture.set_rows(vec![
        row_with("one two three", "one"),
        of_kind(PreviewKind::Prose),
    ]);
    assert_eq!(marks(&fixture), [one]);
    fixture.set_rows(clips(3));
    assert_eq!(marks(&fixture), []);
}

#[test]
fn a_match_in_both_directions_marks_its_own_letters() {
    let fixture = Fixture::new(Vec::new());
    let line = "שלום Leipzig מחר 14:20 בבוקר";
    let of = |part: &str| {
        fixture.set_rows(vec![row_with(line, part)]);
        marks(&fixture)
    };
    // How many pixels from `from` to `to` have a mark. Two may lie on each other.
    let marked = |found: &[(f32, f32, f32)], from: f32, to: f32| {
        let pixels = (from.round() as i32..to.round() as i32).map(|x| x as f32 + 0.5);
        let has_one = |x: &f32| found.iter().any(|mark| mark.0 < *x && *x < mark.1);
        pixels.filter(has_one).count() as f32
    };
    let words = ["שלום", "Leipzig", "מחר", "14", "20", "בבוקר"].map(|word| (word, of(word)[0]));
    for part in [
        "שלום Leipzig",
        "Leipzig מחר",
        "מחר 14",
        "20 בבוקר",
        "Leipzig מחר 14:20",
        line,
    ] {
        let found = of(part);
        for (word, (from, to, _)) in words {
            let expected = if part.contains(word) { to - from } else { 0.0 };
            let width = marked(&found, from, to);
            assert!(
                (width - expected).abs() < 2.5,
                "{word} in {part}: {found:?}"
            );
        }
    }
    // Two letters and the space between them, not half of the line.
    let width = marked(&of("ם L"), 0.0, 720.0);
    assert!((12.0..30.0).contains(&width), "{width}");
}

#[test]
fn a_row_marks_only_what_it_shows() {
    let fixture = Fixture::new(Vec::new());
    let mut line = "word ".repeat(40);
    line.push_str("end");
    fixture.set_rows(vec![row_with(&line, "end")]);
    assert_eq!(marks(&fixture), []);

    fixture.set_rows(vec![row_with(&line, &line)]);
    let found = marks(&fixture);
    let mut label = ElementHandle::find_by_element_id(&fixture.window, "SheetRow::title");
    let label = label.next().unwrap();
    let (left, right) = {
        let left = label.absolute_position().x;
        (left, left + label.size().width)
    };
    assert_eq!(found.len(), 1);
    // The ellipsis is no part of it.
    assert!(found[0].0 == left && found[0].1 < right && found[0].1 > right - 20.0);

    let line = "שלום ".repeat(40) + "סוף";
    fixture.set_rows(vec![row_with(&line, "סוף")]);
    assert_eq!(marks(&fixture), []);
    fixture.set_rows(vec![row_with(&line, &line)]);
    let found = marks(&fixture);
    assert!(near(found[0].1, right) && found[0].0 > left && found[0].0 < left + 20.0);
}

fn preview_with(kind: PreviewKind, text: &str, part: &str) -> PreviewData {
    let found: Vec<_> = text
        .match_indices(part)
        .filter(|(_, part)| !part.is_empty())
        .map(|(at, part)| at..at + part.len())
        .collect();
    PreviewData {
        kind,
        text: text.into(),
        matches: spans(text, &found),
        rtl: is_rtl(text),
        ..Default::default()
    }
}

#[test]
fn matches_are_marked_in_the_preview() {
    let fixture = Fixture::new(clips(1));
    let show = |kind, text: &str, part: &str| {
        fixture.window.set_preview(preview_with(kind, text, part));
        marks(&fixture)
    };
    let edges = || {
        show(PreviewKind::Prose, "a", "a");
        let mut found = ElementHandle::find_by_accessible_label(&fixture.window, "a");
        let text = found.next().unwrap();
        let left = text.absolute_position().x;
        (left, left + text.size().width)
    };
    let (left, _) = edges();

    let [first, second] = show(PreviewKind::Prose, "le\n\nand eleven", "le")[..] else {
        panic!("not two")
    };
    assert!(first.0 == left && second.0 > left && second.2 > first.2);
    // A new search in the same clip.
    assert_eq!(show(PreviewKind::Prose, "le\n\nand eleven", "and").len(), 1);

    // One that goes on below ends with the last word there and goes on at the left.
    let text = format!("{}twelve letters", "word ".repeat(12));
    for wide in [480.0, 520.0, 560.0, 600.0, 640.0] {
        fixture.send(WindowEvent::Resized {
            size: LogicalSize::new(wide, 440.0),
        });
        let (left, right) = edges();
        let lines = show(PreviewKind::Prose, &text, "word word word twelve letters");
        assert!(lines.len() <= 2, "{lines:?}");
        if let [above, below] = lines[..] {
            let ends = above.1 < right && below.1 < right;
            assert!(ends && below.0 == left && below.2 > above.2, "{lines:?}");
        }
    }

    let (left, right) = edges();
    for text in [
        "https://example.org/".repeat(7),
        "東京都渋谷区".repeat(12),
        "שלום ".repeat(25),
    ] {
        let found = show(PreviewKind::Prose, &text, &text);
        assert!(found.len() > 1, "{text}: {found:?}");
        let first = if is_rtl(&text) {
            near(found[0].1, right)
        } else {
            found[0].0 == left
        };
        assert!(first, "{text}: {found:?}");
        for line in &found[..found.len() - 1] {
            assert!(
                line.1 - line.0 > 0.7 * (right - left).min(200.0),
                "{line:?}"
            );
        }
    }

    for kind in [PreviewKind::Prose, PreviewKind::Code] {
        let (top, line) = (show(kind, "one line", "line")[0].2, "one line");
        let down = top - fixture.top_of(line);
        assert!((0.0..4.0).contains(&down), "{down} below the line");
    }

    // Tabs and a break after "= " move what is behind them.
    let code = "\tlet everything_that_is_found = \"a longer text than fits in\";";
    let found = show(
        PreviewKind::Code,
        code,
        "let everything_that_is_found = \"a longer text",
    );
    let let_ = show(PreviewKind::Code, code, "let")[0];
    assert_eq!(found[0].0, let_.0);
    assert!(let_.0 > left + 20.0);

    // What measured them is gone.
    let fields = ElementQuery::from_root(&fixture.window).match_inherits("TextInput");
    assert_eq!(fields.find_all().len(), 1);
}

#[test]
fn matches_are_marked_in_files_and_colours() {
    let fixture = Fixture::new(clips(1));
    let files = |count: usize, first: usize| {
        let file = |n: usize| PreviewFile {
            name: format!("file {n}").into(),
            name_matches: spans("file", if n >= first { &[0..4] } else { &[] }),
            folder: "/home/mira".into(),
            folder_matches: spans("/home", &[1..5]),
        };
        fixture.window.set_preview(PreviewData {
            kind: PreviewKind::Files,
            files: ModelRc::new((0..count).map(file).collect::<VecModel<_>>()),
            first_file: first as i32,
            ..Default::default()
        });
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        marks(&fixture)
    };
    // The folder and three names.
    assert_eq!(files(3, 0).len(), 4);
    let top = fixture.top_of("file 0");

    let found = files(200, 100);
    let mark = fixture.top_of("file 100");
    assert!(
        mark > top && mark < top + 60.0 && near(found[0].2, mark + 2.0),
        "{found:?} {mark}"
    );
    files(200, 199);
    assert!(fixture.top_of("file 199") < 480.0);
    files(200, 0);
    assert_eq!(fixture.top_of("file 0"), top);

    // Sheet paints its page with the colour.
    fixture
        .window
        .global::<Theme>()
        .set_look(LookName::Workbench);
    fixture
        .window
        .set_preview(preview_with(PreviewKind::Colour, "#2F6F62", "6F"));
    assert_eq!(marks(&fixture).len(), 1);
}

#[test]
fn the_preview_starts_at_the_first_match() {
    let fixture = Fixture::new(clips(1));
    let lines = |name: &str| format!("a line\n{}{name}\n{0}", "\n".repeat(60));
    let show = |kind, text: &str, part: &str| {
        fixture.window.set_preview(preview_with(kind, text, part));
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
        fixture.top_of(text)
    };
    for (kind, width) in [(PreviewKind::Prose, 800.0), (PreviewKind::Code, 760.0)] {
        let top = show(kind, "short", "");
        let text = lines("needle");
        assert!(show(kind, &text, "needle") < top);
        let mark = marks(&fixture)[0].2;
        assert!(
            mark > top + 20.0 && mark < top + 100.0,
            "{mark} below {top}"
        );
        // A person can still scroll, and a new size does not go back.
        fixture.scroll(500.0, 200.0, -100.0);
        let scrolled = fixture.top_of(&text);
        fixture.send(WindowEvent::Resized {
            size: LogicalSize::new(width, 440.0),
        });
        marks(&fixture);
        assert_eq!(fixture.top_of(&text), scrolled);

        // Another search in it, one that is found at once, one at the end, and none.
        assert_eq!(show(kind, &text, "line"), top);
        assert!(show(kind, &format!("{}end", "\n".repeat(60)), "end") < top);
        let mark = marks(&fixture)[0].2;
        assert!(mark > top && mark < 400.0, "{mark}");
        show(kind, &text, "needle");
        assert_eq!(show(kind, &lines("other"), ""), top);
    }
}

#[test]
fn a_match_far_inside_a_clip_is_in_sight_in_every_look() {
    let fixture = Fixture::new(clips(3));
    let clips = fixture.window.global::<Clips>();
    let around = "a line\n".repeat(200);
    let text = format!("{around}needle\n{around}");
    for look in LOOKS {
        fixture.window.global::<Theme>().set_look(look);
        clips.set_previewing(true);
        for kind in [PreviewKind::Prose, PreviewKind::Code] {
            fixture
                .window
                .set_preview(preview_with(kind, &text, "needle"));
            i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
            let found = marks(&fixture);
            let height = fixture.window.window().size().height as f32;
            assert_eq!(found.len(), 1, "{look:?}");
            assert!(
                (0.0..height - 20.0).contains(&found[0].2),
                "{look:?}: {found:?}"
            );
        }
    }
}

#[test]
fn code_that_loses_its_matches_starts_at_the_top() {
    let fixture = Fixture::new(clips(1));
    let show = |preview: &PreviewData| {
        fixture.window.set_preview(preview.clone());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    };
    let needle = "\n".repeat(60) + "needle";
    let below = preview_with(PreviewKind::Code, &needle, "needle");
    let files = PreviewData {
        kind: PreviewKind::Files,
        ..Default::default()
    };
    // Tabs become spaces, so there is nothing to mark.
    let text = "\ta line\n".repeat(60);
    let tabs = preview_with(PreviewKind::Code, &text, "\t");
    show(&tabs);
    let top = fixture.top_of(&text);
    for between in [None, Some(&files)] {
        show(&below);
        assert!(fixture.top_of(&needle) < top);
        between.into_iter().for_each(show);
        show(&tabs);
        assert_eq!(marks(&fixture), []);
        assert_eq!(fixture.top_of(&text), top);
    }
}

/// Counts how often each row is asked for.
struct Counted {
    rows: VecModel<ClipRow>,
    asked: RefCell<Vec<usize>>,
}

impl Model for Counted {
    type Data = ClipRow;

    fn row_count(&self) -> usize {
        self.rows.row_count()
    }

    fn row_data(&self, row: usize) -> Option<ClipRow> {
        self.asked.borrow_mut().push(row);
        self.rows.row_data(row)
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        self.rows.model_tracker()
    }
}

#[test]
fn every_visible_row_is_asked_for_once() {
    let fixture = Fixture::new(Vec::new());
    let rows = Rc::new(Counted {
        rows: VecModel::from(clips(1000)),
        asked: RefCell::default(),
    });
    fixture.window.set_rows(rows.clone().into());
    let built = fixture.built_rows().len();
    let mut asked = rows.asked.take();
    asked.sort();
    assert_eq!(asked, (0..built).collect::<Vec<_>>());
}

#[test]
fn kept_clips_sit_under_one_divider() {
    let mut rows = clips(6);
    rows[2].pinned = true;
    rows[2].starts_section = true;
    rows[3].pinned = true;
    rows[4].starts_section = true;
    let fixture = Fixture::new(rows);
    // The selected row is higher.
    fixture.window.set_selected(5);

    let dividers: Vec<_> =
        ElementHandle::find_by_element_id(&fixture.window, "SheetList::heading").collect();
    assert_eq!(dividers.len(), 1);

    let rows = fixture.built_rows();
    let divider = dividers[0].absolute_position().y;
    assert!(rows[1].absolute_position().y < divider);
    assert!(divider < rows[2].absolute_position().y);
    let step = |row: usize| rows[row + 1].absolute_position().y - rows[row].absolute_position().y;
    assert_eq!(step(2), step(0));
    assert!(step(3) > step(0));
}

#[test]
fn the_number_of_files_is_never_cut() {
    let files = |name: &str, more: &str| ClipRow {
        line: name.into(),
        more: more.into(),
        spoken_age: "3 minutes ago".into(),
        ..of_kind(PreviewKind::Files)
    };
    let long = "the-lease-that-everyone-who-lives-in-this-flat-has-signed.pdf";
    let fixture = Fixture::new(vec![
        files("lease.pdf", "20+"),
        files(long, "20+"),
        files("lease.pdf", ""),
    ]);
    let places = |id: &str| -> Vec<(f32, f32)> {
        let found = ElementHandle::find_by_element_id(&fixture.window, id);
        let place = |element: ElementHandle| {
            let x = element.absolute_position().x;
            (x, x + element.size().width)
        };
        found.map(place).collect()
    };
    for width in [480.0, 720.0] {
        fixture.send(WindowEvent::Resized {
            size: LogicalSize::new(width, 440.0),
        });
        let (names, counts) = (places("SheetRow::title"), places("SheetRow::more"));
        let [short, cut, _] = counts[..] else {
            panic!("{counts:?}")
        };
        for (count, name) in counts.iter().zip(&names).take(2) {
            assert!(count.0 > name.1, "{counts:?} {names:?}");
        }
        // The layout rounds to whole pixels.
        assert!(near(cut.1 - cut.0, short.1 - short.0), "{counts:?}");
    }

    let rows = fixture.built_rows();
    let heard = |row: usize| rows[row].accessible_label().unwrap();
    assert_eq!(heard(0), "lease.pdf and 20+ more, 3 minutes ago");
    assert_eq!(heard(2), "lease.pdf, 3 minutes ago");
}

#[test]
fn the_text_ends_before_the_age() {
    let mut rows = clips(3);
    rows[0].age = "now".into();
    rows[0].age_unit = "".into();
    let fixture = Fixture::new(rows);

    let ages = ElementHandle::find_by_element_id(&fixture.window, "SheetRow::age");
    let lines = ElementHandle::find_by_element_id(&fixture.window, "SheetRow::title");
    let mut checked = 0;
    for (age, line) in ages.zip(lines) {
        assert!(line.absolute_position().x + line.size().width <= age.absolute_position().x);
        checked += 1;
    }
    assert_eq!(checked, 3);
}

#[test]
fn a_chosen_theme_can_go_back_to_the_system() {
    let fixture = Fixture::new(clips(1));
    let theme = fixture.window.global::<Theme>();
    let system = fixture.window.global::<Palette>();
    let is_dark = || luminance(theme.get_surface()) < 0.2;
    for (from_system, dark) in [(ColorScheme::Dark, true), (ColorScheme::Light, false)] {
        system.set_color_scheme(from_system);
        assert_eq!(is_dark(), dark);
        theme.set_wanted(ColorScheme::Light);
        assert!(!is_dark());
        theme.set_wanted(ColorScheme::Dark);
        assert!(is_dark());
        theme.set_wanted(ColorScheme::Unknown);
        assert_eq!(is_dark(), dark);
    }
}

#[test]
fn the_shared_parts_keep_their_contrast_in_every_look() {
    use hoardling::LookName::*;
    let fixture = Fixture::new(clips(1));
    let t = fixture.window.global::<Theme>();
    for look in [Sheet, Menu, Workbench, Glide, Still, Inset] {
        t.set_look(look);
        for scheme in [ColorScheme::Light, ColorScheme::Dark] {
            t.set_wanted(scheme);
            for high in [false, true] {
                t.set_hc(high);
                let passes = |ink, ground, least| {
                    let ratio = contrast(ink, ground);
                    assert!(
                        ratio >= least,
                        "{look:?} {scheme:?} high={high} {ink:?} on {ground:?} is {ratio:.2}"
                    );
                };
                for ground in [t.get_sheet(), t.get_list(), t.get_hover(), t.get_marked()] {
                    passes(t.get_text(), ground, 4.5);
                    passes(t.get_quiet(), ground, 4.5);
                    passes(t.get_control_line(), ground, 3.0);
                    passes(t.get_focus(), ground, 3.0);
                }
                for ground in [t.get_sheet(), t.get_list(), t.get_hover()] {
                    passes(t.get_danger(), ground, 4.5);
                }
                passes(t.get_text(), t.get_refused(), 4.5);
                if high {
                    passes(t.get_found(), t.get_sheet(), 4.5);
                    passes(t.get_found_on_marked(), t.get_marked(), 4.5);
                    passes(t.get_found_on_accent(), t.get_selected(), 4.5);
                } else {
                    passes(t.get_text(), t.get_found(), 4.5);
                    passes(t.get_text(), t.get_found_on_marked(), 4.5);
                    passes(t.get_on_accent(), t.get_found_on_accent(), 4.5);
                }
                passes(t.get_on_match(), t.get_match(), 4.5);
                passes(t.get_on_accent(), t.get_accent(), 4.5);
                passes(t.get_on_selected(), t.get_selected(), 4.5);
                passes(t.get_mark(), t.get_sheet(), 3.0);
                passes(
                    if t.get_outline() {
                        t.get_on_accent()
                    } else {
                        t.get_accent()
                    },
                    t.get_sheet(),
                    3.0,
                );
                passes(
                    if t.get_bookmark() {
                        t.get_focus()
                    } else if t.get_outline() {
                        t.get_on_selected()
                    } else {
                        t.get_selected()
                    },
                    t.get_sheet(),
                    3.0,
                );
            }
        }
    }
}

#[test]
fn accents_keep_text_and_edges_visible_on_all_the_grounds() {
    use hoardling::settings::{Look, Settings};
    let fixture = Fixture::new(clips(1));
    let t = fixture.window.global::<Theme>();
    let rgb = Color::from_rgb_u8;
    for look in Look::ALL {
        hoardling::themes::apply(
            &fixture.window,
            &Settings {
                look,
                accent: hoardling::settings::Accent::Colour("teal".into()),
                ..Settings::default()
            },
            &Lang::new("en", &[]),
        );
        assert_eq!(t.get_accent(), rgb(0, 108, 113));
        for scheme in [ColorScheme::Light, ColorScheme::Dark] {
            t.set_wanted(scheme);
            t.set_dye(Color::default());
            let pairs = match look {
                Look::Sheet => [(0x00569f, 0x00569f), (0x8ed0ff, 0x8ed0ff)],
                Look::Menu => [(0x96134f, 0x96134f), (0xa01a57, 0xf7acc9)],
                Look::Workbench => [(0x48698a, 0x285a8b), (0x3f6080, 0xffd369)],
                Look::Glide => [(0x1756a7, 0x1756a7), (0xaed2ff, 0xaed2ff)],
                Look::Still => [(0x64399d, 0x64399d), (0xe2d3ff, 0xe2d3ff)],
                Look::Inset => [(0x30332f, 0x30332f), (0xdee2da, 0xdee2da)],
            };
            let (fill, fine) = pairs[usize::from(scheme == ColorScheme::Dark)];
            assert_eq!(t.get_accent().as_argb_encoded() & 0xffffff, fill);
            assert_eq!(t.get_focus().as_argb_encoded() & 0xffffff, fine);
            let extra = if scheme == ColorScheme::Dark {
                [rgb(32, 38, 46), rgb(22, 28, 36), rgb(54, 67, 83)]
            } else {
                [rgb(255, 255, 255), rgb(237, 242, 247), rgb(241, 245, 249)]
            };
            let grounds = [
                t.get_sheet(),
                t.get_list(),
                t.get_hover(),
                t.get_marked(),
                extra[0],
                extra[1],
                if look == Look::Sheet {
                    extra[2]
                } else {
                    extra[1]
                },
            ];
            let danger = t.get_danger();
            let found = t.get_found();
            let check = |fill| {
                t.set_dye(fill);
                assert_eq!(t.get_accent(), fill);
                if look == Look::Workbench {
                    let strip = if t.get_swap_enter() {
                        rgb(20, 32, 43)
                    } else {
                        rgb(255, 211, 105)
                    };
                    assert_eq!(t.get_enter_fill(), strip);
                    assert!(contrast(t.get_enter_fill(), fill) >= 3.);
                    assert!(contrast(t.get_enter_ink(), strip) >= 4.5);
                }
                assert!(contrast(t.get_on_selected(), t.get_selected()) >= 4.5);
                assert_eq!(t.get_bookmark(), look == Look::Sheet);
                if !t.get_bookmark() {
                    assert_eq!(t.get_selected(), fill);
                }
                assert_eq!(t.get_danger(), danger);
                assert_eq!(t.get_found(), found);
                assert!(contrast(t.get_on_accent(), fill) >= 4.5);
                for ground in grounds {
                    assert!(
                        contrast(t.get_focus(), ground) >= 4.5,
                        "{look:?} {scheme:?} {fill:?} {ground:?}"
                    );
                    assert!(contrast(t.get_outline_ink(), ground) >= 3.);
                }
            };
            for r in (0..=255).step_by(30) {
                for g in (0..=255).step_by(30) {
                    for b in (0..=255).step_by(30) {
                        check(rgb(r, g, b));
                    }
                }
            }
            for &(_, value) in hoardling::settings::Accent::DYES {
                let [_, r, g, b] = value.to_be_bytes();
                check(rgb(r, g, b));
            }
            for fill in [
                danger,
                rgb(255, 255, 255),
                rgb(255, 255, 0),
                rgb(119, 119, 119),
                rgb(128, 128, 128),
            ] {
                check(fill);
            }
            t.set_hc(true);
            assert_eq!(t.get_accent(), t.get_highlight());
            t.set_hc(false);
        }
    }
}

#[test]
fn version_one_files_keep_their_colours_over_each_look() {
    use hoardling::settings::{Look, Settings};
    use hoardling::themes::{Base, built_in};
    let fixture = Fixture::new(clips(1));
    let t = fixture.window.global::<Theme>();
    for look in Look::ALL {
        for name in ["night", "pale"] {
            let settings = Settings {
                look,
                accent: hoardling::settings::Accent::System,
                theme_file: Some(format!("tests/themes/{name}.toml")),
                ..Settings::default()
            };
            hoardling::themes::apply(&fixture.window, &settings, &Lang::new("en", &[]));
            t.set_dye(Color::from_rgb_u8(255, 255, 0));
            assert_ne!(t.get_accent(), t.get_dye());
            let row = t.get_row();
            assert_eq!(t.get_selected(), t.get_accent());
            assert!(contrast(t.get_found_on_accent(), t.get_selected()) >= 4.5);
            assert!(!t.get_bookmark());
            if name == "night" {
                assert_eq!(t.get_sheet(), Color::from_rgb_u8(16, 24, 32));
            } else {
                let old = built_in(Base::Light);
                assert_eq!(t.get_surface(), old.surface.into());
                assert_eq!(t.get_accent(), old.accent.into());
                assert_eq!(t.get_control_line(), t.get_text());
                assert_eq!(t.get_quiet(), t.get_text());
            }
            for ground in [t.get_sheet(), t.get_hover(), t.get_marked()] {
                assert!(contrast(t.get_quiet(), ground) >= 4.5);
                assert!(contrast(t.get_control_line(), ground) >= 3.);
                assert!(contrast(t.get_focus(), ground) >= 3.);
            }
            t.set_hc(true);
            assert_eq!(t.get_row(), row);
            assert_ne!(t.get_surface(), t.get_file().surface);
        }
    }
}

/// Contrast ratio as WCAG 2 defines it.
fn contrast(a: Color, b: Color) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn luminance(colour: Color) -> f32 {
    let linear = |channel: u8| {
        let value = f32::from(channel) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(colour.red()) + 0.7152 * linear(colour.green()) + 0.0722 * linear(colour.blue())
}

#[test]
fn a_screen_reader_hears_what_is_selected() {
    let mut rows = clips(3);
    rows[0].pinned = true;
    let fixture = Fixture::new(rows);
    assert_eq!(fixture.heard(), "clip 1, 3 minutes ago, kept");
    assert_eq!(
        fixture.built_rows()[0].accessible_label().unwrap(),
        "clip 1, 3 minutes ago, kept"
    );
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.heard(), "clip 2, 3 minutes ago");

    fixture.set_rows(Vec::new());
    assert_eq!(fixture.heard(), "Nothing copied yet");
}

#[test]
fn a_screen_reader_hears_how_many() {
    let fixture = Fixture::new(clips(3));
    let status = |text: &str| {
        fixture.window.set_status(text.into());
        i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    };
    // The first match changes with every key, and nobody wants to hear each of them.
    for (letter, count) in [("a", 30), ("b", 12)] {
        fixture.type_text(letter);
        fixture.set_rows(clips(count + 1).split_off(1));
        assert_eq!(fixture.heard(), "clip 1, 3 minutes ago");
    }
    status("12 matches");
    assert_eq!(fixture.heard(), "12 matches");
    fixture.type_text("c");
    fixture.set_rows(clips(3).split_off(1));
    assert_eq!(fixture.heard(), "12 matches");
    status("2 matches");
    assert_eq!(fixture.heard(), "2 matches");

    fixture.press(Key::DownArrow);
    assert_eq!(fixture.heard(), "clip 3, 3 minutes ago");
    assert_eq!(fixture.window.get_status(), "");
    let weak = fixture.window.as_weak();
    fixture.window.global::<Clips>().on_moved(move |_, held| {
        if held.shift {
            weak.unwrap().set_status("2 clips selected".into());
        }
    });
    fixture.press_with(Key::Shift, Key::UpArrow);
    assert_eq!(fixture.heard(), "2 clips selected");
    fixture.built_rows()[0].mock_single_click(PointerEventButton::Left);
    assert_eq!(fixture.heard(), "clip 2, 3 minutes ago");

    // Without a search again.
    fixture.type_text("d");
    status("1 match");
    fixture.press(Key::Escape);
    assert_eq!(fixture.heard(), "clip 2, 3 minutes ago");
}

#[test]
fn a_hidden_window_says_nothing() {
    let fixture = Fixture::new(clips(3));
    fixture.type_text("a");
    fixture.window.set_status("3 matches".into());
    fixture.send(WindowEvent::WindowActiveChanged(false));
    assert_eq!(fixture.heard(), "");
    fixture.set_rows(Vec::new());
    assert_eq!(fixture.heard(), "");
    fixture.set_rows(clips(2));
    fixture.send(WindowEvent::WindowActiveChanged(true));
    assert_eq!(fixture.heard(), "clip 1, 3 minutes ago");
}

#[test]
fn delete_brings_a_scrolled_list_back() {
    let fixture = Fixture::new(Vec::new());
    let rows = Rc::new(VecModel::from(clips(1000)));
    fixture.window.set_rows(rows.clone().into());
    let weak = fixture.window.as_weak();
    fixture.window.global::<Clips>().on_removed(move |index| {
        rows.remove(index as usize);
        weak.unwrap().set_selected(index);
    });
    fixture.press(Key::DownArrow);
    for next in ["clip 3, 3 minutes ago", "clip 4, 3 minutes ago"] {
        fixture.scroll(100.0, 200.0, -5000.0);
        assert!(fixture.built_rows()[0].accessible_item_index() > Some(20));
        fixture.press(Key::Delete);
        assert!((49.0..300.0).contains(&fixture.top_of(next)));
    }
}

#[test]
fn clicks_with_control_only_mark() {
    let fixture = Fixture::new(Vec::new());
    let rows = Rc::new(VecModel::from(clips(1000)));
    fixture.window.set_rows(rows.clone().into());
    let weak = fixture.window.as_weak();
    let model = rows.clone();
    // One of the marked clips has to be the selected one.
    fixture
        .window
        .global::<Clips>()
        .on_moved(move |index, held| {
            assert!(held.control);
            let mut row = model.row_data(index as usize).unwrap();
            row.marked = !row.marked;
            let marked = row.marked;
            model.set_row_data(index as usize, row);
            weak.unwrap().set_selected(if marked { index } else { 0 });
        });
    fixture.scroll(100.0, 200.0, -5000.0);
    let row = fixture.built_rows().swap_remove(4);
    let label = row.accessible_label().unwrap();
    let index = row.accessible_item_index().unwrap();
    let top = fixture.top_of(&label);

    fixture.key_down(Key::Control);
    for (marked, selected) in [(true, index), (false, 0), (true, index)] {
        fixture.click(100.0, top + 14.0);
        assert_eq!(rows.row_data(index).unwrap().marked, marked);
        assert_eq!(fixture.window.get_selected(), selected as i32);
        assert_eq!(fixture.top_of(&label), top, "the list stays");
    }
    fixture.key_up(Key::Control);
    assert_eq!(fixture.calls(), [], "nothing is pasted");
}

#[test]
fn a_screen_reader_pastes_the_row_it_is_on() {
    let mut rows = clips(5);
    rows[0].marked = true;
    rows[1].marked = true;
    let fixture = Fixture::new(rows);
    let rows = fixture.window.get_rows();
    let model = rows.clone();
    fixture.window.global::<Clips>().on_moved(move |_, held| {
        assert!(!held.shift && !held.control);
        for (at, mut row) in model.iter().enumerate() {
            row.marked = false;
            model.set_row_data(at, row);
        }
    });
    fixture.built_rows()[4].invoke_accessible_default_action();
    assert_eq!(fixture.calls(), [Call::Chosen(4, false)]);
    assert_eq!(fixture.window.get_selected(), 4);
    let marked = rows.iter().any(|row| row.marked);
    assert!(!marked, "the app pastes every marked clip");
}

#[test]
fn an_input_method_gets_the_keys_while_it_composes() {
    let fixture = Fixture::new(clips(9));
    let compose = |event_type, preedit: &str, text: &str| {
        let mut event = InternalKeyEvent {
            event_type,
            preedit_text: preedit.into(),
            ..Default::default()
        };
        event.key_event.text = text.into();
        fixture.send(WindowEvent::internal(event));
    };
    compose(
        KeyEventType::UpdateComposition,
        "\u{306b}\u{307b}\u{3093}",
        "",
    );
    for key in [
        Key::Return,
        Key::Escape,
        Key::Delete,
        Key::Backspace,
        Key::DownArrow,
        Key::PageDown,
    ] {
        fixture.press(key);
    }
    fixture.key_down(Key::Control);
    fixture.press("3");
    fixture.key_up(Key::Control);
    assert_eq!(fixture.calls(), []);
    assert_eq!(fixture.window.get_selected(), 0);

    compose(KeyEventType::CommitComposition, "", "\u{65e5}\u{672c}");
    fixture.press(Key::Return);
    let search = Call::Search("\u{65e5}\u{672c}".into());
    assert_eq!(fixture.calls(), [search, Call::Chosen(0, false)]);
}

#[test]
fn backspace_corrects_the_search_and_removes_no_clip() {
    let mut keys = Keymap::default();
    assert!(keys.bind("delete", Some("Backspace")).is_err());
    let held = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    let chord = format!("{held}+Backspace");
    keys.bind("delete", Some(&chord)).unwrap();
    let fixture = Fixture::with_keys(clips(3), keys);
    fixture.type_text("ab");
    for left in ["a", "", ""] {
        fixture.press(Key::Backspace);
        assert_eq!(fixture.window.get_query(), left);
    }
    assert_eq!(fixture.calls().len(), 4, "all of them searches");
    // Slint says Control for Cmd on macOS.
    fixture.press_with(Key::Control, Key::Backspace);
    assert_eq!(fixture.calls(), [Call::Removed(0)]);
}

#[test]
fn alt_types_nothing_except_on_macos() {
    let fixture = Fixture::new(clips(3));
    fixture.key_down(Key::Alt);
    fixture.type_text("kp");
    fixture.press(Key::PageDown);
    fixture.key_up(Key::Alt);
    let mac = cfg!(target_os = "macos");
    assert_eq!(fixture.window.get_query(), if mac { "kp" } else { "" });
    fixture.type_text("q");
    assert_eq!(fixture.window.get_query(), if mac { "kpq" } else { "q" });
}

#[test]
fn every_control_has_an_accessible_name() {
    let mut rows = clips(3);
    rows[2].pinned = true;
    rows[2].starts_section = true;
    let fixture = Fixture::new(rows);
    fixture.texts();
    let previews = [
        PreviewKind::Nothing,
        PreviewKind::Prose,
        PreviewKind::Code,
        PreviewKind::Colour,
        PreviewKind::Image,
        PreviewKind::Files,
    ];

    assert_named(&fixture);
    for kind in previews {
        fixture.window.set_preview(PreviewData {
            kind,
            text: "text".into(),
            source: "Notes".into(),
            detail: "4 characters".into(),
            files: ModelRc::new(VecModel::from(vec![
                PreviewFile {
                    name: "a.txt".into(),
                    folder: "".into(),
                    ..Default::default()
                },
                PreviewFile {
                    name: "b.txt".into(),
                    folder: "/tmp".into(),
                    ..Default::default()
                },
            ])),
            ..Default::default()
        });
        for role in [AccessibleRole::TextInput, AccessibleRole::List] {
            assert!(!fixture.with_role(role).is_empty(), "no {role:?}");
        }
        assert_eq!(fixture.built_rows().len(), 3);

        assert_named(&fixture);
    }
}

fn assert_named(fixture: &Fixture) {
    for element in ElementQuery::from_root(&fixture.window).find_all() {
        let role = element.accessible_role().unwrap_or(AccessibleRole::None);
        let name = element.accessible_label().unwrap_or_default();
        assert!(
            role == AccessibleRole::None || !name.trim().is_empty(),
            "{role:?} {:?} without a name",
            element.id()
        );
    }
}
