//! What keeps a copy out of the history, takes it from there again or hides it.

mod desk;

use desk::{App, HOTKEY, PATIENCE, capture, format, sheet, source};
use hoardling::cli::Command;
use hoardling::notice_queue::Cause;
use hoardling::screens::News;
use hoardling::settings::{Look, Settings};
use hoardling::startup::WATCH_NEW;
use hoardling::worker::Job;
use hoardling::{KeyList, Screen};
use hoardling_core::{ClipId, HotkeyTarget, Pin, Store};
use hoardling_sys::{Blocked, Event};
use i_slint_backend_testing::ElementQuery;
use slint::platform::Key;
use slint::{ComponentHandle, Model, SharedString};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;
use tempfile::TempDir;

/// The window on a history in a file with these clips, the last one on top.
fn app_on_file(texts: &[&str], settings: Settings) -> (App, TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    for text in texts {
        store.add(&capture(text)).unwrap();
    }
    let app = App::with(store, settings);
    show(&app);
    app.until("the rows", |app| app.lines().len() == texts.len());
    (app, dir, path)
}

/// Then a paste changes nothing in the history by itself.
fn in_place() -> Settings {
    Settings {
        paste_moves_up: false,
        ..sheet()
    }
}

fn show(app: &App) {
    if !app.view.is_open() {
        app.view.on_event(HOTKEY);
    }
    app.until("the list", |app| !app.window().get_loading());
}

fn notice(app: &App) -> String {
    app.window().get_notice().into()
}

/// Runs a command that says something in the window.
fn run(app: &App, id: &str) -> String {
    app.window().set_notice("".into());
    assert!(app.view.run(id, false), "{id}");
    app.until("a sentence", |app| !notice(app).is_empty());
    notice(app)
}

/// What the worker finds in the store.
fn ask<T: Send + 'static>(app: &App, look: impl FnOnce(&mut Store) -> T + Send + 'static) -> T {
    let (tell, told) = mpsc::channel();
    app.view.send(Job::With(Box::new(move |store| {
        let _ = tell.send(look(store));
        Box::new(|_| {})
    })));
    told.recv_timeout(PATIENCE).unwrap()
}

fn texts(app: &App) -> Vec<String> {
    let rows = ask(app, |store| store.recent(100, None).unwrap());
    rows.into_iter().map(|row| row.preview).collect()
}

fn first_id(app: &App) -> ClipId {
    ask(app, |store| store.recent(1, None).unwrap()[0].id)
}

fn pastes(app: &App) -> usize {
    let calls = app.fake.calls();
    calls.iter().filter(|call| **call == "paste").count()
}

fn paste(app: &App) {
    let before = pastes(app);
    app.press(Key::Return);
    app.until("the paste", |app| pastes(app) > before);
}

fn is_in(folder: &Path, text: &str) -> bool {
    let files = fs::read_dir(folder).unwrap();
    files.flatten().any(|file| {
        let data = fs::read(file.path()).unwrap_or_default();
        data.windows(text.len()).any(|part| part == text.as_bytes())
    })
}

#[test]
fn wiped_clip_is_not_in_the_file() {
    let (app, dir, _) = app_on_file(&["another clip", "correct horse"], Settings::default());
    let said = run(&app, "wipe-after-paste");
    assert_eq!(
        said,
        "The clip goes from the history for good once Hoardling has pasted it."
    );
    assert!(is_in(dir.path(), "correct horse"));
    paste(&app);
    app.until("the wipe", |app| texts(app) == ["another clip"]);
    app.until("an empty place", |_| !is_in(dir.path(), "correct horse"));
    // The person pastes it, and so it stays there.
    assert!(!app.fake.written().is_empty());
    // Nothing brings it back.
    assert!(ask(&app, |store| store.undo_delete().unwrap()).is_none());
}

#[test]
fn the_mark_is_taken_off_by_the_same_command() {
    let (app, ..) = app_on_file(&["one"], Settings::default());
    run(&app, "wipe-after-paste");
    let said = run(&app, "wipe-after-paste");
    assert_eq!(said, "The clip stays in the history after a paste.");
    paste(&app);
    app.wait();
    assert_eq!(texts(&app), ["one"]);
}

#[test]
fn only_copied_clip_is_not_wiped_yet() {
    let (app, ..) = app_on_file(&["one"], Settings::default());
    run(&app, "wipe-after-paste");
    app.fake.block(Blocked::NoTarget);
    app.press(Key::Return);
    app.until("the window is back", |app| app.view.is_open());
    let said = notice(&app);
    let stays = "yourself. The clip stays in the history until Hoardling has pasted it.";
    assert!(said.ends_with(stays), "{said}");
    app.wait();
    assert_eq!(texts(&app), ["one"]);
}

#[test]
fn a_kept_clip_is_wiped_too() {
    let (app, ..) = app_on_file(&["one"], Settings::default());
    let id = first_id(&app);
    ask(&app, move |store| store.set_keep(&[id], true).unwrap());
    run(&app, "wipe-after-paste");
    paste(&app);
    app.until("the wipe", |app| texts(app).is_empty());
}

/// Something happens to the marked clip after it was read for the paste and before it is pasted.
fn during_a_paste(happens: impl FnOnce(&mut Store, ClipId) + Send + 'static) -> App {
    let settings = Settings {
        paste_delay: 1000,
        ..Settings::default()
    };
    let (app, ..) = app_on_file(&["another", "one"], settings);
    let id = first_id(&app);
    run(&app, "wipe-after-paste");
    app.press(Key::Return);
    app.until("the clip on the clipboard", |app| writes(app) == 1);
    ask(&app, move |store| happens(store, id));
    assert_eq!(pastes(&app), 0);
    app.until("the paste", |app| pastes(app) == 1);
    app.wait();
    app
}

#[test]
fn a_clip_that_was_changed_since_is_not_wiped() {
    let app = during_a_paste(|store, id| {
        store.set_text(id, "one and more").unwrap();
    });
    assert!(texts(&app).contains(&"one and more".into()));
    let app = during_a_paste(|store, id| store.set_wipe_after_paste(&[id], false).unwrap());
    assert!(texts(&app).contains(&"one".into()));
}

#[test]
fn a_clip_that_was_deleted_since_can_be_brought_back() {
    let app = during_a_paste(|store, id| {
        store.delete(&[id]).unwrap();
    });
    assert_eq!(texts(&app), ["another"]);
    assert!(ask(&app, |store| store.undo_delete().unwrap()).is_some());
    assert!(texts(&app).contains(&"one".into()));
}

#[test]
fn a_wipe_waits_for_another_program_and_spares_a_newer_copy() {
    let (app, _dir, path) = app_on_file(&["one"], in_place());
    run(&app, "wipe-after-paste");
    let old = first_id(&app);
    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    paste(&app);
    app.wait();
    app.copy("one");
    app.wait();
    other.execute_batch("COMMIT").unwrap();
    drop(other);
    app.until("the newer copy", |app| {
        texts(app) == ["one"] && first_id(app) != old
    });
    let marked = ask(&app, |store| {
        let id = store.recent(1, None).unwrap()[0].id;
        store.details(id).unwrap().unwrap().wipe_after_paste
    });
    assert!(!marked);
}

#[test]
fn a_backup_waits_until_a_pasted_clip_is_wiped() {
    let (app, _dir, path) = app_on_file(&["one"], in_place());
    run(&app, "wipe-after-paste");
    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    paste(&app);
    app.wait();
    let (tell, told) = mpsc::channel();
    let count = Job::Read(Box::new(move |store| {
        tell.send(store.map(|store| store.clips().unwrap()))
            .unwrap();
        Box::new(|_| {})
    }));
    app.view.send(Job::Settled(Box::new(count)));
    assert!(told.recv_timeout(Duration::from_millis(500)).is_err());
    other.execute_batch("COMMIT").unwrap();
    assert_eq!(told.recv_timeout(PATIENCE), Ok(Some(0)));
}

#[test]
fn a_clip_pasted_right_before_the_end_is_wiped() {
    let (app, _dir, path) = app_on_file(&["one"], in_place());
    run(&app, "wipe-after-paste");
    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    paste(&app);
    let freed = thread::spawn(move || {
        thread::sleep(Duration::from_millis(500));
        other.execute_batch("COMMIT").unwrap();
    });
    app.view.finish();
    freed.join().unwrap();
    let store = Store::open(&path).unwrap().store;
    assert!(store.recent(1, None).unwrap().is_empty());
}

const SECOND: Duration = Duration::from_secs(1);
const MOMENT: Duration = Duration::from_millis(100);

fn emptying() -> Settings {
    Settings {
        clear_clipboard_after: Some(1),
        ..Settings::default()
    }
}

/// For the clock and for the timers, which run on a time of their own in tests.
fn let_pass(app: &App, time: Duration) {
    thread::sleep(time);
    i_slint_backend_testing::mock_elapsed_time(time);
    app.wait();
}

fn writes(app: &App) -> usize {
    let calls = app.fake.calls();
    calls.iter().filter(|call| **call == "write").count()
}

/// Whether nothing is there any more, because we have emptied it.
fn is_emptied(app: &App) -> bool {
    writes(app) > 0 && app.fake.written().is_empty()
}

#[test]
fn the_clipboard_is_emptied_after_its_time() {
    let app = App::with(Store::in_memory().unwrap(), emptying());
    app.copy("one");
    app.wait();
    assert_eq!(writes(&app), 0);
    let_pass(&app, SECOND);
    assert!(is_emptied(&app));
    assert_eq!(texts(&app), ["one"]);
    // The system tells of that too, and nothing is there to be emptied then.
    app.view.on_event(Event::ClipboardChanged);
    app.wait();
    let_pass(&app, SECOND + MOMENT);
    assert_eq!(writes(&app), 1);
}

#[test]
fn a_copy_that_is_not_recorded_is_emptied_too() {
    let mut settings = emptying();
    settings.skip_apps = vec!["Vault".into()];
    type Copies = fn(&App);
    let ways: [Copies; 2] = [
        |app| app.fake.copy(capture("secret"), vec![source("Vault")]),
        |app| app.fake.mark_private(vec![source("Vault")]),
    ];
    for copies in ways {
        let app = App::with(Store::in_memory().unwrap(), settings.clone());
        copies(&app);
        app.view.on_event(Event::ClipboardChanged);
        app.wait();
        let_pass(&app, SECOND);
        assert!(is_emptied(&app));
        assert!(texts(&app).is_empty());
    }
}

#[test]
fn a_paste_is_emptied_too() {
    let (app, ..) = app_on_file(&["one"], emptying());
    paste(&app);
    app.wait();
    assert!(!is_emptied(&app));
    let_pass(&app, SECOND);
    assert!(is_emptied(&app));
}

#[test]
fn newer_clipboard_is_left_alone() {
    let app = App::with(Store::in_memory().unwrap(), emptying());
    app.copy("one");
    app.wait();
    // Nobody has told us of this one yet.
    app.fake.copy(capture("two"), vec![source("notepad.exe")]);
    let_pass(&app, SECOND);
    assert_eq!(writes(&app), 0);
    app.view.on_event(Event::ClipboardChanged);
    app.wait();
    let_pass(&app, SECOND);
    assert!(is_emptied(&app));
}

#[test]
fn nothing_is_emptied_during_a_pause() {
    for something_else in [false, true] {
        let app = App::with(Store::in_memory().unwrap(), emptying());
        app.copy("one");
        app.wait();
        app.view.pause(true);
        let_pass(&app, SECOND);
        assert_eq!(writes(&app), 0);
        if something_else {
            app.fake.copy(capture("two"), vec![source("notepad.exe")]);
        }
        app.resume();
        let_pass(&app, MOMENT);
        assert_eq!(is_emptied(&app), !something_else);
    }
}

#[test]
fn without_the_setting_the_clipboard_is_left_alone() {
    let app = App::with(Store::in_memory().unwrap(), emptying());
    app.copy("one");
    app.wait();
    app.view.change_settings(Settings::default());
    let_pass(&app, SECOND + MOMENT);
    app.copy("two");
    let_pass(&app, SECOND + MOMENT);
    assert_eq!(writes(&app), 0);
}

#[test]
fn wipe_happens_after_sleep() {
    let app = App::with(Store::in_memory().unwrap(), emptying());
    app.copy("one");
    app.wait();
    // The timers stand still meanwhile.
    thread::sleep(SECOND);
    app.view.on_woke();
    app.until("the clearing", is_emptied);
}

const SKIPS: &str = "The next copy is left out, if it comes within a minute.";

#[test]
fn skip_next_is_told_in_the_window_and_on_the_tray() {
    let app = App::open_with(&["one"]);
    assert_eq!(run(&app, "skip-next"), SKIPS);
    assert!(app.fake.calls().ends_with(&["skip"]));
    // It goes on while the person looks for something.
    app.press('o');
    assert_eq!(notice(&app), SKIPS);
    app.view.close();
    show(&app);
    assert_eq!(notice(&app), SKIPS);

    app.copy("secret");
    app.until("the end of it", |app| notice(app) != SKIPS);
    assert_eq!(notice(&app), "The last copy was left out, as you asked.");
    assert_eq!(app.calls("skip").last(), Some(&"stop skipping"));
    // Until then it could be the same copy once more.
    thread::sleep(Duration::from_millis(600));
    app.copy("two");
    app.until("the next copy", |app| app.lines() == ["two", "one"]);
}

#[test]
fn a_pause_ends_a_skip_and_refuses_the_next() {
    let app = App::open_with(&["one"]);
    run(&app, "skip-next");
    app.view.pause(true);
    assert_ne!(notice(&app), SKIPS);
    assert_eq!(app.calls("skip"), ["stop skipping", "pause"]);
    let said = run(&app, "skip-next");
    assert!(said.starts_with("Nothing is recorded during a pause"));
    app.resume();
    app.copy("two");
    app.until("the copy", |app| app.lines() == ["two", "one"]);
}

fn cleared_at_the_end() -> Settings {
    Settings {
        clear_on_quit: true,
        ..Settings::default()
    }
}

fn stored(path: &Path) -> Vec<String> {
    let store = Store::open(path).unwrap().store;
    let rows = store.recent(100, None).unwrap();
    rows.into_iter().map(|row| row.preview).collect()
}

#[test]
fn the_history_is_cleared_at_the_end() {
    let texts = [
        "just a clip",
        "thrown away",
        "kept",
        "pinned",
        "grouped",
        "with a key",
    ];
    let (app, dir, path) = app_on_file(&texts, cleared_at_the_end());
    ask(&app, |store| {
        let rows = store.recent(6, None).unwrap();
        let ids: Vec<ClipId> = rows.iter().map(|row| row.id).collect();
        let [key, grouped, pinned, kept, deleted, _] = ids[..] else {
            panic!("not all of them are there");
        };
        store.set_keep(&[kept], true).unwrap();
        store.set_pin(&[pinned], Some(Pin::Top)).unwrap();
        let group = store.add_group(None, "Work").unwrap();
        store.set_group(&[grouped], Some(group)).unwrap();
        let key = HotkeyTarget::Clip(key);
        store.set_hotkey(key, Some("Ctrl+Alt+K")).unwrap();
        store.delete(&[deleted]).unwrap();
    });
    app.copy("copied last");
    app.view.finish();
    for gone in ["just a clip", "thrown away", "copied last"] {
        assert!(!is_in(dir.path(), gone), "{gone}");
    }
    let mut left = stored(&path);
    left.sort();
    assert_eq!(left, ["grouped", "kept", "pinned", "with a key"]);
}

/// Handles everything until the history is closed.
fn ended(app: &App, path: &Path) {
    app.until("the end", |app| !app.view.is_open());
    app.until("the closed history", |_| {
        let wal = path.with_extension("db-wal");
        !wal.exists()
    });
}

#[test]
fn quitting_clears_the_history_and_making_way_for_another_copy_does_not() {
    type End = fn(&App);
    let ways: [(&str, End, bool); 5] = [
        ("quit", |app| app.view.quit(), true),
        ("hoardling quit", |app| drop(app.obey(Command::Quit)), true),
        (
            "an installer",
            |app| drop(app.obey(Command::QuitForUpdate)),
            false,
        ),
        (
            "an installer through the system",
            |app| app.view.make_way_at_once(),
            false,
        ),
        ("another copy", |app| app.view.make_way(), false),
    ];
    for (what, end, clears) in ways {
        let (app, _dir, path) = app_on_file(&["one"], cleared_at_the_end());
        end(&app);
        if what == "an installer through the system" {
            app.view.close();
        }
        ended(&app, &path);
        assert_eq!(stored(&path).is_empty(), clears, "{what}");
    }
}

#[test]
fn a_restart_as_administrator_keeps_the_history() {
    // The runners of GitHub have these rights already.
    #[cfg(windows)]
    if hoardling_sys::windows::elevate::is_elevated() {
        return;
    }
    let (app, _dir, path) = app_on_file(&["one"], cleared_at_the_end());
    app.fake.offer_rights(true);
    let settings = Settings {
        elevated_mode: true,
        ..app.view.settings()
    };
    assert!(app.view.change_settings(settings));
    app.until("the question", |app| {
        app.fake.calls().contains(&"start_elevated")
    });
    i_slint_backend_testing::mock_elapsed_time(WATCH_NEW);
    ended(&app, &path);
    assert_eq!(stored(&path), ["one"]);
}

#[test]
fn a_history_that_is_not_open_at_the_end_is_left_alone() {
    let (app, _dir, path) = app_on_file(&["one"], cleared_at_the_end());
    app.view
        .send(Job::Reopen(Box::new(|| (None, Box::new(|_| {})))));
    app.view.finish();
    assert_eq!(stored(&path), ["one"]);
}

#[test]
fn without_the_setting_the_history_stays() {
    let (app, _dir, path) = app_on_file(&["one"], Settings::default());
    app.view.finish();
    assert_eq!(stored(&path), ["one"]);
}

fn hidden() -> Settings {
    Settings {
        hide_text: true,
        ..sheet()
    }
}

/// Every word that a screen reader can get from the window.
fn spoken(app: &App) -> String {
    let all = ElementQuery::from_root(&app.window()).match_predicate(|_| true);
    let mut words: Vec<SharedString> = Vec::new();
    for element in all.find_all() {
        words.extend(element.accessible_label());
        words.extend(element.accessible_description());
        words.extend(element.accessible_value());
        words.extend(element.accessible_placeholder_text());
    }
    words.join("\n")
}

fn previewed(app: &App) -> String {
    app.window().get_preview().text.into()
}

#[test]
fn hidden_text_reaches_no_screen_reader() {
    let clips = ["correct horse battery", "tulip fields"];
    let (app, ..) = app_on_file(&clips, hidden());
    let id = first_id(&app);
    ask(&app, move |store| {
        store.set_title(id, Some("Garden")).unwrap();
    });
    app.view.close();
    show(&app);
    let is_hidden = |app: &App| {
        app.until("the hidden rows", |app| app.lines() == ["Garden", "corr…"]);
        for (row, shown) in [(0, "Garden"), (1, "corr…")] {
            app.select(row);
            app.until("the preview", |app| previewed(app) == shown);
            let spoken = spoken(app);
            assert!(spoken.contains(shown));
            assert!(!spoken.contains("horse") && !spoken.contains("tulip"));
        }
    };
    is_hidden(&app);

    let said = run(&app, "hide-text");
    assert_eq!(said, "The text of the clips is shown again.");
    app.until("the rows", |app| app.lines() == ["tulip fields", clips[0]]);
    app.until("the preview", |app| previewed(app) == clips[0]);
    let all = spoken(&app);
    assert!(all.contains(clips[0]) && all.contains(clips[1]));

    // The old text does not wait for the new rows.
    assert!(app.view.run("hide-text", false));
    assert!(app.lines().is_empty() && previewed(&app).is_empty());
    assert_eq!(notice(&app), "The text of the clips is hidden now.");
    is_hidden(&app);
}

#[test]
fn text_is_hidden_when_the_settings_screen_is_left() {
    let (app, ..) = app_on_file(&["correct horse battery"], sheet());
    let rule = "A copy was left out by the rule \"secret\".";
    app.view.tell(Cause::CopyLeftOut, rule);
    assert_eq!(notice(&app), rule);
    app.view.change_settings(hidden());
    assert_eq!(notice(&app), "");
    app.view.change_settings(sheet());
    app.view.go(Screen::Settings, "");
    app.until("the settings", |app| app.view.shown() == Screen::Settings);
    app.view.change_settings(hidden());
    assert!(app.lines().is_empty());
    app.view.go(Screen::Clips, "");
    app.until("the hidden row", |app| app.lines() == ["corr…"]);
}

/// A picture without a single clear point.
fn picture() -> Vec<u8> {
    let mut file = Vec::new();
    let mut encoder = png::Encoder::new(&mut file, 40, 30);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[200; 40 * 30 * 3]).unwrap();
    writer.finish().unwrap();
    file
}

#[test]
fn no_look_shows_hidden_text_or_pictures() {
    let secrets = ["horse", "tulip", "secret", "bank", "ff8800"];
    for look in Look::ALL {
        let mut store = Store::in_memory().unwrap();
        for text in [
            "correct horse battery\nthe secret second line",
            "https://bank.example/tulip",
            "#ff8800",
        ] {
            store.add(&capture(text)).unwrap();
        }
        let files = "file:///home/tulips.txt\r\nfile:///home/horses.txt";
        for (name, data) in [
            ("text/uri-list", files.as_bytes().to_vec()),
            ("image/png", picture()),
        ] {
            let mut clip = capture("");
            clip.formats = vec![format(name, "")];
            clip.formats[0].data = data;
            store.add(&clip).unwrap();
        }
        let settings = Settings {
            look,
            paper_slips: true,
            ..hidden()
        };
        let app = App::with(store, settings.clone());
        show(&app);
        let check = |app: &App, hides: bool| {
            app.until("the rows", |app| app.lines().len() == 5);
            let mut has_picture = false;
            let mut words = String::new();
            for at in 0..5 {
                app.select(at);
                app.wait();
                let rows = app.window().get_rows();
                for row in rows.iter() {
                    let line = [&row.line, &row.second, &row.host].map(SharedString::as_str);
                    words += &line.join("\n");
                    words += &row.files.iter().collect::<Vec<_>>().join("\n");
                    let points = row.thumbnail.to_rgba8();
                    has_picture |= points.is_some_and(|all| all.as_bytes().iter().any(|b| *b > 0));
                    has_picture |= row.colour.alpha() > 0;
                }
                let preview = app.window().get_preview();
                has_picture |= preview.image.size().width > 0;
                words += &preview.text;
                words += &spoken(app);
            }
            let seen = secrets.iter().filter(|secret| words.contains(**secret));
            assert_eq!(seen.count() > 0, !hides, "{look:?}: {words}");
            assert_eq!(has_picture, !hides, "{look:?}");
        };
        check(&app, true);
        // A search tells nothing of it either.
        app.type_text("second");
        app.until("the match", |app| app.lines() == ["corr…"]);
        let words = spoken(&app);
        assert!(secrets.iter().all(|secret| !words.contains(secret)));
        app.press(Key::Escape);
        let shown = Settings {
            hide_text: false,
            ..settings
        };
        app.view.change_settings(shown);
        check(&app, false);
    }
}

#[test]
fn a_clip_with_a_hotkey_is_named_without_its_text() {
    let (app, ..) = app_on_file(&["correct horse battery"], hidden());
    let id = first_id(&app);
    ask(&app, move |store| {
        let key = HotkeyTarget::Clip(id);
        store.set_hotkey(key, Some("Ctrl+Alt+K")).unwrap();
    });
    app.view.go(Screen::Keys, "");
    app.view.follow(News::Clips);
    let is_named = |app: &App, name: &str| {
        let window = app.window();
        let rows = window.global::<KeyList>().get_rows();
        rows.iter().any(|row| row.help.label.contains(name))
    };
    app.until("its name", |app| is_named(app, "corr…"));
    assert!(!is_named(&app, "correct horse battery"));
    app.view.change_settings(sheet());
    app.until("its text", |app| is_named(app, "correct horse battery"));
    app.view.change_settings(hidden());
    assert!(!is_named(&app, "correct horse battery"));
    app.until("its name", |app| is_named(app, "corr…"));
}
