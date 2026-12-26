//! The queue of notices in the real window: what is drawn, what its buttons do and when its time
//! stands still.

mod desk;

use desk::{App, HOTKEY, settle};
use hoardling::notice_queue::{Cause, Kind, Notice};
use hoardling::settings::{Look, Settings};
use hoardling::{Clips, Screen};
use hoardling_core::Store;
use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model};
use std::time::Duration;

fn open(look: Look) -> App {
    let settings = Settings {
        look,
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.on_event(HOTKEY);
    app.until("the first rows", |app| !app.window().get_loading());
    for (n, text) in ["one", "two"].iter().enumerate() {
        app.copy(text);
        app.until("the copy is listed", |app| app.lines().len() == n + 1);
    }
    app
}

fn notice(app: &App) -> String {
    app.window().get_notice().into()
}

fn buttons(app: &App) -> Vec<String> {
    let answers = app.window().global::<Clips>().get_answers();
    answers.iter().map(|answer| answer.id.into()).collect()
}

fn click(app: &App, button: i32) {
    app.window().global::<Clips>().invoke_answered(button);
    settle();
}

fn send(app: &App, event: WindowEvent) {
    app.window().window().dispatch_event(event);
    settle();
}

fn question(name: &'static str) -> Notice {
    Notice {
        cause: Cause::Question(name),
        kind: Kind::Question,
        sentence: format!("Delete {name}?"),
        actions: [Some("cancel"), Some("delete")],
    }
}

#[test]
fn one_notice_is_drawn_and_a_button_goes_to_the_others() {
    let app = open(Look::Sheet);
    app.view.tell(Cause::CommandRefused, "First.");
    app.view.tell(Cause::WinV, "Second.");
    settle();
    assert_eq!(notice(&app), "First.");
    assert_eq!(buttons(&app), ["more"]);
    click(&app, 0);
    assert_eq!(notice(&app), "Second.");
    click(&app, 0);
    assert_eq!(notice(&app), "First.");
}

#[test]
fn a_command_that_is_refused_says_so_at_once() {
    let app = open(Look::Sheet);
    for older in [Cause::NotPasted, Cause::Done] {
        app.view.tell(older, "Older.");
        settle();
        assert_eq!(notice(&app), "Older.");
        app.view.tell(Cause::CommandRefused, "Refused.");
        settle();
        assert_eq!(notice(&app), "Refused.");
        app.view.end_notice(Cause::CommandRefused);
        app.view.end_notice(older);
    }
}

#[test]
fn the_button_of_a_new_history_opens_the_status_and_ends_it() {
    let app = open(Look::Sheet);
    app.view.tell(Cause::NewHistory, "This is a new history.");
    settle();
    assert_eq!(buttons(&app), ["status"]);
    click(&app, 0);
    app.until("the status", |app| app.view.shown() == Screen::Status);
    app.until("no notice", |app| notice(app).is_empty());
}

#[test]
fn a_pause_offers_to_resume() {
    let app = open(Look::Sheet);
    app.view.switch_pause();
    settle();
    assert_eq!(notice(&app), "Recording is paused.");
    assert_eq!(buttons(&app), ["pause"]);
    click(&app, 0);
    app.until("recording again", |app| !app.view.is_paused());
    app.until("no notice", |app| notice(app).is_empty());
}

#[test]
fn the_time_stands_still_while_the_pointer_is_on_the_notice() {
    for look in Look::ALL {
        let app = open(look);
        app.view.tell(Cause::WinV, "Something happened.");
        settle();
        assert!(app.view.notice_due().is_some(), "{look:?}");
        let window = app.window();
        let label = ElementHandle::find_by_accessible_label(&window, "Something happened.")
            .find(|label| label.size().height > 0.0)
            .unwrap_or_else(|| panic!("no notice in {look:?}"));
        let at = label.absolute_position();
        let position = LogicalPosition::new(at.x + 2.0, at.y + 2.0);
        send(&app, WindowEvent::PointerMoved { position });
        assert_eq!(app.view.notice_due(), None, "{look:?}");
        send(&app, WindowEvent::PointerExited);
        assert!(app.view.notice_due().is_some(), "{look:?}");
    }
}

#[test]
fn the_time_stands_still_for_control_a_mouse_button_and_the_focus() {
    let app = open(Look::Menu);
    app.view.tell(Cause::WinV, "Something happened.");
    settle();

    app.hold(Key::Control);
    settle();
    assert_eq!(app.view.notice_due(), None);
    send(
        &app,
        WindowEvent::KeyReleased {
            text: Key::Control.into(),
        },
    );
    assert!(app.view.notice_due().is_some());

    let position = LogicalPosition::new(1.0, 1.0);
    let button = PointerEventButton::Left;
    app.window().global::<Clips>().set_pointer_down(true);
    settle();
    assert_eq!(app.view.notice_due(), None);
    app.window().global::<Clips>().set_pointer_down(false);
    send(&app, WindowEvent::PointerReleased { position, button });
    assert!(app.view.notice_due().is_some());

    app.window().global::<Clips>().set_answer(0);
    settle();
    assert_eq!(app.view.notice_due(), None);
}

#[test]
fn a_hidden_window_needs_no_timer_and_the_notice_is_there_again() {
    let app = open(Look::Menu);
    app.view.tell(Cause::WinV, "Something happened.");
    app.view.close();
    settle();
    assert_eq!(app.view.notice_due(), None);
    app.view.on_event(HOTKEY);
    app.until("the window", |app| app.view.window().is_some());
    settle();
    assert_eq!(notice(&app), "Something happened.");
}

#[test]
fn a_question_that_has_only_just_come_takes_no_answer() {
    let app = open(Look::Sheet);
    assert!(app.view.notify(question("a")));
    assert!(app.view.notify(question("b")));
    assert!(!app.view.notify(question("a")));
    settle();
    let wait = || mock_elapsed_time(Duration::from_secs(5));
    wait();
    click(&app, 0);
    assert_eq!(notice(&app), "Delete b?");
    // The second half of a double click.
    click(&app, 0);
    assert_eq!(notice(&app), "Delete b?");
    wait();
    click(&app, 0);
    assert_eq!(notice(&app), "");
}
