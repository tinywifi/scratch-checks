//! One screen after the other in the place of the clips.

mod desk;

use desk::*;
use hoardling::commands::LISTS;
use hoardling::help;
use hoardling::hotkeys::{Press, record_window};
use hoardling::keys::Stroke;
use hoardling::lang::Lang;
use hoardling::notice_queue::Cause;
use hoardling::screens::commands::{answer, fitting};
use hoardling::screens::{Head, News, Page};
use hoardling::settings::Settings;
use hoardling::view::{Call, View};
use hoardling::worker::Job;
use hoardling::{
    Clips, Commands, Frame, KeyHint, KeyList, MainWindow, PickRow, Screen, SettingKind,
    SettingLine, SettingRow,
};
use hoardling::{SettingsSection, help::Control};
use hoardling_core::{ClipId, Store};
use hoardling_sys::{Event, Platform};
use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::fs;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

const SCREENS: [Screen; 11] = [
    Screen::Commands,
    Screen::Groups,
    Screen::Text,
    Screen::Settings,
    Screen::Rules,
    Screen::Keys,
    Screen::Editor,
    Screen::Compare,
    Screen::Qr,
    Screen::Status,
    Screen::Transfer,
];

/// These have the field of the window as their own.
const SEARCHED: [Screen; 5] = [
    Screen::Commands,
    Screen::Groups,
    Screen::Text,
    Screen::Settings,
    Screen::Keys,
];

/// The rows of a question.
fn yes(_: &str) -> Vec<PickRow> {
    vec![answer("yes", "Yes", "")]
}

/// Until a second Enter or click counts again.
fn pause() {
    mock_elapsed_time(Duration::from_millis(501));
}

impl App {
    fn arrived(&self, at: Screen) {
        self.until(&format!("the screen {at:?}"), |app| {
            let window = app.window();
            app.view.shown() == at && window.global::<Frame>().get_shown() == at
        });
        // The screen takes the focus once it is built.
        self.activate(true);
        settle();
    }

    fn activate(&self, active: bool) {
        let window = self.window();
        let event = WindowEvent::WindowActiveChanged(active);
        window.window().dispatch_event(event);
        settle();
    }

    fn go(&self, to: Screen) {
        self.view.go(to, "");
        self.arrived(to);
    }

    fn has_title(&self) -> bool {
        let window = self.window();
        !window.global::<Frame>().get_title().is_empty()
    }

    fn click(&self, x: f32, y: f32) {
        self.click_now(x, y);
        settle();
    }

    /// In the same turn as what came before it.
    fn click_now(&self, x: f32, y: f32) {
        let (window, position) = (self.window(), LogicalPosition::new(x, y));
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            window.window().dispatch_event(event);
        }
    }

    /// As winit reports a key before Slint gets it.
    fn strike(&self, code: &str, key: Key) {
        assert!(!self.view.on_press(plain(code), false));
        self.press(key);
        self.view.on_release(code);
    }

    fn pastes(&self) -> usize {
        let calls = self.fake.calls();
        calls.iter().filter(|call| **call == "write").count()
    }

    fn written_text(&self) -> String {
        let written = self.fake.written();
        String::from_utf8(written[0].data.clone()).unwrap()
    }

    fn previewed(&self) -> String {
        self.window().get_preview().text.into()
    }

    fn offered(&self) -> Vec<String> {
        let window = self.window();
        let rows = window.global::<Commands>().get_rows();
        rows.iter().map(|row| row.id.into()).collect()
    }
}

/// A screen of the tests. It is shown as `Status`, which is empty without its texts.
#[derive(Default)]
struct Probe {
    works: Cell<bool>,
    shown: Cell<u32>,
    hidden: Cell<u32>,
    left: Cell<u32>,
    answers: RefCell<Vec<&'static str>>,
    news: RefCell<Vec<News>>,
    records: Cell<bool>,
    strokes: RefCell<Vec<String>>,
    /// Goes up in the history when the page is left.
    saved: Arc<AtomicU32>,
}

impl Page for Probe {
    fn head(&self, _: &Lang) -> Head {
        Head::Title("Probe".into())
    }

    fn show(self: Rc<Self>, _: &Rc<View>, _: &MainWindow, _: &str) {
        self.shown.set(self.shown.get() + 1);
    }

    fn hide(&self, _: &Rc<View>, _: &MainWindow) {
        self.hidden.set(self.hidden.get() + 1);
        // The field hands over its text after this.
        assert_eq!(self.left.get(), 0);
    }

    fn leave(&self, view: &Rc<View>, _: &MainWindow) {
        self.left.set(self.left.get() + 1);
        let saved = self.saved.clone();
        view.send(Job::With(Box::new(move |_| {
            saved.fetch_add(1, Ordering::SeqCst);
            Box::new(|_| {})
        })));
    }

    fn keys(&self, _: &View, _: &MainWindow) -> Vec<KeyHint> {
        Vec::new()
    }

    fn stays(&self) -> bool {
        self.works.get()
    }

    fn record(&self, _: &Rc<View>, _: &MainWindow, stroke: Stroke) -> bool {
        self.strokes.borrow_mut().push(match stroke {
            Stroke::Down { press, repeat } => {
                format!("down {} {} {repeat}", press.code, press.ctrl)
            }
            Stroke::Up(code) => format!("up {code}"),
        });
        self.records.get()
    }

    fn follow(&self, _: &Rc<View>, _: &MainWindow, news: News) {
        self.news.borrow_mut().push(news);
    }
}

fn probe(app: &App) -> Rc<Probe> {
    let page = Rc::new(Probe::default());
    app.view.go_with(Screen::Status, page.clone());
    app.arrived(Screen::Status);
    page
}

fn nothing() -> Call {
    Box::new(|_| {})
}

fn history_with(text: &str) -> Store {
    let mut store = Store::in_memory().unwrap();
    store.add(&capture(text)).unwrap();
    store
}

/// The history does nothing else until the sender is dropped.
fn hold_up(app: &App) -> mpsc::Sender<()> {
    let (go_on, may_go_on) = mpsc::channel::<()>();
    app.view.send(Job::With(Box::new(move |_| {
        let _ = may_go_on.recv();
        nothing()
    })));
    go_on
}

/// `next` is there once the sender is dropped.
fn reopen(app: &App, next: Store) -> mpsc::Sender<()> {
    let (go_on, may_go_on) = mpsc::channel::<()>();
    app.view.send(Job::Reopen(Box::new(move || {
        let _ = may_go_on.recv();
        (Some(next), nothing())
    })));
    go_on
}

#[test]
fn every_screen_opens_and_closes_by_escape() {
    let app = App::open_with(&["one"]);
    for screen in SCREENS {
        app.go(screen);
        assert_eq!(app.has_title(), !SEARCHED.contains(&screen), "{screen:?}");
        app.press(Key::Escape);
        app.arrived(Screen::Clips);
        assert!(app.window().get_searching(), "{screen:?}");
        assert_eq!(app.lines(), ["one"], "{screen:?}");
    }
}

#[test]
fn the_first_enter_after_the_hotkey_pastes_also_after_a_screen() {
    for screen in SCREENS {
        let app = App::open_with(&["one"]);
        app.go(screen);
        app.view.on_event(HOTKEY);
        app.view.on_event(HOTKEY);
        app.until("the window", |app| app.view.is_open());
        app.press(Key::Return);
        app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
        assert_eq!(app.fake.written()[0], format("text/plain", "one"));
    }
}

// When the window gets the focus, winit makes up a press of every key that is down, and Slint takes those
// of the modifiers. After a hotkey they are nearly always down.
#[test]
fn a_hotkey_pastes_nothing_because_of_an_older_enter() {
    let settings_button = |app: &App| {
        app.go(Screen::Commands);
        pause();
        app.press(Key::Tab);
        app.strike("Enter", Key::Return);
        app.view.close();
    };
    let field_of_a_screen = |app: &App| {
        app.go(Screen::Settings);
        let written = with_a_name(app);
        settle();
        // A new page takes no Enter for a moment.
        pause();
        app.press(Key::Tab);
        app.type_text("ok");
        app.strike("Enter", Key::Return);
        assert_eq!(*written.borrow(), "ok");
        app.go(Screen::Clips);
        app.activate(false);
        app.until("the window is closed", |app| !app.view.is_open());
    };
    let nothing = |app: &App| app.view.close();
    let ways: [fn(&App); 3] = [settings_button, field_of_a_screen, nothing];
    for (at, before) in ways.into_iter().enumerate() {
        let app = App::open_with(&["one"]);
        before(&app);
        app.wait();
        app.view.on_event(HOTKEY);
        app.hold(Key::Control);
        app.wait();
        assert_eq!((app.view.is_open(), app.pastes()), (true, 0), "{at}");
        assert_eq!(app.lines(), ["one"]);
        app.release(Key::Control);
    }
}

#[test]
fn letters_go_to_the_search_field_on_every_screen_that_has_one() {
    let app = App::open_with(&["one"]);
    for screen in SCREENS {
        app.go(screen);
        app.type_text("qx");
        let typed = match screen {
            Screen::Commands => ">qx",
            screen if SEARCHED.contains(&screen) => "qx",
            _ => "",
        };
        assert_eq!(app.window().get_query(), typed, "{screen:?}");
        app.press(Key::Escape);
        app.arrived(Screen::Clips);
        assert_eq!(app.window().get_query(), "", "{screen:?}");
    }
}

// On macOS Slint says Control for Cmd, and Meta for Control.
#[test]
fn keys_that_write_a_sign_search_and_a_shortcut_does_not() {
    let mac = cfg!(target_os = "macos");
    for (held, types) in [
        (&[Key::Alt][..], mac),
        (&[Key::Control, Key::Alt], !mac),
        (&[Key::Meta, Key::Alt], false),
        (&[Key::Control], false),
        (&[Key::Meta], false),
        (&[], true),
    ] {
        let app = App::open_with(&["one"]);
        app.go(Screen::Settings);
        assert!(!app.window().get_searching());
        for key in held {
            app.hold(*key);
        }
        app.press('@');
        let typed = if types { "@" } else { "" };
        assert_eq!(app.window().get_query(), typed, "{held:?}");
        for key in held {
            app.release(*key);
        }
    }
}

#[test]
fn nothing_on_the_way_to_a_screen_or_back_reaches_the_clips() {
    let everything = |app: &App| {
        app.hold(Key::Return);
        app.hold(Key::Delete);
        for y in [70.0, 100.0] {
            app.click_now(120.0, y);
            app.click_now(120.0, y);
        }
        app.window().global::<Clips>().invoke_chosen(0, false);
        app.window().global::<Clips>().invoke_removed(0);
        app.view.run("paste-row:1", false);
        app.hold('q');
    };
    let app = App::open_with(&["one", "two"]);
    app.type_text("o");
    app.until("the matches", |app| app.lines().len() == 2);
    app.view.go(Screen::Settings, "");
    everything(&app);
    app.arrived(Screen::Settings);
    app.wait();
    pause();
    app.view.go(Screen::Clips, "");
    everything(&app);
    app.arrived(Screen::Clips);
    app.wait();
    assert_eq!(app.pastes(), 0);
    assert_eq!(app.window().get_query(), "o");
    assert_eq!(app.lines(), ["two", "one"]);
}

#[test]
fn a_change_of_mind_on_the_way_keeps_the_search() {
    let app = App::open_with(&["one", "two"]);
    app.type_text("on");
    app.until("the match", |app| app.lines() == ["one"]);
    app.view.go(Screen::Settings, "");
    app.hold('x');
    app.view.go(Screen::Rules, "");
    app.arrived(Screen::Rules);
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    assert_eq!(app.window().get_query(), "on");
    app.wait();
    assert_eq!(app.lines(), ["one"]);
}

#[test]
fn the_clips_get_their_search_back() {
    let app = App::open_with(&["apple", "pear", "apple pie"]);
    app.type_text("apple");
    app.until("the matches", |app| app.lines().len() == 2);
    app.go(Screen::Settings);
    app.type_text("q");
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    assert_eq!(app.window().get_query(), "apple");
    app.wait();
    assert_eq!(app.lines(), ["apple pie", "apple"]);
    // Typing goes on behind it.
    app.press(' ');
    app.press('p');
    app.until("one match", |app| app.lines() == ["apple pie"]);
}

#[test]
fn a_greater_sign_opens_the_command_list_and_without_it_the_clips_come_back() {
    let app = App::open_with(&["one", "two"]);
    app.press('>');
    app.arrived(Screen::Commands);
    let all = app.offered();
    app.type_text("pause");
    assert!(app.offered().len() < all.len() && app.offered().contains(&"pause".to_string()));
    for _ in 0..5 {
        app.press(Key::Backspace);
    }
    assert_eq!(app.offered(), all);
    app.press(Key::Backspace);
    app.arrived(Screen::Clips);
    assert_eq!(app.window().get_query(), "");
    app.type_text("tw");
    app.until("the match", |app| app.lines() == ["two"]);
}

#[test]
fn a_command_from_a_key_the_list_a_click_and_a_hotkey_does_the_same() {
    type Way = (&'static str, fn(&App));
    let ways: [Way; 4] = [
        ("key", |app| app.press(Key::Delete)),
        ("list", |app| {
            app.type_text(">delete");
            app.arrived(Screen::Commands);
            pause();
            app.press(Key::Return);
            app.arrived(Screen::Clips);
        }),
        ("click", |app| {
            app.window().global::<Clips>().invoke_removed(1)
        }),
        ("hotkey", |app| {
            let here = app.view.marked();
            assert!(app.view.run_on("delete", &here));
        }),
    ];
    for (way, delete) in ways {
        let app = App::open_with(&["one", "two", "three"]);
        app.select(1);
        delete(&app);
        app.until(way, |app| app.lines() == ["three", "one"]);
        assert_eq!(app.selected_line(), "one", "{way}");
        assert_eq!(app.pastes(), 0);
    }
}

#[test]
fn the_command_list_works_with_the_clip_that_was_marked_when_it_opened() {
    let app = App::open_with(&["one", "two"]);
    app.select(1);
    app.type_text(">paste");
    app.arrived(Screen::Commands);
    app.copy("three");
    app.wait();
    pause();
    app.press(Key::Return);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    assert_eq!(app.fake.written()[0], format("text/plain", "one"));
}

#[test]
fn the_command_list_keeps_its_clip_when_its_key_is_pressed_again() {
    let mut settings = Settings::default();
    settings.keys.bind("commands", Some("F2")).unwrap();
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.open();
    app.copy("one");
    app.until("the copy", |app| app.lines() == ["one"]);
    app.select(0);
    for _ in 0..2 {
        pause();
        app.press(Key::F2);
        app.arrived(Screen::Commands);
        assert!(app.offered().contains(&"paste".to_string()));
    }
}

#[test]
fn a_command_from_the_list_is_for_the_search_that_was_typed() {
    let mut settings = Settings::default();
    settings.keys.bind("commands", Some("F2")).unwrap();
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.open();
    for (n, text) in ["pear", "apple"].into_iter().enumerate() {
        app.copy(text);
        app.until("the copy", |app| app.lines().len() == n + 1);
    }
    app.select(0);
    assert_eq!(app.selected_line(), "apple");
    // Faster than the search.
    for letter in ["p", "e", "a", "r"] {
        app.hold(letter);
    }
    app.hold(Key::F2);
    app.arrived(Screen::Commands);
    let marked = app.window().global::<Commands>().get_marked_id();
    assert_eq!(marked, "paste", "{:?}", app.offered());
    pause();
    app.press(Key::Return);
    app.until("the paste", |app| app.pastes() == 1);
    assert_eq!(app.written_text(), "pear");
}

#[test]
fn the_command_list_has_a_clip_also_right_after_the_window_opened() {
    let app = App::open_with(&["one"]);
    app.view.close();
    app.view.open();
    app.activate(true);
    for letter in ">paste".chars() {
        app.hold(letter);
    }
    app.arrived(Screen::Commands);
    assert_eq!(app.window().get_query(), ">paste");
    pause();
    app.press(Key::Return);
    app.until("the paste", |app| app.pastes() == 1);
    assert_eq!(app.written_text(), "one");
}

#[test]
fn the_mark_in_the_command_list_stays_when_something_changes() {
    let app = App::open_with(&["one"]);
    app.type_text(">");
    app.arrived(Screen::Commands);
    app.press(Key::DownArrow);
    app.press(Key::DownArrow);
    let marked = |app: &App| app.window().global::<Commands>().get_marked_id();
    let before = marked(&app);
    assert_ne!(before, app.offered()[0]);
    app.copy("two");
    app.wait();
    assert_eq!(marked(&app), before);
}

#[test]
fn a_clip_command_does_nothing_on_a_screen() {
    let app = App::open_with(&["one", "two"]);
    for screen in SCREENS {
        app.go(screen);
        pause();
        for id in ["delete", "paste-row:1", "paste", "paste-plain"] {
            // In the command list Enter runs what is marked there, and in the list of the keys it opens
            // the recorder.
            let has_enter = matches!(screen, Screen::Commands | Screen::Keys);
            if !has_enter || !id.starts_with("paste") {
                app.view.run(id, false);
            }
        }
        app.press(Key::Delete);
        assert_eq!(app.view.shown(), screen);
        app.press(Key::Escape);
        app.arrived(Screen::Clips);
        app.wait();
        assert_eq!(app.lines(), ["two", "one"], "{screen:?}");
        assert_eq!(app.pastes(), 0, "{screen:?}");
    }
}

#[test]
fn no_clip_is_marked_while_a_screen_is_shown() {
    let app = App::open_with(&["one"]);
    assert_eq!(app.view.marked().clips.len(), 1);
    app.go(Screen::Rules);
    assert!(app.view.marked().clips.is_empty());
}

#[test]
fn a_command_that_is_not_built_is_not_offered() {
    let app = App::open_with(&["one"]);
    app.press('>');
    app.arrived(Screen::Commands);
    let built: Vec<_> = LISTS.iter().copied().flatten().map(|c| c.id).collect();
    let offered = app.offered();
    assert!(offered.contains(&"paste".to_string()));
    for id in &offered {
        let is_setting = help::entry(id).unwrap().control != Control::None;
        assert!(is_setting || built.contains(&id.as_str()), "{id}");
    }
}

#[test]
fn every_command_in_the_lists_is_in_help() {
    for command in LISTS.iter().copied().flatten() {
        assert!(help::entry(command.id).is_some(), "{}", command.id);
    }
}

#[test]
fn a_second_enter_or_click_confirms_nothing() {
    let app = App::open_with(&["one", "two"]);
    let twice = |app: &App, at: Screen| {
        for _ in 0..2 {
            app.press(Key::Return);
            for y in [80.0, 200.0, 400.0] {
                app.click(120.0, y);
                app.click(120.0, y);
            }
        }
        assert_eq!(app.view.shown(), at);
        assert_eq!(app.pastes(), 0, "{at:?}");
        assert_eq!(app.lines(), ["two", "one"], "{at:?}");
    };
    for screen in SCREENS {
        app.go(screen);
        twice(&app, screen);
        pause();
        app.press(Key::Escape);
        app.arrived(Screen::Clips);
        twice(&app, Screen::Clips);
        pause();
    }
    app.select(1);
    app.press(Key::Return);
    app.until("the paste", |app| app.pastes() == 1);
}

#[test]
fn a_second_enter_in_the_command_list_pastes_nothing() {
    let app = App::open_with(&["one", "two"]);
    app.type_text(">delete");
    app.arrived(Screen::Commands);
    pause();
    app.press(Key::Return);
    app.press(Key::Return);
    app.arrived(Screen::Clips);
    app.wait();
    assert_eq!(app.lines(), ["one"]);
    assert_eq!(app.pastes(), 0);
}

#[test]
fn a_copy_during_every_screen_is_saved() {
    let app = App::open_with(&["one"]);
    for (n, screen) in SCREENS.into_iter().enumerate() {
        app.go(screen);
        let searching = app.window().get_searching();
        app.copy(&format!("copy {n}"));
        app.wait();
        assert_eq!(app.view.shown(), screen);
        assert_eq!(app.window().get_searching(), searching, "{screen:?}");
        app.press(Key::Escape);
        app.arrived(Screen::Clips);
        app.until("the copy", |app| app.lines()[0] == format!("copy {n}"));
    }
}

#[test]
fn hiding_leaves_nothing_behind() {
    let ways: [fn(&App); 3] = [
        |app| app.view.on_event(HOTKEY),
        |app| app.view.close(),
        |app| {
            app.window()
                .window()
                .dispatch_event(WindowEvent::CloseRequested);
        },
    ];
    let app = App::open_with(&["one"]);
    for (n, screen) in SCREENS.into_iter().enumerate() {
        app.go(screen);
        app.type_text("q");
        let window = app.window();
        ways[n % 3](&app);
        assert!(!app.view.is_open());
        app.until("the page is left", |app| app.view.shown() == Screen::Clips);
        assert_eq!(window.global::<Frame>().get_shown(), Screen::Clips);
        assert_eq!(window.global::<Commands>().get_rows().row_count(), 0);
        assert_eq!(window.get_rows().row_count(), 0);
        assert_eq!(window.get_query(), "");
        assert_eq!(window.global::<Frame>().get_title(), "");

        app.view.on_event(HOTKEY);
        app.until("the clips", |app| app.lines() == ["one"]);
        assert_eq!(app.window().get_query(), "", "{screen:?}");
    }
}

#[test]
fn a_question_leaves_no_word_behind() {
    let app = App::open_with(&["one"]);
    let rows = |_: &str| vec![answer("yes", "Yes", "")];
    app.view
        .choose("Delete \u{201c}secret\u{201d}?", rows, |_, _, _| Ok(()));
    app.arrived(Screen::Commands);
    let window = app.window();
    app.view.on_event(HOTKEY);
    app.until("the page is left", |app| app.view.shown() == Screen::Clips);
    assert_eq!(window.global::<Commands>().get_name(), "");
}

#[test]
fn after_a_search_without_a_match_the_next_opening_names_the_marked_clip() {
    let app = App::open_with(&["apple", "pear"]);
    app.activate(true);
    app.type_text("qqq");
    app.until("no match", |app| app.lines().is_empty());
    app.view.on_event(HOTKEY);
    app.wait();
    app.copy("plum");
    app.wait();
    app.view.on_event(HOTKEY);
    app.until("the clips", |app| app.lines().len() == 3);
    app.activate(true);
    app.wait();
    let window = app.window();
    let mut found = ElementHandle::find_by_element_id(&window, "MainWindow::spoken");
    let spoken = found.next().unwrap().accessible_label().unwrap();
    assert!(spoken.starts_with("plum, "), "{spoken}");
}

#[test]
fn a_page_is_left_once_and_gone_when_the_window_hides() {
    let app = App::open_with(&["one"]);
    let page = probe(&app);
    app.view.on_event(HOTKEY);
    app.until("the page is left", |_| page.left.get() == 1);
    app.wait();
    assert_eq!((page.hidden.get(), page.left.get()), (1, 1));
    assert_eq!(Rc::strong_count(&page), 1);
}

#[test]
fn hiding_during_work_keeps_the_page() {
    let app = App::open_with(&["one"]);
    let page = probe(&app);
    page.works.set(true);
    app.view.on_event(HOTKEY);
    app.until("the page is left", |_| page.left.get() == 1);
    app.view.on_event(HOTKEY);
    app.until("the clips", |app| app.lines() == ["one"]);

    app.go(Screen::Status);
    assert_eq!(page.shown.get(), 2);
    app.go(Screen::Clips);
    page.works.set(false);
    app.view.let_go();
    assert_eq!(Rc::strong_count(&page), 1);
    app.go(Screen::Status);
    assert_eq!(page.shown.get(), 2);
}

/// A settings screen with one name in it. The text arrives in `written`.
fn with_a_name(app: &App) -> Rc<RefCell<String>> {
    let window = app.window();
    let settings = window.global::<hoardling::Settings>();
    let section = |id: &str, up: &str, down: &str| SettingsSection {
        id: id.into(),
        label: id.into(),
        up: up.into(),
        down: down.into(),
        ..SettingsSection::default()
    };
    let sections = vec![section("a", "", "b"), section("b", "a", "")];
    settings.set_sections(ModelRc::new(VecModel::from(sections)));
    let name = SettingRow {
        line: SettingLine {
            kind: SettingKind::Text,
            id: "name".into(),
            ..SettingLine::default()
        },
        ..SettingRow::default()
    };
    settings.set_rows(ModelRc::new(VecModel::from(vec![name])));
    let written = Rc::new(RefCell::default());
    let text = written.clone();
    settings.on_written(move |_, _, typed| {
        text.replace(typed.into());
        true
    });
    written
}

#[test]
fn a_text_typed_in_a_field_is_saved_when_the_window_hides_or_the_screen_is_left() {
    let ways: [fn(&App); 3] = [
        |app| app.view.on_event(HOTKEY),
        |app| app.view.go(Screen::Clips, ""),
        |app| app.view.quit(),
    ];
    for leave in ways {
        let app = App::open_with(&["one"]);
        app.go(Screen::Settings);
        let written = with_a_name(&app);
        settle();
        app.press(Key::Tab);
        app.type_text("ok");
        assert_eq!(app.window().get_query(), "");
        assert_eq!(*written.borrow(), "");
        leave(&app);
        app.until("the page is left", |app| app.view.shown() == Screen::Clips);
        assert_eq!(*written.borrow(), "ok");
    }
}

// As from two quick hotkeys, or from a script.
#[test]
fn a_window_that_opens_again_at_once_loses_no_text() {
    type Way = (fn(&App), Screen);
    let ways: [Way; 2] = [
        (|app| app.view.open(), Screen::Clips),
        (|app| app.view.go(Screen::Rules, ""), Screen::Rules),
    ];
    for (open, shown) in ways {
        let app = App::open_with(&["one"]);
        app.go(Screen::Settings);
        with_a_name(&app);
        let saved = Rc::new(RefCell::new(None));
        let (told, view) = (saved.clone(), Rc::downgrade(&app.view));
        let settings = app.window();
        let settings = settings.global::<hoardling::Settings>();
        settings.on_written(move |_, _, text| {
            let page = view.upgrade().map(|view| view.shown());
            told.replace(Some((text.to_string(), page)));
            true
        });
        settle();
        app.press(Key::Tab);
        app.type_text("ok");
        app.view.close();
        open(&app);
        app.until("the window", |app| app.view.is_open());
        app.arrived(shown);
        let page_was_there = Some(("ok".to_string(), Some(Screen::Settings)));
        assert_eq!(*saved.borrow(), page_was_there);
    }
}

// The hotkey twice is not among them: the second press finds no window to close.
#[test]
fn the_last_of_several_wishes_wins_while_a_page_is_left() {
    type Way = (fn(&App), Option<Screen>);
    let ways: [Way; 4] = [
        (
            |app| {
                app.view.go(Screen::Rules, "");
                app.view.go(Screen::Keys, "");
            },
            Some(Screen::Keys),
        ),
        (
            |app| {
                app.view.open();
                app.view.close();
            },
            None,
        ),
        (
            |app| {
                app.view.go(Screen::Rules, "");
                app.view.close();
                app.view.open();
            },
            Some(Screen::Clips),
        ),
        (
            |app| {
                app.view.open();
                app.view.quit();
            },
            None,
        ),
    ];
    for (at, (wish, shown)) in ways.into_iter().enumerate() {
        let app = App::open_with(&["one"]);
        app.go(Screen::Settings);
        app.view.close();
        wish(&app);
        app.wait();
        let now = app.view.is_open().then(|| app.view.shown());
        assert_eq!(now, shown, "{at}");
    }
}

#[test]
fn an_answer_for_a_screen_that_was_left_is_dropped() {
    let app = App::open_with(&["one"]);
    let ask = |page: &Probe, what: &'static str| {
        app.view.ask(
            page,
            |store| store.recent(9, None).unwrap().len(),
            move |_, page, found| {
                assert_eq!(found, Some(1));
                page.answers.borrow_mut().push(what);
            },
        );
    };
    let first = probe(&app);
    ask(&first, "first");
    app.until("the answer", |_| *first.answers.borrow() == ["first"]);

    // The answer is on its way while the screen is left and opened again.
    let gate = Arc::new(std::sync::Barrier::new(2));
    let held = gate.clone();
    app.view.send(Job::With(Box::new(move |_| {
        held.wait();
        Box::new(|_| {})
    })));
    ask(&first, "too late");
    app.go(Screen::Clips);
    let second = probe(&app);
    ask(&second, "second");
    gate.wait();
    app.until("the answer", |_| !second.answers.borrow().is_empty());
    app.wait();
    assert_eq!(*first.answers.borrow(), ["first"]);
    assert_eq!(*second.answers.borrow(), ["second"]);
}

// Such as a clip in an outside editor while another one is opened here.
#[test]
fn a_page_with_work_keeps_its_answers_when_its_screen_opens_with_another_page() {
    let app = App::open_with(&["one"]);
    let ask = |page: &Probe, what: &'static str| {
        let then = move |_: &Rc<View>, page: &Probe, _| page.answers.borrow_mut().push(what);
        app.view.ask(page, |_| (), then);
    };
    let first = probe(&app);
    first.works.set(true);
    ask(&first, "before");
    app.go(Screen::Clips);
    let second = probe(&app);
    ask(&first, "after");
    ask(&second, "its own");
    app.wait();
    assert_eq!(*first.answers.borrow(), ["before", "after"]);
    assert_eq!(*second.answers.borrow(), ["its own"]);

    // The last one comes back by itself, and any other one if it is looked for.
    second.works.set(true);
    app.go(Screen::Clips);
    app.go(Screen::Status);
    assert_eq!((first.shown.get(), second.shown.get()), (1, 2));
    let found = app
        .view
        .find_page(|page: &Probe| page.answers.borrow().len() == 2);
    ask(&first, "on the way");
    app.view.go_with(Screen::Status, found.unwrap());
    app.wait();
    assert_eq!((first.shown.get(), second.shown.get()), (2, 2));
    assert_eq!(first.answers.borrow().last(), Some(&"on the way"));
}

#[test]
fn a_page_hears_that_its_work_was_refused() {
    let app = App::open_with(&["one"]);
    let page = probe(&app);
    app.view
        .send(Job::Reopen(Box::new(|| (None, Box::new(|_| {})))));
    app.wait();
    app.view.ask(
        &*page,
        |_| (),
        |view, page, found| {
            let told = !view.window().unwrap().get_notice().is_empty();
            assert_eq!((found, told), (None, true));
            page.answers.borrow_mut().push("the question");
        },
    );
    let serial = app.view.serial(&*page).unwrap();
    app.view.send(Job::OrElse(
        Box::new(Job::With(Box::new(|_| panic!("there is no history")))),
        Box::new(move |view| {
            let page = view.still_open::<Probe>(serial).unwrap();
            page.answers.borrow_mut().push("the change");
        }),
    ));
    app.wait();
    assert_eq!(*page.answers.borrow(), ["the question", "the change"]);
}

// Such as after a backup was restored: the first clip of both has the same number.
#[test]
fn nothing_meant_for_a_clip_of_the_old_history_reaches_the_new_one() {
    let in_the_list = |_: &App| {};
    let in_the_command_list = |app: &App| {
        app.type_text(">delete");
        app.arrived(Screen::Commands);
    };
    let in_a_question = |app: &App| {
        app.go(Screen::Rules);
        let rows = |_: &str| vec![answer("yes", "Yes", "")];
        app.view.choose("Really?", rows, |view, _, _| {
            view.send(Job::Delete(vec![ClipId(1)]));
            Ok(())
        });
        app.arrived(Screen::Commands);
    };
    type Way = (fn(&App), Screen);
    let ways: [Way; 3] = [
        (in_the_list, Screen::Clips),
        (in_the_command_list, Screen::Clips),
        (in_a_question, Screen::Rules),
    ];
    for (at, (before, back_at)) in ways.into_iter().enumerate() {
        let app = App::open_with(&["of the old one"]);
        app.until("the preview", |app| app.previewed() == "of the old one");
        before(&app);
        pause();
        let new = history_with("of the new one");
        let reopen = Job::Reopen(Box::new(move || (Some(new), nothing())));
        app.view.send(Job::OrElse(Box::new(reopen), nothing()));
        assert_eq!((app.lines(), app.previewed()), (vec![], "".into()));
        app.hold(Key::Return);
        app.hold(Key::Delete);
        app.wait();
        assert_eq!((app.view.shown(), app.pastes()), (back_at, 0), "{at}");
        app.go(Screen::Clips);
        app.until("the new history", |app| app.lines() == ["of the new one"]);
        app.until("its preview", |app| app.previewed() == "of the new one");
    }
}

#[test]
fn rows_and_previews_of_the_old_history_come_too_late() {
    let app = App::open_with(&["old one", "old two"]);
    app.until("the preview", |app| app.previewed() == "old two");
    let held = hold_up(&app);
    // A list, an Enter that waits for it, and a preview.
    app.hold('o');
    app.hold(Key::Return);
    app.window()
        .global::<Clips>()
        .invoke_moved(1, Default::default());
    app.view.follow(News::Clips);
    let opening = reopen(&app, history_with("new"));
    assert_eq!((app.lines().len(), app.previewed()), (0, String::new()));
    drop(held);
    app.wait();
    assert_eq!((app.lines().len(), app.previewed()), (0, String::new()));
    assert_eq!(app.pastes(), 0);
    // What the person does meanwhile.
    for key in [Key::Return, Key::Delete, Key::DownArrow] {
        app.press(key);
    }
    app.view.run("paste-row:1", false);
    app.window().set_query("".into());
    app.window().global::<Clips>().invoke_search("".into());
    app.hold(Key::Return);
    drop(opening);
    app.until("the new clips", |app| app.lines() == ["new"]);
    app.wait();
    assert_eq!((app.previewed().as_str(), app.pastes()), ("new", 0));
    assert_eq!(app.lines(), ["new"]);
}

#[test]
fn an_enter_for_the_old_clips_does_not_paste_a_new_one() {
    let app = App::open_with(&["old one", "old two"]);
    let held = hold_up(&app);
    app.hold('o');
    app.hold(Key::DownArrow);
    app.hold(Key::Return);
    let opening = reopen(&app, history_with("new o"));
    drop(held);
    app.wait();
    drop(opening);
    app.until("the new clips", |app| app.lines() == ["new o"]);
    app.wait();
    assert_eq!(app.pastes(), 0);
}

#[test]
fn a_history_that_is_opened_again_shows_its_preview_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    let mut store = Store::open(&path).unwrap().store;
    store.add(&capture("the clip")).unwrap();
    let app = App::with(store, sheet());
    app.view.open();
    app.until("the preview", |app| app.previewed() == "the clip");
    drop(reopen(&app, Store::open(&path).unwrap().store));
    app.until("the clip", |app| app.lines() == ["the clip"]);
    app.wait();
    assert_eq!(app.previewed(), "the clip");
}

#[test]
fn a_question_that_is_on_its_way_does_not_come_after_a_reopening() {
    let app = App::open_with(&["old"]);
    app.go(Screen::Rules);
    let given = Rc::new(Cell::new(false));
    let gives = given.clone();
    app.view.choose("Really?", yes, move |_, _, _| {
        gives.set(true);
        Ok(())
    });
    let opening = reopen(&app, history_with("new"));
    app.wait();
    drop(opening);
    app.wait();
    pause();
    app.press(Key::Return);
    app.wait();
    assert_eq!((app.view.shown(), given.get()), (Screen::Rules, false));
}

#[test]
fn an_open_screen_hears_of_new_clips_and_settings() {
    let app = App::open_with(&["one"]);
    let page = probe(&app);
    app.copy("two");
    app.until("the news", |_| *page.news.borrow() == [News::Clips]);
    assert!(app.view.change_settings(Settings::default()));
    assert_eq!(*page.news.borrow(), [News::Clips, News::Settings]);
}

#[test]
fn losing_the_focus_closes_the_list_and_not_a_screen() {
    for screen in SCREENS {
        let app = App::open_with(&["one"]);
        app.go(screen);
        app.activate(false);
        app.wait();
        assert_eq!(app.view.is_open(), screen != Screen::Commands, "{screen:?}");
    }
}

#[test]
fn losing_the_focus_closes_a_question_only_over_the_clips() {
    for (asked_from, stays) in [(Screen::Clips, false), (Screen::Rules, true)] {
        let app = App::open_with(&["one"]);
        if asked_from != Screen::Clips {
            app.go(asked_from);
        }
        let rows = |_: &str| vec![answer("yes", "Yes", "")];
        app.view.choose("Really?", rows, |_, _, _| Ok(()));
        app.arrived(Screen::Commands);
        app.activate(false);
        app.wait();
        assert_eq!(app.view.is_open(), stays);
    }
}

#[test]
fn the_hotkey_brings_a_screen_to_the_front_that_is_behind() {
    let app = App::open_with(&["one"]);
    app.go(Screen::Settings);
    app.activate(false);
    app.view.on_focus(false);
    app.fake.put_in_front(Some(2));
    app.view.on_event(HOTKEY);
    assert!(app.view.is_open());
    assert_eq!(app.calls("remember_target"), ["come_forward"]);
    app.view.on_event(HOTKEY);
    assert!(!app.view.is_open());
}

#[test]
fn a_clip_goes_into_the_app_that_was_used_last() {
    let app = App::open_with(&["one"]);
    let page = probe(&app);
    // The person works in another app while the screen stays open behind it, and comes back.
    app.activate(false);
    app.fake.put_in_front(Some(2));
    app.view.on_front();
    assert_eq!(*page.news.borrow(), [News::Front]);
    app.activate(true);
    app.go(Screen::Clips);
    pause();
    app.press(Key::Return);
    app.until("the paste", |app| app.pastes() == 1);
    let used_last = app.fake.target();
    app.fake.remember_target();
    assert_eq!(used_last, app.fake.target());

    // Nobody can come back to a window that is closed.
    app.fake.put_in_front(Some(3));
    app.view.on_front();
    assert_eq!(app.fake.target(), used_last);
}

#[test]
fn quitting_saves_what_a_screen_still_has() {
    let app = App::open_with(&["one"]);
    let page = probe(&app);
    app.view.on_event(Event::TrayQuit);
    // Both threads have ended when nobody can send any more.
    let end = std::time::Instant::now() + PATIENCE;
    while page.saved.load(Ordering::SeqCst) == 0 {
        assert!(std::time::Instant::now() < end);
        if let Ok(call) = app.calls.recv_timeout(Duration::from_millis(10)) {
            call(&app.view);
        }
        settle();
    }
    assert_eq!(page.left.get(), 1);
}

#[test]
fn without_a_history_escape_closes_the_window() {
    let app = App::open_with(&["one"]);
    app.view.set_no_history(true);
    app.go(Screen::Status);
    app.press(Key::Escape);
    assert!(!app.view.is_open());
}

#[test]
fn a_page_of_a_later_version_does_not_open() {
    let app = App::open_with(&["one"]);
    app.go(Screen::Settings);
    for screen in [Screen::Scripts, Screen::Sync, Screen::Unlock] {
        app.view.go(screen, "");
        app.view.go_and_back(screen, "", "");
        settle();
        let frame = app.window().global::<Frame>().get_shown();
        assert_eq!(frame, Screen::Settings, "{screen:?}");
    }
}

#[test]
fn a_setting_opens_in_its_section() {
    let app = App::open_with(&["one"]);
    let place = || {
        let window = app.window();
        let frame = window.global::<Frame>();
        (frame.get_section().to_string(), frame.get_at().to_string())
    };
    app.view.go(Screen::Settings, "theme");
    app.arrived(Screen::Settings);
    let theme = place();
    assert!(!theme.0.is_empty() && theme.1 == "theme");
    // The screen is open already.
    app.view.go(Screen::Settings, "tray-icon");
    let other = place();
    assert!(!other.0.is_empty() && other.0 != theme.0 && other.1 == "tray-icon");
    app.go(Screen::Rules);
    assert_eq!(place(), (String::new(), String::new()));
}

#[test]
fn a_screen_that_comes_in_its_own_place_has_the_focus() {
    let ways: [fn(&App); 3] = [
        // About something else.
        |app| {
            let page = Rc::new(Probe::default());
            app.view.go_with(Screen::Settings, page);
        },
        // Asked for again on the way out.
        |app| {
            app.view.go(Screen::Rules, "");
            app.view.go(Screen::Settings, "");
        },
        |app| app.view.go(Screen::Settings, "language"),
    ];
    for again in ways {
        let app = App::open_with(&["one"]);
        app.go(Screen::Settings);
        assert!(!app.window().get_searching());
        again(&app);
        app.wait();
        assert_eq!(app.view.shown(), Screen::Settings);
        assert!(!app.window().get_searching());
    }
}

#[test]
fn a_detour_goes_back_to_where_it_came_from() {
    let app = App::open_with(&["one"]);
    app.go(Screen::Settings);
    app.view.go_and_back(Screen::Rules, "", "skip-apps");
    app.arrived(Screen::Rules);
    app.press(Key::Escape);
    app.arrived(Screen::Settings);
    let window = app.window();
    assert_eq!(window.global::<Frame>().get_at(), "skip-apps");
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
}

#[test]
fn a_question_on_a_detour_keeps_the_way_back() {
    let app = App::open_with(&["one"]);
    app.go(Screen::Settings);
    app.view.go_and_back(Screen::Rules, "", "skip-apps");
    app.arrived(Screen::Rules);
    let rows = |_: &str| vec![answer("yes", "Yes", "")];
    app.view.choose("Which one?", rows, move |view, _, _| {
        view.choose("Really?", rows, |_, _, _| Ok(()));
        Ok(())
    });
    for asked in ["Which one?", "Really?"] {
        app.arrived(Screen::Commands);
        let hint = |app: &App| app.window().global::<Frame>().get_hint();
        app.until("the question", |app| hint(app) == asked);
        pause();
        app.press(Key::Return);
    }
    app.arrived(Screen::Rules);
    for back in [Screen::Settings, Screen::Clips] {
        pause();
        app.press(Key::Escape);
        app.arrived(back);
    }
}

// Two clicks that were in the queue already.
#[test]
fn a_detour_that_was_asked_for_twice_goes_back_once() {
    type Way = (fn(&App), Screen);
    let ways: [Way; 2] = [
        (
            |app| app.view.choose("Really?", yes, |_, _, _| Ok(())),
            Screen::Commands,
        ),
        (
            |app| app.view.go_and_back(Screen::Settings, "", ""),
            Screen::Settings,
        ),
    ];
    for (leave, to) in ways {
        let app = App::open_with(&["one"]);
        app.go(Screen::Rules);
        leave(&app);
        leave(&app);
        app.arrived(to);
        for back in [Screen::Rules, Screen::Clips] {
            pause();
            app.press(Key::Escape);
            app.wait();
            assert_eq!(app.view.shown(), back, "from {to:?}");
        }
    }
}

#[test]
fn a_question_right_after_the_window_closed_goes_back_to_the_clips() {
    let app = App::open_with(&["one"]);
    app.go(Screen::Settings);
    app.view.close();
    app.view.choose("Really?", yes, |_, _, _| Ok(()));
    app.until("the window", |app| app.view.is_open());
    app.arrived(Screen::Commands);
    pause();
    app.press(Key::Escape);
    app.wait();
    assert_eq!(app.view.shown(), Screen::Clips);
}

#[test]
fn a_question_takes_one_answer_and_stays_after_a_refusal() {
    let app = App::open_with(&["one"]);
    let answers = Rc::new(RefCell::new(Vec::new()));
    let given = answers.clone();
    let rows = |_: &str| vec![answer("no", "No", ""), answer("yes", "Yes", "Deletes it.")];
    app.view.choose("Delete it?", rows, move |_, id, _| {
        given.borrow_mut().push(id.to_string());
        if given.borrow().len() == 1 {
            return Err("Not now.".into());
        }
        Ok(())
    });
    app.arrived(Screen::Commands);
    assert_eq!(app.window().global::<Frame>().get_hint(), "Delete it?");
    app.press(Key::Return);
    assert!(answers.borrow().is_empty());
    pause();
    app.press(Key::DownArrow);
    app.press(Key::Return);
    app.until("the reason", |app| app.window().get_notice() == "Not now.");
    assert_eq!(app.view.shown(), Screen::Commands);
    app.press(Key::Return);
    app.press(Key::Return);
    app.arrived(Screen::Clips);
    assert_eq!(*answers.borrow(), ["yes", "yes"]);
    assert_eq!(app.window().get_notice(), "");
    assert_eq!(app.pastes(), 0);
}

#[test]
fn what_an_answer_tells_is_still_there_once_the_question_is_gone() {
    for from in [Screen::Clips, Screen::Rules] {
        let app = App::open_with(&["one"]);
        if from != Screen::Clips {
            app.go(from);
        }
        app.view.choose("Skip this app?", yes, |view, _, _| {
            let settings = Settings {
                skip_apps: vec!["Vault".into()],
                ..view.settings()
            };
            view.change_settings(settings);
            Ok(())
        });
        app.arrived(Screen::Commands);
        // A file is in the place of the folder, so nothing can be saved.
        fs::remove_dir_all(app.dir.path()).unwrap();
        fs::write(app.dir.path(), "").unwrap();
        pause();
        app.press(Key::Return);
        app.arrived(from);
        app.wait();
        let notice = app.window().get_notice();
        fs::remove_file(app.dir.path()).unwrap();
        assert!(notice.contains("could not be saved"), "{from:?}: {notice}");
    }
}

// Both are in the place of the command list, with the same callback.
#[test]
fn an_answer_can_ask_the_next_question() {
    let app = App::open_with(&["one"]);
    let answers = Rc::new(RefCell::new(Vec::new()));
    let given = answers.clone();
    let rows = |_: &str| vec![answer("yes", "Yes", "")];
    app.view.choose("Which one?", rows, move |view, _, typed| {
        given.borrow_mut().push(typed.to_string());
        let given = given.clone();
        view.choose("Really?", rows, move |_, _, typed| {
            given.borrow_mut().push(typed.to_string());
            Ok(())
        });
        Ok(())
    });
    app.arrived(Screen::Commands);
    for typed in ["first", "second"] {
        app.type_text(typed);
        pause();
        app.press(Key::Return);
        // Too late for the answer.
        app.type_text("!");
        app.wait();
    }
    assert_eq!(*answers.borrow(), ["first", "second"]);
    assert_eq!(app.view.shown(), Screen::Clips);
}

#[test]
fn a_question_goes_back_to_the_screen_that_asked() {
    let app = App::open_with(&["one"]);
    app.go(Screen::Rules);
    let names = ["Red pen", "Blue pen", "Ruler"].map(|name| answer(name, name, ""));
    let rows = move |typed: &str| fitting(&names, typed);
    let told = Rc::new(RefCell::default());
    let given = told.clone();
    app.view.choose("Which one?", rows, move |_, id, typed| {
        given.replace(format!("{id} by {typed}"));
        Ok(())
    });
    app.arrived(Screen::Commands);
    app.type_text("pen bl");
    assert_eq!(app.offered(), ["Blue pen"]);
    pause();
    app.press(Key::Return);
    app.arrived(Screen::Rules);
    assert_eq!(*told.borrow(), "Blue pen by pen bl");
}

#[test]
fn a_question_of_a_screen_takes_one_answer() {
    let app = App::open_with(&["one"]);
    app.go(Screen::Rules);
    let given = Rc::new(Cell::new(0));
    let count = given.clone();
    let rows = |_: &str| vec![answer("yes", "Yes", "")];
    app.view.choose("Delete it?", rows, move |_, _, _| {
        count.set(count.get() + 1);
        Ok(())
    });
    app.arrived(Screen::Commands);
    pause();
    app.hold(Key::Return);
    app.hold(Key::Return);
    app.arrived(Screen::Rules);
    app.wait();
    assert_eq!(given.get(), 1);
}

fn plain(code: &str) -> Press<'_> {
    Press {
        code,
        ..Press::default()
    }
}

#[test]
fn no_key_of_the_window_runs_while_one_is_recorded() {
    let app = App::open_with(&["one"]);
    app.go(Screen::Keys);
    assert!(!app.view.on_press(plain("Escape"), false));

    let window = app.window();
    let list = window.global::<KeyList>();
    list.invoke_record("window/delete".into());
    for code in ["Tab", "Enter", "KeyA", "ControlLeft"] {
        assert!(app.view.on_press(plain(code), false), "{code}");
        assert!(app.view.on_release(code), "{code}");
    }
    app.view.on_event(HOTKEY);
    assert!(app.view.is_open());

    // Esc ends it, and does nothing else however long it is held.
    for repeat in [false, true, true] {
        assert!(app.view.on_press(plain("Escape"), repeat));
        assert_eq!(list.get_recording(), "");
    }
    assert!(app.view.on_release("Escape"));
    assert!(!app.view.on_press(plain("Escape"), false));
    assert!(!app.view.on_release("Escape"));
    app.view.on_event(HOTKEY);
    assert!(!app.view.is_open());
}

#[test]
fn a_hotkey_is_recorded_as_a_press_and_a_release() {
    let settings = Settings {
        hotkey: "Ctrl+Shift+Num5".into(),
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.open();
    let page = probe(&app);
    page.records.set(true);
    app.view.on_event(HOTKEY);
    assert_eq!(
        *page.strokes.borrow(),
        ["down Numpad5 true false", "up Numpad5"]
    );
}

#[test]
fn the_window_knows_every_key_that_the_recorder_takes() {
    // Slint tells neither the number pad from the digits, nor what a key with Shift is without it.
    let keys = [
        ("Numpad5", "5", false),
        ("Digit1", "!", true),
        ("Digit1", "1", true),
    ];
    for (code, text, shift) in keys {
        let press = Press {
            code,
            shift,
            ctrl: true,
            ..Press::default()
        };
        let chord = record_window("delete", press).unwrap().unwrap().chord;
        let mut settings = Settings::default();
        settings.keys.bind("delete", Some(&chord)).unwrap();
        let app = App::with(Store::in_memory().unwrap(), settings);
        app.copy("one");
        app.view.open();
        app.until("the rows", |app| app.lines() == ["one"]);

        assert!(!app.view.on_press(press, false));
        if shift {
            app.hold(Key::Shift);
        }
        // Slint says Control for Cmd on macOS.
        let ctrl = if cfg!(target_os = "macos") {
            Key::Meta
        } else {
            Key::Control
        };
        app.hold(ctrl);
        app.view.on_press(press, false);
        app.press(text);
        assert_eq!(app.lines(), [""; 0], "{chord}");
        app.wait();
        assert_eq!(app.pastes(), 0);
        app.release(ctrl);
        app.release(Key::Shift);
    }
}

// The key with a Y on it on a German keyboard, where a Mac has no other name for it than its place.
#[test]
fn a_key_does_what_is_printed_on_it() {
    let mut settings = Settings::default();
    settings.keys.bind("delete", Some("Ctrl+Z")).unwrap();
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.open();
    app.copy("one");
    app.until("the copy", |app| app.lines() == ["one"]);
    let press = Press {
        typed: "y",
        ctrl: true,
        ..plain("KeyZ")
    };
    app.hold(Key::Control);
    app.view.on_press(press, false);
    app.press("y");
    app.wait();
    assert_eq!(app.lines(), ["one"]);
}

#[test]
fn a_key_given_to_a_command_goes_before_the_field() {
    let mac = cfg!(target_os = "macos");
    let chord = if mac { "Cmd+Z" } else { "Ctrl+Z" };
    let mut settings = Settings::default();
    settings.keys.bind("delete", Some(chord)).unwrap();
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.open();
    for (n, text) in ["one", "only"].into_iter().enumerate() {
        app.copy(text);
        app.until("the copy", |app| app.lines().len() == n + 1);
    }
    app.type_text("on");
    app.until("the matches", |app| app.lines().len() == 2);
    let press = Press {
        typed: "z",
        ctrl: !mac,
        meta: mac,
        ..plain("KeyZ")
    };
    for repeat in [false, true, true] {
        assert!(app.view.on_press(press, repeat));
    }
    app.wait();
    assert_eq!(app.lines().len(), 1);
    assert_eq!(app.window().get_query(), "on");

    // Nothing can be deleted there, so its field gets the key.
    app.go(Screen::Keys);
    pause();
    assert!(!app.view.on_press(press, false));
}

#[test]
fn a_held_key_repeats_only_moves() {
    let app = App::open_with(&["one", "two", "three"]);
    let repeat = |key: Key| {
        let window = app.window();
        let text = key.into();
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressRepeated { text });
        settle();
    };
    app.press(Key::Delete);
    repeat(Key::Delete);
    assert_eq!(app.lines(), ["two", "one"]);
    app.hold(Key::DownArrow);
    repeat(Key::DownArrow);
    assert_eq!(app.selected_line(), "one");
    repeat(Key::Return);
    app.wait();
    assert!(app.view.is_open() && app.pastes() == 0);
}

#[test]
fn on_a_screen_escape_always_goes_back() {
    let mut settings = Settings::default();
    settings.keys.bind("clear", Some("F9")).unwrap();
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.open();
    app.go(Screen::Rules);
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
}

#[test]
fn a_click_on_the_way_back_does_what_escape_does() {
    let app = App::open_with(&["one"]);
    let way_back = || {
        let window = app.window();
        let mut found = ElementHandle::find_by_element_type_name(&window, "KeyButton");
        found.next().expect("the way back")
    };
    let click = |found: ElementHandle| {
        pause();
        let (at, size) = (found.absolute_position(), found.size());
        app.click(at.x + size.width / 2.0, at.y + size.height / 2.0);
    };
    for screen in SCREENS {
        app.go(screen);
        // There is room for it beside a sentence too, and in the smallest window.
        app.view.tell(Cause::SettingsProblem, "Something happened.");
        app.resize(480, 260);
        click(way_back());
        app.arrived(Screen::Clips);
        assert!(app.window().get_searching(), "{screen:?}");
    }

    // A search goes first, as it does for the key.
    app.go(Screen::Commands);
    app.type_text("x");
    app.wait();
    app.press(Key::Escape);
    let after_the_key = (app.view.shown(), app.window().get_query());
    app.go(Screen::Commands);
    app.type_text("x");
    app.wait();
    click(way_back());
    app.wait();
    assert_eq!((app.view.shown(), app.window().get_query()), after_the_key);
}
