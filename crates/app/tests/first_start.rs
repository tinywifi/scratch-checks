mod desk;
use desk::*;
use hoardling::{Screen, Start, hotkeys::Press, settings::Settings};
use slint::{ComponentHandle, platform::Key};

fn setup() -> App {
    let app = App::with(
        hoardling_core::Store::in_memory().unwrap(),
        Settings {
            hotkey: String::new(),
            ..Default::default()
        },
    );
    app.view.first_start();
    app.view.open();
    assert_eq!(app.view.shown(), Screen::Start);
    assert!(app.fake.hotkeys().is_empty());
    app
}

#[test]
fn two_enters_accept_the_suggestion() {
    let app = setup();
    app.press(Key::Return);
    assert!(app.window().global::<Start>().get_choosing());
    app.press(Key::Return);
    assert_eq!(
        Settings::load(app.dir.path()).settings.hotkey,
        "Alt+Shift+V"
    );
    assert_eq!(app.fake.hotkeys().len(), 1);
    let (loaded, first) = Settings::for_start(app.dir.path());
    assert!(!first);
    let reopened = App::loaded(
        Default::default(),
        hoardling_core::Store::in_memory().unwrap(),
        loaded,
    );
    reopened.view.open();
    assert_eq!(reopened.view.shown(), Screen::Clips);
    assert_eq!(reopened.fake.hotkeys().len(), 1);
}

#[test]
fn a_trial_is_released_and_nothing_is_saved_when_closed() {
    let app = setup();
    let w = app.window();
    let start = w.global::<Start>();
    start.invoke_use_shortcut(false);
    assert_eq!(app.fake.hotkeys().len(), 1);
    start.invoke_back();
    assert!(!start.get_choosing());
    assert!(app.fake.hotkeys().is_empty());
    start.invoke_use_shortcut(false);
    app.view.close();
    assert!(app.fake.hotkeys().is_empty());
    assert!(!app.dir.path().join("settings.toml").exists());
    assert_eq!(start.get_front().size().width, 0);
    app.view.open();
    app.until("setup again", |a| {
        a.view.is_open() && a.view.shown() == Screen::Start
    });
    app.window().global::<Start>().invoke_no_shortcut();
    app.window().global::<Start>().invoke_start();
    assert!(Settings::load(app.dir.path()).settings.hotkey.is_empty());
}

fn chord(app: &App, win: bool) {
    let press = Press {
        code: "KeyV",
        typed: "v",
        virtual_key: None,
        meta: win,
        alt: !win,
        ctrl: !win,
        shift: false,
    };
    assert!(app.view.on_press(press, false));
    app.view.on_release("KeyV");
}

#[test]
fn taken_keys_can_be_retried() {
    let app = setup();
    app.fake.refuse("set_hotkey");
    chord(&app, false);
    let w = app.window();
    let start = w.global::<Start>();
    assert!(!start.get_error().is_empty());
    assert!(!start.get_choosing());
    app.fake.refuse_nothing();
    chord(&app, false);
    assert!(start.get_choosing());
    start.invoke_start();
    assert_eq!(app.view.settings().hotkey, "Ctrl+Alt+V");
}

#[cfg(not(target_os = "macos"))]
#[test]
fn win_v_requires_confirmation_and_success() {
    let app = setup();
    let w = app.window();
    let start = w.global::<Start>();
    chord(&app, true);
    assert!(start.get_takeover());
    assert!(app.fake.hotkeys().is_empty());
    app.fake.refuse("set_hotkey");
    start.invoke_use_shortcut(false);
    assert!(!start.get_choosing());
    app.fake.refuse_nothing();
    chord(&app, true);
    start.invoke_use_shortcut(false);
    assert!(start.get_choosing());
    start.invoke_start();
    assert!(app.view.settings().win_v);
}

#[test]
fn a_mouse_can_finish_without_a_shortcut() {
    use slint::platform::{PointerEventButton, WindowEvent};
    let app = setup();
    let w = app.window();
    let click = |x, y| {
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        for e in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            w.window().dispatch_event(e);
        }
        settle();
    };
    app.resize(800, 550);
    click(400., 478.);
    assert!(w.global::<Start>().get_choosing());
    app.resize(1120, 686);
    click(1000., 620.);
    assert!(app.dir.path().join("settings.toml").is_file());
    assert!(app.fake.hotkeys().is_empty());
}

#[test]
fn look_writes_immediately_and_escape_restores_the_accent() {
    let app = App::new();
    app.view.go(Screen::Look, "");
    let w = app.window();
    let start = w.global::<Start>();
    start.invoke_choose_look(4);
    start.invoke_choose_slips(true);
    start.invoke_remember_accent();
    start.invoke_choose_accent(2);
    let read = || Settings::load(app.dir.path()).settings;
    assert!(read().paper_slips);
    assert_eq!(
        read().accent,
        hoardling::settings::Accent::Colour("teal".into())
    );
    start.invoke_restore_accent();
    assert_eq!(read().accent, hoardling::settings::Accent::Default);
    app.view.close();
    assert_eq!(start.get_front().size().width, 0);
}
