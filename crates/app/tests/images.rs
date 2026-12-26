//! The two commands for pictures, in the real window.

mod desk;

use desk::{App, HOTKEY, capture};
use hoardling::commands::Here;
use hoardling::images::{SaveError, save};
use hoardling::settings::{PatternRule, Settings};
use hoardling::worker::Job;
use hoardling_core::{Added, Capture, Format, Origin, Store};
use hoardling_sys::Error;
use hoardling_sys::ocr::OcrError;
use slint::platform::Key;
use std::cell::OnceCell;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Duration;

const BYTES: &[u8] = b"\x89PNG\r\n\x1a\n not a real one";
// 2026-12-25 14:30:05 UTC.
const AT: i64 = 1_798_209_005_250;
const READING: &str = "Reading the text in the picture. Press Esc to stop.";
const SAVED: &str = "The picture was saved.";

fn picture() -> Capture {
    Capture {
        formats: vec![Format {
            name: "image/png".into(),
            data: BYTES.to_vec(),
        }],
        source_app: None,
        at: AT,
        origin: Origin::default(),
    }
}

/// The window is open, and the clip on top is a picture.
fn app_with(settings: Settings, older: &[&str]) -> App {
    let mut store = Store::in_memory().unwrap();
    for text in older {
        store.add(&capture(text)).unwrap();
    }
    store.add(&picture()).unwrap();
    let app = App::with(store, settings);
    app.view.on_event(HOTKEY);
    app.until("the clips", |app| app.lines().len() == older.len() + 1);
    app.select(0);
    app
}

fn app() -> App {
    app_with(Settings::default(), &[])
}

fn notice(app: &App) -> String {
    app.window().get_notice().into()
}

fn until_told(app: &App, words: &str) {
    app.until(words, |app| notice(app).contains(words));
}

/// Reads the marked picture. The text in it is what is sent, and whether it was cancelled is what
/// comes back.
fn read_slowly(app: &App) -> (Sender<&'static str>, Receiver<bool>) {
    let (tell, text) = mpsc::channel::<&str>();
    let (say, cancelled) = mpsc::channel();
    app.view
        .read_picture(&app.view.marked(), move |png, cancel: &AtomicBool| {
            assert_eq!(png, BYTES);
            let text = text.recv().unwrap_or_default();
            let _ = say.send(cancel.load(Ordering::Relaxed));
            Ok(text.to_string())
        });
    until_told(app, READING);
    (tell, cancelled)
}

fn titles(app: &App) -> Vec<Option<String>> {
    let (tx, rx) = mpsc::channel();
    app.view.send(Job::Read(Box::new(move |store| {
        let rows = store.unwrap().recent(10, None).unwrap();
        tx.send(rows.into_iter().map(|row| row.title).collect())
            .unwrap();
        Box::new(|_| {})
    })));
    rx.recv().unwrap()
}

#[test]
fn the_text_in_a_picture_becomes_a_clip_while_the_window_goes_on() {
    let app = app();
    let (text, _) = read_slowly(&app);
    app.copy("copied meanwhile");
    app.until("the copy", |app| app.lines().len() == 2);
    text.send("words").unwrap();
    until_told(&app, "The text in the picture was saved as a clip.");
    app.until("the text", |app| app.lines().len() == 3);
    assert_eq!(app.lines()[0], "words");
    assert_eq!(titles(&app)[0].as_deref(), Some("Text from image"));
}

#[test]
fn text_that_a_rule_leaves_out_is_not_saved() {
    let settings = Settings {
        skip_patterns: vec![PatternRule {
            pattern: "secret".into(),
            app: None,
        }],
        ..Settings::default()
    };
    let app = app_with(settings, &[]);
    let (text, _) = read_slowly(&app);
    text.send("a secret in a picture").unwrap();
    until_told(&app, "left out by the rule \"secret\"");
    app.wait();
    assert_eq!(app.lines().len(), 1);
}

#[test]
fn esc_stops_the_reading_before_it_closes_the_window() {
    let app = app();
    let (text, cancelled) = read_slowly(&app);
    app.press(Key::Escape);
    assert_eq!(notice(&app), "The picture is not read any further.");
    text.send("words").unwrap();
    assert!(cancelled.recv().unwrap());
    app.wait();
    assert_eq!(app.lines().len(), 1);
    app.press(Key::Escape);
    assert!(!app.view.is_open());
}

#[test]
fn the_text_of_a_deleted_picture_does_not_come_back() {
    let app = app_with(Settings::default(), &["older"]);
    let (text, cancelled) = read_slowly(&app);
    assert!(app.view.run("delete", false));
    text.send("words").unwrap();
    assert!(cancelled.recv().unwrap());
    app.wait();
    assert_eq!(app.lines(), ["older"]);
}

#[test]
fn the_text_of_a_picture_that_something_else_deleted_does_not_come_back() {
    let app = app_with(Settings::default(), &["older"]);
    let id = app.view.marked().clips[0].id;
    let (text, cancelled) = read_slowly(&app);
    app.view.send(Job::With(Box::new(move |store| {
        store.delete(&[id]).unwrap();
        Box::new(|_| {})
    })));
    text.send("words").unwrap();
    assert!(!cancelled.recv().unwrap());
    app.until("the end of it", |app| notice(app).is_empty());
    app.until("the list", |app| app.lines() == ["older"]);
    app.wait();
    assert_eq!(app.lines(), ["older"]);
}

/// Another picture has the same id in it.
fn open_the_next_history(app: &App) {
    app.view.send(Job::Reopen(Box::new(|| {
        let mut next = Store::in_memory().unwrap();
        next.add(&picture()).unwrap();
        (Some(next), Box::new(|_| {}))
    })));
}

#[test]
fn text_from_one_history_does_not_get_into_the_next() {
    let app = app();
    let (text, cancelled) = read_slowly(&app);
    open_the_next_history(&app);
    text.send("words").unwrap();
    assert!(cancelled.recv().unwrap());
    app.until("the next history", |app| app.lines().len() == 1);
    app.wait();
    assert_eq!(app.lines().len(), 1);
}

#[test]
fn nor_does_the_text_of_a_picture_that_was_on_its_way() {
    let app = app();
    let (tell, told) = mpsc::channel();
    app.view.read_picture(&app.view.marked(), move |_, _| {
        tell.send(()).unwrap();
        Ok("words".into())
    });
    open_the_next_history(&app);
    app.until("the reading", |_| told.try_recv().is_ok());
    app.until("the next history", |app| app.lines().len() == 1);
    app.wait();
    assert_eq!(app.lines().len(), 1);
    assert_eq!(notice(&app), "");
}

#[test]
fn a_clip_with_the_same_text_keeps_its_title() {
    let mut store = Store::in_memory().unwrap();
    let Added::New(id) = store.add(&capture("words")).unwrap() else {
        panic!("not new");
    };
    store.set_title(id, Some("mine")).unwrap();
    store.add(&picture()).unwrap();
    let app = App::with(store, Settings::default());
    app.view.on_event(HOTKEY);
    app.until("the clips", |app| app.lines().len() == 2);
    app.select(0);
    let (text, _) = read_slowly(&app);
    text.send("words").unwrap();
    until_told(&app, "was saved as a clip");
    assert_eq!(titles(&app), [Some("mine".to_string()), None]);
}

#[test]
fn what_came_of_the_reading_is_told() {
    let app = app();
    let read = |text: Result<&'static str, OcrError>| {
        let read = move |_: &[u8], _: &AtomicBool| text.map(str::to_string);
        app.view.read_picture(&app.view.marked(), read);
    };
    read(Ok(" \n"));
    until_told(&app, "No text was found in the picture.");
    assert!(!notice(&app).contains(READING));
    read(Err(OcrError::BadImage));
    until_told(&app, "it is too large");
    read(Err(OcrError::NoLanguage));
    until_told(&app, "language");
    assert_eq!(app.lines().len(), 1);
}

#[test]
fn one_picture_is_read_at_a_time() {
    let app = app();
    let (text, _) = read_slowly(&app);
    app.view
        .read_picture(&app.view.marked(), |_, _| Ok("other".into()));
    until_told(&app, "Another picture is still being read");
    text.send("words").unwrap();
    until_told(&app, "was saved as a clip");
    app.until("the text", |app| app.lines().len() == 2);
}

#[test]
fn a_closed_window_stops_no_reading_and_says_so_when_it_opens() {
    let app = app();
    let (text, cancelled) = read_slowly(&app);
    app.view.close();
    app.view.open();
    until_told(&app, READING);
    app.view.close();
    text.send("words").unwrap();
    assert!(!cancelled.recv().unwrap());
    app.wait();
    app.view.open();
    until_told(&app, "The text in the picture was saved as a clip.");
    assert!(!notice(&app).contains(READING));
    app.until("the text", |app| app.lines().len() == 2);
}

#[test]
fn a_picture_is_read_only_if_the_person_has_asked_for_that() {
    let settings = Settings {
        ocr: true,
        ..Settings::default()
    };
    let app = app_with(Settings::default(), &["text"]);
    let run = |id: &str| app.view.run_on(id, &app.view.marked());
    assert!(!run("read-image"));
    app.view.change_settings(settings);
    assert!(run("read-image"));
    // The real reader has looked at it.
    until_told(&app, "it is too large");
    app.select(1);
    assert!(!run("read-image"));
    assert!(!run("save-image"));
    assert!(!app.view.run_on("save-image", &Here::default()));
}

/// Saves the marked picture where `chosen` says, and gives the name that was proposed.
fn save_as(app: &App, chosen: Result<Option<PathBuf>, Error>) -> String {
    let (tx, rx) = mpsc::channel();
    app.view
        .save_picture(&app.view.marked(), move |_, name, then| {
            tx.send(name.to_string()).unwrap();
            chosen.map(|path| then(Ok(path)))
        });
    let name = OnceCell::new();
    app.until("the question", |_| {
        rx.try_recv().is_ok_and(|asked| name.set(asked).is_ok())
    });
    name.into_inner().unwrap()
}

#[test]
fn a_picture_is_saved_as_the_person_says() {
    let app = app();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.png");
    let name = save_as(&app, Ok(None));
    // The day depends on where the computer is.
    assert!(
        name.starts_with("2026-12-2") && name.ends_with(".png"),
        "{name}"
    );
    app.wait();
    assert_eq!(notice(&app), "");

    // The system has asked about this file.
    fs::write(&path, "old").unwrap();
    save_as(&app, Ok(Some(path.clone())));
    until_told(&app, SAVED);
    assert_eq!(fs::read(&path).unwrap(), BYTES);

    save_as(&app, Ok(Some(dir.path().join("gone").join("a.png"))));
    until_told(&app, "The picture was not saved");
    save_as(&app, Err(Error::Os("nobody was asked".into())));
    until_told(
        &app,
        "No file could be chosen for the picture: nobody was asked.",
    );
    save_as(&app, Ok(Some(path)));
    until_told(&app, SAVED);
}

#[test]
fn the_command_asks_the_system_for_the_file() {
    let app = app();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.png");
    app.fake.choose(Some(path.clone()));
    assert!(app.view.run_on("save-image", &app.view.marked()));
    until_told(&app, SAVED);
    assert_eq!(fs::read(&path).unwrap(), BYTES);
}

#[test]
fn the_person_is_asked_for_one_file_at_a_time() {
    let app = app();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.png");
    let (tx, rx) = mpsc::channel();
    for _ in 0..2 {
        let tx = tx.clone();
        app.view
            .save_picture(&app.view.marked(), move |_, _, then| {
                tx.send(then).unwrap();
                Ok(())
            });
    }
    app.wait();
    let then = rx.try_recv().unwrap();
    assert!(rx.try_recv().is_err());
    // It is the picture that was marked, also when the clip has gone.
    assert!(app.view.run("delete", false));
    let chosen = path.clone();
    thread::spawn(move || then(Ok(Some(chosen))))
        .join()
        .unwrap();
    until_told(&app, SAVED);
    assert_eq!(fs::read(&path).unwrap(), BYTES);
}

/// A picture on a drive that takes until something is sent.
fn save_slowly(app: &App, path: PathBuf) -> Sender<()> {
    let (go_on, waits) = mpsc::channel::<()>();
    let ui = thread::current().id();
    app.view.write_picture(move || -> Result<(), SaveError> {
        assert_ne!(thread::current().id(), ui);
        let _ = waits.recv();
        save(&path, &picture().formats, true)
    });
    go_on
}

#[test]
fn a_slow_drive_does_not_hold_up_the_window() {
    let app = app();
    let dir = tempfile::tempdir().unwrap();
    let go_on = save_slowly(&app, dir.path().join("a.png"));
    app.copy("copied meanwhile");
    app.until("the copy", |app| app.lines().len() == 2);
    drop(go_on);
    until_told(&app, SAVED);
}

#[test]
fn the_end_of_the_session_waits_for_a_picture_and_stops_the_reading() {
    let app = app();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.png");
    let (text, cancelled) = read_slowly(&app);
    let go_on = save_slowly(&app, path.clone());
    let later = thread::spawn(move || {
        thread::sleep(Duration::from_millis(300));
        drop((go_on, text));
    });
    app.view.finish();
    assert_eq!(fs::read(&path).unwrap(), BYTES);
    assert!(cancelled.recv().unwrap());
    later.join().unwrap();
}
