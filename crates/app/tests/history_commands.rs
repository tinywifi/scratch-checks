//! The commands for the clips of the history, in the real window on a real store.

mod desk;

use desk::{App, HOTKEY, settle};
use hoardling::Screen;
use hoardling::commands::Here;
use hoardling::settings::{OpenOn, Settings};
use hoardling_core::Store;
use i_slint_backend_testing::mock_elapsed_time;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model};
use std::time::Duration;

fn open(settings: Settings, texts: &[&str]) -> App {
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.on_event(HOTKEY);
    for (n, text) in texts.iter().enumerate() {
        app.copy(text);
        app.until("the copy is listed", |app| app.lines().len() == n + 1);
    }
    app.select(0);
    app
}

fn run(app: &App, id: &str) {
    let here = app.view.marked();
    assert!(app.view.run_on(id, &here), "{id}");
}

/// All clips of the list at once, as several marks will give them.
fn run_on_all(app: &App, id: &str) {
    let mut clips = Vec::new();
    for at in 0..app.lines().len() {
        app.select(at as i32);
        clips.extend(app.view.marked().clips);
    }
    assert!(
        app.view.run_on(
            id,
            &Here {
                clips,
                ..Here::default()
            }
        ),
        "{id}"
    );
}

fn says(app: &App, text: &str) {
    app.until(text, |app| app.window().get_notice() == text);
}

/// `says` with the name that the key has on this system.
fn says_undo(app: &App, text: &str) {
    let held = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    says(app, &text.replace("Ctrl", held));
}

fn lists(app: &App, lines: &[&str]) {
    app.until(&format!("the list {lines:?}"), |app| app.lines() == lines);
}

fn chord(app: &App, key: char) {
    let window = app.window();
    let event = |event| window.window().dispatch_event(event);
    event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    app.press(key);
    event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    settle();
}

fn asked(app: &App) -> Vec<String> {
    app.until("the question", |app| app.view.shown() == Screen::Commands);
    let window = app.window();
    let commands = window.global::<hoardling::Commands>();
    let rows = commands.get_rows();
    rows.iter().map(|row| row.label.into()).collect()
}

/// The way a person takes: `>`, the name of the command and Enter.
fn by_list(app: &App, name: &str) {
    app.type_text(&format!(">{name}"));
    app.until("the command list", |app| {
        app.view.shown() == Screen::Commands
    });
    pause();
    // It runs a turn later, and what it asks can need an answer of the history first.
    let title = |app: &App| app.window().global::<hoardling::Commands>().get_name();
    let list = title(app);
    app.press(Key::Return);
    app.until("the question", |app| title(app) != list);
}

/// Past the pause after a change of screens.
fn pause() {
    mock_elapsed_time(Duration::from_millis(600));
}

#[test]
fn delete_says_how_to_bring_back_and_ctrl_z_does_it() {
    let app = open(Settings::default(), &["one", "two", "three"]);
    app.select(1);
    app.press(Key::Delete);
    lists(&app, &["three", "one"]);
    says_undo(&app, "1 clip deleted, Ctrl+Z brings it back.");
    chord(&app, 'z');
    lists(&app, &["three", "two", "one"]);
    says(&app, "1 clip brought back.");
}

#[test]
fn ctrl_z_takes_back_typing_before_it_brings_clips_back() {
    let app = open(Settings::default(), &["one", "two"]);
    app.press(Key::Delete);
    lists(&app, &["one"]);
    app.type_text("o");
    chord(&app, 'z');
    app.wait();
    assert_eq!(app.window().get_query(), "");
    lists(&app, &["one"]);
    chord(&app, 'z');
    lists(&app, &["two", "one"]);
}

#[test]
fn undo_brings_all_back_in_one_step() {
    let app = open(Settings::default(), &["one", "two", "three"]);
    run_on_all(&app, "delete");
    says_undo(&app, "3 clips deleted, Ctrl+Z brings them back.");
    run(&app, "undo-delete");
    lists(&app, &["three", "two", "one"]);
}

#[test]
fn clear_keeps_what_is_kept_and_several_clips_are_kept_at_once() {
    let app = open(Settings::default(), &["one", "two", "three"]);
    app.select(1);
    chord(&app, 'k');
    says(&app, "1 clip kept.");
    run(&app, "clear-history");
    lists(&app, &["two"]);
    says_undo(&app, "2 clips deleted, Ctrl+Z brings them back.");
    run(&app, "undo-delete");
    lists(&app, &["three", "two", "one"]);
    run_on_all(&app, "keep");
    says(&app, "2 clips kept.");
    run_on_all(&app, "keep");
    says(&app, "3 clips no longer kept.");
}

#[test]
fn a_second_press_of_keep_right_away_takes_the_mark_off() {
    let app = open(Settings::default(), &["one"]);
    run(&app, "keep");
    run(&app, "keep");
    says(&app, "1 clip no longer kept.");
}

#[test]
fn pins_hold_clips_at_the_ends_and_enter_still_pastes_the_newest() {
    let app = open(Settings::default(), &["one", "two", "three"]);
    app.select(2);
    run(&app, "pin-top");
    lists(&app, &["one", "three", "two"]);
    // The highlight does not travel with the clip.
    assert_eq!(app.selected_line(), "two");
    app.select(1);
    run(&app, "pin-bottom");
    lists(&app, &["one", "two", "three"]);
    app.press(Key::Escape);
    app.until("the window closes", |app| !app.view.is_open());
    app.view.on_event(HOTKEY);
    lists(&app, &["one", "two", "three"]);
    // The newest one, which is not the one on top.
    assert_eq!(app.selected_line(), "three");
    app.select(0);
    run(&app, "unpin");
    lists(&app, &["two", "one", "three"]);
}

#[test]
fn kept_first_lists_all_kept_clips() {
    let settings = Settings {
        kept_first: true,
        ..Settings::default()
    };
    let app = open(settings, &["one", "two", "three"]);
    app.select(2);
    run(&app, "keep");
    lists(&app, &["one", "three", "two"]);
}

#[test]
fn show_kept_lists_the_kept_clips_and_then_all_again() {
    let app = open(Settings::default(), &["one", "two"]);
    app.select(1);
    run(&app, "keep");
    says(&app, "1 clip kept.");
    run(&app, "show-kept");
    lists(&app, &["one"]);
    let place = || app.window().global::<hoardling::Clips>().get_place();
    assert_eq!(place(), "kept");
    run(&app, "show-kept");
    lists(&app, &["two", "one"]);
    assert_eq!(place(), "all");
}

#[test]
fn show_in_history_keeps_the_clip_selected() {
    let app = open(Settings::default(), &["one", "two", "three"]);
    app.type_text("two");
    lists(&app, &["two"]);
    run(&app, "show-in-history");
    lists(&app, &["three", "two", "one"]);
    app.until("the clip is selected", |app| app.selected_line() == "two");
    assert_eq!(app.window().get_query(), "");
}

#[test]
fn show_in_history_finds_a_clip_older_than_the_list() {
    let mut store = Store::in_memory().unwrap();
    for n in 0..1100 {
        store.add(&desk::capture(&format!("clip {n}."))).unwrap();
    }
    let app = App::with(store, Settings::default());
    app.view.on_event(HOTKEY);
    app.until("the list", |app| app.lines().len() == 1000);
    app.type_text("clip 5.");
    lists(&app, &["clip 5."]);
    app.select(0);
    run(&app, "show-in-history");
    app.until("the clip among its neighbours", |app| {
        app.lines().len() > 1 && app.selected_line() == "clip 5."
    });
    let at = app.window().get_selected() as usize;
    let lines = app.lines();
    assert_eq!([&*lines[at - 1], &lines[at + 1]], ["clip 6.", "clip 4."]);
    // A new copy does not take the clip out of the list again.
    app.copy("new");
    app.wait();
    assert_eq!(app.selected_line(), "clip 5.");
}

#[test]
fn order_stays_when_pasting_does_not_move() {
    let settings = Settings {
        paste_moves_up: false,
        ..Settings::default()
    };
    let app = open(settings, &["one", "two"]);
    app.select(1);
    app.press(Key::Return);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    app.view.on_event(HOTKEY);
    app.wait();
    lists(&app, &["two", "one"]);
    assert_eq!(app.selected_line(), "two");
}

#[test]
fn reopens_on_the_last_used_clip() {
    let settings = Settings {
        paste_moves_up: false,
        open_on: OpenOn::Last,
        ..Settings::default()
    };
    let app = open(settings, &["one", "two"]);
    app.select(1);
    app.press(Key::Return);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    app.view.on_event(HOTKEY);
    lists(&app, &["two", "one"]);
    app.until("the last used clip", |app| app.selected_line() == "one");
}

#[test]
fn forgetting_asks_and_starts_on_the_answer_that_changes_nothing() {
    let app = open(Settings::default(), &["one", "two"]);
    app.press(Key::Delete);
    says_undo(&app, "1 clip deleted, Ctrl+Z brings it back.");
    by_list(&app, "forget deleted");
    assert_eq!(asked(&app), ["Cancel", "Delete for good"]);
    pause();
    app.press(Key::Return);
    app.until("the clips", |app| app.view.shown() == Screen::Clips);
    run(&app, "undo-delete");
    lists(&app, &["two", "one"]);

    pause();
    app.select(0);
    app.press(Key::Delete);
    lists(&app, &["one"]);
    run(&app, "forget-deleted");
    asked(&app);
    pause();
    app.press(Key::DownArrow);
    app.press(Key::Return);
    says(&app, "1 deleted clip removed for good.");
    pause();
    run(&app, "undo-delete");
    says(&app, "There is nothing to bring back.");
}

#[test]
fn an_expiry_time_is_for_the_clips_that_were_chosen_when_it_was_asked() {
    let app = open(Settings::default(), &["one", "two"]);
    app.select(1);
    by_list(&app, "expire at");
    let choices = asked(&app);
    assert_eq!(choices[..2], ["Never", "After 1 hour"]);
    app.copy("three");
    app.wait();
    app.type_text("2 m");
    pause();
    app.press(Key::Return);
    app.wait();
    assert_eq!(app.view.shown(), Screen::Commands, "“m” is refused");
    app.press(Key::Backspace);
    app.press(Key::Backspace);
    app.type_text(" days");
    assert_eq!(asked(&app), ["After 2 days"]);
    app.press(Key::Return);
    says(&app, "1 clip will expire.");
}

#[test]
fn a_title_is_set_and_an_empty_field_keeps_it() {
    let app = open(Settings::default(), &["one"]);
    by_list(&app, "set a title");
    assert_eq!(asked(&app), ["Cancel"]);
    app.type_text("Name");
    pause();
    app.press(Key::Return);
    says(&app, "Title saved.");
    app.until("the title", |app| {
        app.view.marked().clips[0].title.is_some()
    });
    pause();
    run(&app, "set-title");
    assert_eq!(asked(&app), ["Cancel", "Remove the title"]);
    pause();
    app.press(Key::Return);
    app.until("the clips", |app| app.view.shown() == Screen::Clips);
    app.wait();
    assert_eq!(app.view.marked().clips[0].title.as_deref(), Some("Name"));
}

#[test]
fn a_clip_without_an_original_says_so() {
    let app = open(Settings::default(), &["one"]);
    run(&app, "restore-original");
    says(
        &app,
        "This clip has no other original: its text was not cleaned.",
    );
}

#[test]
fn a_clip_that_is_gone_when_its_question_is_answered_is_said_to_be_gone() {
    let app = open(Settings::default(), &["one", "two"]);
    let gone = app.view.marked();
    run(&app, "set-title");
    asked(&app);
    app.type_text("x");
    assert!(app.view.run_on("delete", &gone));
    pause();
    app.press(Key::Return);
    says(&app, "That clip is not in the history any more.");
    lists(&app, &["one"]);
}
