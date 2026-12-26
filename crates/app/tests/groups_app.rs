//! What the groups change in the rest of the app: the list, the footer and new copies.

mod desk;

use desk::{App, HOTKEY, capture, settle};
use hoardling::settings::Settings;
use hoardling::worker::Job;
use hoardling::{Frame, Groups};
use hoardling_core::{Added, GroupId, Store};
use i_slint_backend_testing::mock_elapsed_time;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model};
use std::sync::mpsc;
use std::time::Duration;

/// A little more than a new screen takes no Enter for.
const PAUSE: Duration = Duration::from_millis(510);

/// "Work" with "Clients" inside, one clip in each, and one clip in no group.
fn store() -> (Store, GroupId) {
    let mut store = Store::in_memory().unwrap();
    let work = store.add_group(None, "Work").unwrap();
    let clients = store.add_group(Some(work), "Clients").unwrap();
    for (text, group) in [
        ("outer note", Some(work)),
        ("inner note", Some(clients)),
        ("loose note", None),
    ] {
        let Added::New(id) = store.add(&capture(text)).unwrap() else {
            panic!("not new: {text}");
        };
        store.set_group(&[id], group).unwrap();
    }
    (store, work)
}

fn opened(settings: Settings) -> (App, GroupId) {
    let (store, work) = store();
    let app = App::with(store, settings);
    app.view.on_event(HOTKEY);
    app.until("the clips", |app| !app.lines().is_empty());
    (app, work)
}

/// What the store says, asked behind all that was asked before.
fn ask<T: Send + 'static>(app: &App, what: impl FnOnce(&mut Store) -> T + Send + 'static) -> T {
    let (send, answer) = mpsc::channel();
    app.view.send(Job::With(Box::new(move |store| {
        send.send(what(store)).unwrap();
        Box::new(|_| {})
    })));
    let value = std::cell::RefCell::new(None);
    app.until("the store", |_| {
        if let Ok(got) = answer.try_recv() {
            value.replace(Some(got));
        }
        value.borrow().is_some()
    });
    value.into_inner().unwrap()
}

/// The clips of the history, newest first, with the name of their group.
fn filed(app: &App) -> Vec<(String, String)> {
    ask(app, |store| {
        let groups = store.groups().unwrap();
        let rows = store.recent(100, None).unwrap();
        rows.iter()
            .map(|row| {
                let group = groups.iter().find(|g| Some(g.id) == row.group);
                (
                    row.preview.clone(),
                    group.map_or_else(String::new, |g| g.name.clone()),
                )
            })
            .collect()
    })
}

/// Runs a command on the list and picks the group that `typed` finds.
fn pick(app: &App, command: &str, typed: &str) {
    mock_elapsed_time(PAUSE);
    assert!(app.view.run(command, false), "{command}");
    app.until("the groups", |app| {
        app.window().global::<Groups>().get_rows().row_count() > 0
    });
    mock_elapsed_time(PAUSE);
    if typed.is_empty() {
        // The first row. Without Control the key moves in the search field.
        app.hold(Key::Control);
        // A Mac has Cmd with the arrow for that, which Slint calls Control.
        app.press(if cfg!(target_os = "macos") {
            Key::UpArrow
        } else {
            Key::Home
        });
        let held = Key::Control.into();
        let released = WindowEvent::KeyReleased { text: held };
        app.window().window().dispatch_event(released);
        mock_elapsed_time(PAUSE);
    }
    app.type_text(typed);
    app.press(Key::Return);
    app.until("the list", |app| {
        app.window().global::<Groups>().get_rows().row_count() == 0
    });
    ask(app, |_| ());
    app.wait();
}

fn hint(app: &App) -> String {
    app.window().global::<Frame>().get_hint().into()
}

fn footer(app: &App) -> Vec<String> {
    let keys = app.window().get_keys();
    keys.iter().map(|hint| hint.action.into()).collect()
}

fn named_in_footer(app: &App, name: &str) -> bool {
    footer(app).iter().any(|words| words.contains(name))
}

#[test]
fn an_open_group_shows_only_its_clips_and_takes_no_new_copy() {
    let (app, _) = opened(Settings::default());
    pick(&app, "open-group", "Work");
    // With what is in the groups inside.
    assert_eq!(app.lines(), ["inner note", "outer note"]);
    assert!(hint(&app).contains("Work"), "{}", hint(&app));

    app.type_text("loose");
    app.until("no match", |app| app.lines().is_empty());
    app.copy("fresh note");
    app.wait();
    assert!(app.lines().is_empty());
    assert_eq!(filed(&app)[0], ("fresh note".into(), String::new()));
}

#[test]
fn leaving_a_group_shows_all_clips_again() {
    let (app, _) = opened(Settings::default());
    pick(&app, "open-group", "Work");
    // "All clips" is the first row while a group is open.
    pick(&app, "open-group", "");
    assert_eq!(app.lines().len(), 3);
    assert!(!hint(&app).contains("Work"), "{}", hint(&app));
}

#[test]
fn closing_the_window_ends_the_open_group() {
    let (app, _) = opened(Settings::default());
    pick(&app, "open-group", "Work");
    app.press(Key::Escape);
    app.until("the window is away", |app| {
        app.view.window().is_none() || !app.view.is_open()
    });
    app.view.on_event(HOTKEY);
    app.until("all clips", |app| app.lines().len() == 3);
}

#[test]
fn the_active_group_receives_new_clips_and_is_named_in_the_footer() {
    let (app, _) = opened(Settings::default());
    pick(&app, "active-group", "Clients");
    assert!(named_in_footer(&app, "Clients"), "{:?}", footer(&app));
    assert_eq!(app.view.settings().active_group, ["Work", "Clients"]);

    app.copy("fresh note");
    app.until("the copy", |app| app.lines().len() == 4);
    // One that is in the history already.
    app.copy("loose note");
    app.wait();
    let filed = filed(&app);
    assert!(
        filed.contains(&("fresh note".into(), "Clients".into())),
        "{filed:?}"
    );
    assert!(
        filed.contains(&("loose note".into(), "Clients".into())),
        "{filed:?}"
    );
    assert!(
        filed.contains(&("outer note".into(), "Work".into())),
        "{filed:?}"
    );
}

#[test]
fn the_active_group_of_the_last_time_is_taken_up_again() {
    let settings = Settings {
        active_group: vec!["Work".into()],
        ..Settings::default()
    };
    let (app, _) = opened(settings);
    app.until("the footer", |app| named_in_footer(app, "Work"));
    app.copy("fresh note");
    app.until("the copy", |app| app.lines().len() == 4);
    assert_eq!(filed(&app)[0], ("fresh note".into(), "Work".into()));
}

#[test]
fn an_active_group_that_is_gone_is_forgotten_and_takes_nothing() {
    let settings = Settings {
        active_group: vec!["Garden".into()],
        ..Settings::default()
    };
    let (app, _) = opened(settings);
    app.until("the setting is cleared", |app| {
        app.view.settings().active_group.is_empty()
    });
    app.copy("fresh note");
    app.until("the copy", |app| app.lines().len() == 4);
    assert_eq!(filed(&app)[0], ("fresh note".into(), String::new()));
}

#[test]
fn moving_keeps_the_place_in_the_list() {
    let (app, _) = opened(Settings::default());
    app.select(1);
    pick(&app, "move-to-group", "Clients");
    assert_eq!(app.lines(), ["loose note", "inner note", "outer note"]);
    assert_eq!(app.window().get_selected(), 1);
    assert_eq!(filed(&app)[1], ("inner note".into(), "Clients".into()));
}

#[test]
fn a_clip_is_taken_out_of_its_group() {
    let (app, _) = opened(Settings::default());
    app.select(2);
    mock_elapsed_time(PAUSE);
    assert!(app.view.run("leave-group", false));
    app.wait();
    assert_eq!(filed(&app)[2], ("outer note".into(), String::new()));
}

#[test]
fn a_group_deleted_with_its_clips_can_be_brought_back() {
    let (app, _) = opened(Settings::default());
    // As a person takes it: the list of commands, the command, the group, the question.
    mock_elapsed_time(PAUSE);
    assert!(app.view.run("commands", false));
    app.wait();
    mock_elapsed_time(PAUSE);
    app.type_text("Delete group");
    app.press(Key::Return);
    app.until("the groups", |app| {
        app.window().global::<Groups>().get_rows().row_count() > 0
    });
    mock_elapsed_time(PAUSE);
    app.type_text("Work");
    app.press(Key::Return);
    app.until("the question", |app| {
        app.window().global::<Groups>().get_question().row_count() > 0
    });
    mock_elapsed_time(PAUSE);
    let screen = app.window();
    let screen = screen.global::<Groups>();
    screen.invoke_answered(screen.get_asked_id(), true);
    settle();
    app.wait();
    assert_eq!(filed(&app).len(), 1);
    ask(&app, |store| store.undo_delete().map(|_| ()).unwrap());
    assert_eq!(filed(&app).len(), 3);
    assert_eq!(ask(&app, |store| store.groups().unwrap().len()), 2);
}

#[test]
fn deleting_the_open_group_shows_all_clips_again() {
    let (app, _) = opened(Settings::default());
    pick(&app, "open-group", "Work");
    mock_elapsed_time(PAUSE);
    assert!(app.view.run("delete-group", false));
    app.until("the groups", |app| {
        app.window().global::<Groups>().get_rows().row_count() > 0
    });
    mock_elapsed_time(PAUSE);
    app.type_text("Work");
    app.press(Key::Return);
    app.until("the question", |app| {
        app.window().global::<Groups>().get_question().row_count() > 0
    });
    mock_elapsed_time(PAUSE);
    let screen = app.window();
    let screen = screen.global::<Groups>();
    // The clips are kept.
    screen.invoke_answered(screen.get_asked_id(), false);
    settle();
    app.wait();
    app.press(Key::Escape);
    app.until("all clips", |app| app.lines().len() == 3);
    assert!(!hint(&app).contains("Work"), "{}", hint(&app));
}

#[test]
fn a_late_change_does_not_open_the_group_of_a_window_that_was_put_away() {
    let (app, _) = opened(Settings::default());
    pick(&app, "open-group", "Work");
    app.select(1);
    mock_elapsed_time(PAUSE);
    // Nothing that the store answers is taken in before the window has come again.
    assert!(app.view.run("leave-group", false));
    app.press(Key::Escape);
    assert!(!app.view.is_open());
    app.view.on_event(HOTKEY);
    ask(&app, |_| ());
    app.wait();
    assert_eq!(app.lines().len(), 3);
}

// Takes as long as the clean-up of the app, which a test cannot hurry.
#[test]
fn with_a_group_for_new_clips_the_history_comes_to_rest() {
    let settings = Settings {
        active_group: vec!["Work".into()],
        ..Settings::default()
    };
    let (app, _) = opened(settings);
    app.copy("fresh note");
    app.until("the copy", |app| app.lines().len() == 4);
    let start = std::time::Instant::now();
    let mut late = Vec::new();
    // One clean-up after the copy is due at 30 s. After that nothing is left to do.
    while start.elapsed() < Duration::from_secs(100) {
        if let Ok(call) = app.calls.recv_timeout(Duration::from_millis(100)) {
            if start.elapsed() > Duration::from_secs(45) {
                late.push(start.elapsed().as_secs());
            }
            call(&app.view);
        }
        settle();
    }
    assert!(
        late.is_empty(),
        "work went on with nothing to do, at seconds {late:?}"
    );
}
