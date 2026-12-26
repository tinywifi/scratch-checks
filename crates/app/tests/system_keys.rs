//! The hotkeys that work in every app, in the app itself.

mod desk;

use desk::{App, HOTKEY, capture};
use hoardling::settings::{CommandHotkey, Settings};
use hoardling::view::Call;
use hoardling::worker::Job;
use hoardling::{Clips, Screen};
use hoardling_core::{Added, ClipId, GroupId, HotkeyTarget, Store};
use hoardling_sys::Event;
use slint::ComponentHandle;
use std::collections::BTreeMap;

fn command(id: &str, keys: &str) -> CommandHotkey {
    CommandHotkey {
        command: id.into(),
        keys: keys.into(),
    }
}

fn with_commands(hotkeys: &[(&str, &str)]) -> Settings {
    Settings {
        command_hotkeys: hotkeys.iter().map(|(id, keys)| command(id, keys)).collect(),
        ..Settings::default()
    }
}

/// The keys that the system holds for Hoardling.
fn held(app: &App) -> Vec<String> {
    app.fake.hotkeys().into_values().collect()
}

/// What the window says when it opens.
fn said(app: &App) -> String {
    app.view.open();
    let notice = app.window().get_notice();
    app.view.close();
    notice.into()
}

/// What the status calls the hotkeys that do not work.
fn broken(app: &App) -> Vec<String> {
    let health = app.view.health.borrow();
    let faults = health.status().hotkeys.iter();
    faults
        .map(|problem| match problem {
            hoardling::health::Problem::Hotkey(fault) => fault.command.clone(),
            _ => panic!("no hotkey"),
        })
        .collect()
}

#[test]
fn a_new_hotkey_that_is_refused_leaves_the_old_one_and_is_told() {
    let app = App::new();
    let old = held(&app);
    app.fake.refuse("set_hotkey");
    app.view.change_settings(Settings {
        hotkey: "Ctrl+Alt+H".into(),
        ..Settings::default()
    });
    assert_eq!(held(&app), old);
    assert_eq!(broken(&app), ["hotkey"]);
    let notice = said(&app);
    assert!(notice.contains("The hotkey for the window"), "{notice}");
    app.view.on_event(HOTKEY);
    assert!(app.view.is_open());
    app.view.close();

    app.fake.refuse_nothing();
    assert_eq!(said(&app), "");
    assert_eq!(held(&app), ["Ctrl+Alt+H"]);
    assert_eq!(broken(&app), [""; 0]);
}

#[test]
fn no_hotkey_at_all_is_a_choice() {
    let app = App::new();
    app.view.change_settings(Settings {
        hotkey: "".into(),
        ..Settings::default()
    });
    assert_eq!(held(&app), [""; 0]);
    assert_eq!(said(&app), "");
    assert_eq!(broken(&app), [""; 0]);
}

#[test]
fn every_hotkey_of_the_settings_is_registered() {
    let app = App::new();
    app.view
        .change_settings(with_commands(&[("pause", "Ctrl+Alt+F1")]));
    let window = Settings::default().hotkey;
    let hotkeys = [(1, window.clone()), (100, "Ctrl+Alt+F1".into())];
    assert_eq!(app.fake.hotkeys(), BTreeMap::from(hotkeys));
    app.view.change_settings(Settings::default());
    assert_eq!(app.fake.hotkeys(), BTreeMap::from([(1, window)]));
}

#[test]
fn the_status_knows_each_hotkey_that_is_lost_in_sleep() {
    let settings = with_commands(&[("pause", "Ctrl+Alt+F1")]);
    let app = App::with(Store::in_memory().unwrap(), settings);
    assert_eq!(broken(&app), [""; 0]);
    app.fake.refuse("set_hotkey");
    app.view.on_woke();
    assert_eq!(broken(&app), ["hotkey", "pause"]);
    app.fake.refuse_nothing();
    app.view.on_woke();
    assert_eq!(broken(&app), [""; 0]);
}

#[test]
fn two_hotkeys_on_the_same_keys_are_told_at_the_start() {
    let settings = with_commands(&[("pause", "Ctrl+Alt+F1"), ("skip-next", "Ctrl+Alt+F1")]);
    let app = App::with(Store::in_memory().unwrap(), settings);
    assert_eq!(broken(&app), ["skip-next"]);
    assert!(said(&app).contains("Skip the next copy"));
    // It stays until another key is chosen.
    assert!(said(&app).contains("Skip the next copy"));
    app.view
        .change_settings(with_commands(&[("pause", "Ctrl+Alt+F1")]));
    assert_eq!(said(&app), "");
}

fn add(store: &mut Store, text: &str) -> ClipId {
    match store.add(&capture(text)).unwrap() {
        Added::New(id) | Added::Moved(id) | Added::Restored(id) => id,
        Added::TooLarge => panic!("too large"),
    }
}

/// A clip with a hotkey below another clip, and a group with one that has a clip in it.
fn history() -> Store {
    let mut store = Store::in_memory().unwrap();
    let clip = add(&mut store, "kind regards");
    let filed = add(&mut store, "an invoice");
    add(&mut store, "the newest");
    let group = store.add_group(None, "Bills and more").unwrap();
    store.set_group(&[filed], Some(group)).unwrap();
    let keys = [
        (HotkeyTarget::Clip(clip), "Ctrl+Alt+F1"),
        (HotkeyTarget::Group(group), "Ctrl+Alt+F2"),
    ];
    for (target, keys) in keys {
        store.set_hotkey(target, Some(keys)).unwrap();
    }
    store
}

fn ready(settings: Settings) -> App {
    let app = App::with(history(), settings);
    app.until("the hotkeys of the history", |app| held(app).len() > 2);
    app
}

/// Presses these keys in another app.
fn press(app: &App, keys: &str) {
    let mut hotkeys = app.fake.hotkeys().into_iter();
    let (id, _) = hotkeys.find(|(_, held)| held == keys).expect(keys);
    app.view.on_event(Event::Hotkey(id));
}

fn written(app: &App) -> Vec<u8> {
    let formats = app.fake.written().into_iter();
    let mut text = formats.filter(|format| format.name == "text/plain");
    text.next().map(|format| format.data).unwrap_or_default()
}

fn change(app: &App, change: impl FnOnce(&mut Store) + Send + 'static) {
    app.view.send(Job::With(Box::new(move |store| {
        change(store);
        let call: Call = Box::new(|view| view.follow(hoardling::screens::News::Clips));
        call
    })));
}

#[test]
fn the_hotkey_of_a_clip_pastes_it_without_the_window() {
    let app = ready(Settings::default());
    press(&app, "Ctrl+Alt+F1");
    app.until("the paste", |app| app.fake.calls().contains(&"paste"));
    assert_eq!(written(&app), b"kind regards");
    assert!(!app.fake.calls().contains(&"come_forward"));
}

#[test]
fn the_hotkey_of_a_group_opens_the_window_on_it() {
    let app = ready(Settings::default());
    press(&app, "Ctrl+Alt+F2");
    app.until("its clips", |app| app.lines() == ["an invoice"]);

    // Also when the list is open already.
    app.window().global::<Clips>().invoke_visit("all".into());
    app.until("all clips", |app| app.lines().len() == 3);
    press(&app, "Ctrl+Alt+F2");
    app.until("its clips again", |app| app.lines() == ["an invoice"]);
}

#[test]
fn the_hotkey_of_a_command_runs_it_on_the_last_clip() {
    let app = ready(with_commands(&[
        ("paste", "Ctrl+Alt+F3"),
        ("pause", "Ctrl+Alt+F4"),
    ]));
    press(&app, "Ctrl+Alt+F4");
    assert!(app.view.is_paused());
    press(&app, "Ctrl+Alt+F3");
    app.until("the paste", |app| app.fake.calls().contains(&"paste"));
    assert_eq!(written(&app), b"the newest");
    assert!(!app.view.is_open());
}

#[test]
fn a_command_that_has_nothing_to_do_says_so() {
    let settings = with_commands(&[("paste", "Ctrl+Alt+F3")]);
    let app = App::with(Store::in_memory().unwrap(), settings);
    press(&app, "Ctrl+Alt+F3");
    app.wait();
    assert_eq!(said(&app), "There is nothing for “Paste” to do right now.");
}

#[test]
fn a_hotkey_goes_with_its_clip() {
    let app = ready(Settings::default());
    change(&app, |store| {
        let owner = store.hotkeys().unwrap()[0].1;
        let HotkeyTarget::Clip(clip) = owner else {
            panic!("no clip")
        };
        store.delete(&[clip]).unwrap();
    });
    app.until("one hotkey less", |app| held(app).len() == 2);
    assert!(!held(&app).contains(&"Ctrl+Alt+F1".to_string()));
    change(&app, |store| {
        let group = GroupId(1);
        let target = HotkeyTarget::Group(group);
        store.set_hotkey(target, Some("Ctrl+Alt+F9")).unwrap();
    });
    app.until("the other keys", |app| {
        held(app).contains(&"Ctrl+Alt+F9".to_string())
    });
}

fn in_front(app: &App, program: &str) {
    app.view.on_app_in_front(hoardling_core::App {
        program: Some(program.into()),
        path: None,
    });
}

#[test]
fn hotkeys_are_off_while_a_listed_app_is_in_front() {
    let app = App::with(
        Store::in_memory().unwrap(),
        Settings {
            win_v: true,
            hotkeys_off_in: vec!["mstsc.exe".into()],
            ..with_commands(&[("pause", "Ctrl+Alt+F1")])
        },
    );
    let all = held(&app);
    assert_eq!(all.len(), 3);
    in_front(&app, "notepad.exe");
    assert_eq!(held(&app), all);

    in_front(&app, "mstsc.exe");
    assert_eq!(held(&app), [""; 0]);
    // A change waits until that app is gone.
    app.view.change_settings(Settings {
        hotkey: "Ctrl+Alt+H".into(),
        ..app.view.settings()
    });
    assert_eq!(held(&app), [""; 0]);
    assert_eq!(broken(&app), [""; 0]);

    in_front(&app, "notepad.exe");
    assert_eq!(held(&app), ["Ctrl+Alt+H", "Win+V", "Ctrl+Alt+F1"]);
    assert_eq!(said(&app), "");

    // One that another program took meanwhile is told of.
    in_front(&app, "mstsc.exe");
    app.fake.refuse("set_hotkey");
    in_front(&app, "notepad.exe");
    assert_eq!(broken(&app), ["hotkey", "pause", "win-v"]);
    assert!(said(&app).contains("does not work"));
}

#[test]
fn an_app_that_is_taken_off_the_list_gives_the_hotkeys_back() {
    let settings = Settings {
        hotkeys_off_in: vec!["mstsc.exe".into()],
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    in_front(&app, "mstsc.exe");
    assert_eq!(held(&app), [""; 0]);
    app.view.change_settings(Settings::default());
    assert_eq!(held(&app).len(), 1);
}

#[test]
fn without_a_group_there_is_nothing_to_ask_about() {
    let app = App::open_with(&["one"]);
    assert!(app.view.run("group-hotkey", false));
    app.until("the answer", |app| !app.window().get_notice().is_empty());
    let notice = app.window().get_notice();
    assert_eq!(notice, "There is no group yet. Make a group first.");
    assert_eq!(app.view.shown(), Screen::Clips);
}

#[test]
fn the_question_for_a_group_opens_no_window_that_was_closed() {
    let app = ready(Settings::default());
    app.view.open();
    assert!(app.view.run("group-hotkey", false));
    app.view.close();
    app.wait();
    assert!(!app.view.is_open());
}
