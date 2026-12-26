//! Import, export and backups, from the click to the file and back.

mod desk;

use desk::*;
use hoardling::backups;
use hoardling::data_folder::HISTORY;
use hoardling::notice_queue::Cause;
use hoardling::settings::{Every, ScheduledBackup, Settings};
use hoardling::transfer_view::{Failure, Form};
use hoardling::transfer_work::{self as work, Export, Exported, Stopped};
use hoardling::worker::Job;
use hoardling::{Screen, Transfer, TransferAction, TransferPage};
use hoardling_core::{ClipId, Format, Store};
use rusqlite::{Connection, params};
use slint::{ComponentHandle, Model};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// The window with these clips in a history on the disk, which is the only kind that can be closed.
fn app_on(texts: &[&str], settings: Settings) -> App {
    let app = App::with(Store::in_memory().unwrap(), settings);
    let path = app.dir.path().join(HISTORY);
    let clips: Vec<_> = texts.iter().map(|text| capture(text)).collect();
    app.view.send(Job::Reopen(Box::new(move || {
        let mut store = Store::open(&path).unwrap().store;
        for clip in &clips {
            store.add(clip).unwrap();
        }
        (Some(store), Box::new(|_| {}))
    })));
    app.view.on_event(HOTKEY);
    app.until("the clips", |app| app.lines().len() == texts.len());
    app.view.go(Screen::Transfer, "");
    app.until("the screen", |app| app.view.shown() == Screen::Transfer);
    app
}

fn with<T>(app: &App, f: impl FnOnce(Transfer<'_>) -> T) -> T {
    f(app.window().global::<Transfer>())
}

fn arrive(app: &App, page: TransferPage) {
    app.until(&format!("{page:?}"), |app| {
        with(app, |data| data.get_page()) == page
    });
}

fn begin(app: &App, action: TransferAction) {
    with(app, |data| data.invoke_open(action));
}

fn said(app: &App) -> Vec<String> {
    with(app, |data| {
        data.get_lines().iter().map(String::from).collect()
    })
}

/// What the work says at its end.
fn outcome(app: &App) -> Vec<String> {
    arrive(app, TransferPage::Message);
    said(app)
}

/// Goes through all of the work, as if the person had picked this file.
fn import(app: &App, file: &Path) -> Vec<String> {
    app.fake.choose(Some(file.to_path_buf()));
    begin(app, TransferAction::ImportFile);
    arrive(app, TransferPage::Ask);
    with(app, |data| data.invoke_yes());
    outcome(app)
}

fn clips(app: &App) -> Vec<String> {
    app.view.go(Screen::Clips, "");
    app.until("the clips", |app| {
        app.view.shown() == Screen::Clips && !app.window().get_loading()
    });
    app.wait();
    app.lines()
}

/// A database as Ditto writes it. A clip without text has nothing stored.
fn ditto(folder: &Path, texts: &[Option<&str>]) -> PathBuf {
    let path = folder.join("Ditto.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE Main(lID INTEGER PRIMARY KEY AUTOINCREMENT, lDate INTEGER, mText TEXT,
            lDontAutoDelete INTEGER, bIsGroup INTEGER, lParentID INTEGER, QuickPasteText TEXT);
         CREATE TABLE Data(lID INTEGER PRIMARY KEY AUTOINCREMENT, lParentID INTEGER,
            strClipBoardFormat TEXT, ooData BLOB);",
    )
    .unwrap();
    db.execute_batch("BEGIN").unwrap();
    for text in texts {
        db.execute(
            "INSERT INTO Main(lDate, mText, lDontAutoDelete, bIsGroup, lParentID)
             VALUES (1700000000, ?1, 0, 0, -1)",
            [text.unwrap_or("nothing")],
        )
        .unwrap();
        let clip = db.last_insert_rowid();
        if let Some(text) = text {
            let wide: Vec<u8> = text
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
            let insert =
                "INSERT INTO Data(lParentID, strClipBoardFormat, ooData) VALUES (?1, ?2, ?3)";
            db.execute(insert, params![clip, "CF_UNICODETEXT", wide])
                .unwrap();
        }
    }
    db.execute_batch("COMMIT").unwrap();
    path
}

#[test]
fn import_shows_counts_and_reasons() {
    let app = app_on(&["mine"], Settings::default());
    let folder = tempfile::tempdir().unwrap();
    let path = ditto(
        folder.path(),
        &[Some("one"), Some("two"), Some("mine"), None],
    );
    app.fake.choose(Some(path));
    begin(&app, TransferAction::ImportDitto);
    arrive(&app, TransferPage::Ask);
    assert_eq!(said(&app)[0], "4 clips were found.");
    with(&app, |data| data.invoke_yes());
    let lines = outcome(&app);
    assert!(lines[0].starts_with("Added 2 clips."), "{lines:?}");
    assert!(lines[0].contains("Merged"), "{lines:?}");
    assert!(lines[1].contains("nothing stored: 1"), "{lines:?}");
    let clips = clips(&app);
    assert_eq!(clips.len(), 3, "{clips:?}");
}

#[test]
fn a_damaged_history_from_before_does_not_stop_an_import() {
    let app = app_on(&["mine"], Settings::default());
    let path = app.dir.path().join(HISTORY);
    app.view.send(Job::Reopen(Box::new(move || {
        let old = format!("{HISTORY}.damaged-1700000000000");
        fs::write(path.with_file_name(&old), "damaged").unwrap();
        let db = Connection::open(&path).unwrap();
        let note = "INSERT INTO meta(key, value) VALUES ('recovered', ?1)";
        db.execute(note, [old]).unwrap();
        drop(db);
        let opened = Store::open(&path).unwrap();
        assert!(opened.recovered_from.is_some());
        (Some(opened.store), Box::new(|_| {}))
    })));
    let folder = tempfile::tempdir().unwrap();
    let lines = import(&app, &ditto(folder.path(), &[Some("one")]));
    assert!(lines[0].starts_with("Added 1 clip."), "{lines:?}");
    assert_eq!(clips(&app).len(), 2);
}

#[test]
fn cancel_leaves_the_history_alone() {
    let app = app_on(&["mine"], Settings::default());
    let folder = tempfile::tempdir().unwrap();
    app.fake
        .choose(Some(ditto(folder.path(), &[Some("one"), Some("two")])));
    begin(&app, TransferAction::ImportDitto);
    arrive(&app, TransferPage::Ask);
    with(&app, |data| data.invoke_yes());
    with(&app, |data| data.invoke_cancel());
    assert!(with(&app, |data| data.get_stopping()));
    let lines = outcome(&app);
    assert_eq!(
        lines,
        ["The import was cancelled. Your history is as it was."]
    );
    assert_eq!(clips(&app), ["mine"]);
}

/// What is left of a kept clip, a long import and a copy that was made during it.
fn after_an_end_during_an_import(clear_on_quit: bool, end: fn(&App)) -> Vec<String> {
    let settings = Settings {
        clear_on_quit,
        ..Settings::default()
    };
    let app = app_on(&["mine"], settings);
    app.view.send(Job::With(Box::new(|store| {
        let id = store.recent(1, None).unwrap()[0].id;
        store.set_keep(&[id], true).unwrap();
        Box::new(|_| {})
    })));
    let folder = tempfile::tempdir().unwrap();
    let texts: Vec<String> = (0..20_000).map(|n| format!("clip {n}")).collect();
    let texts: Vec<_> = texts.iter().map(|text| Some(text.as_str())).collect();
    app.fake.choose(Some(ditto(folder.path(), &texts)));
    begin(&app, TransferAction::ImportDitto);
    arrive(&app, TransferPage::Ask);
    with(&app, |data| data.invoke_yes());
    app.until("the import", |app| {
        with(app, |data| data.get_progress()) >= 0.0
    });
    app.copy("new");
    end(&app);
    stored(&app)
}

/// Once the app has ended.
fn stored(app: &App) -> Vec<String> {
    let store = Store::open(&app.dir.path().join(HISTORY)).unwrap().store;
    let rows = store.recent(10, None).unwrap();
    rows.into_iter().map(|row| row.preview).collect()
}

#[test]
fn the_end_of_hoardling_stops_an_import_and_saves_what_was_copied_meanwhile() {
    let left = after_an_end_during_an_import(false, |app| app.view.finish());
    assert_eq!(left, ["new", "mine"]);
}

#[test]
fn quitting_during_an_import_clears_the_history_if_the_person_wants_that() {
    let quit = |app: &App| {
        app.view.quit();
        // Waits for the end, which the event loop does otherwise.
        app.view.make_way_at_once();
    };
    for clears in [false, true] {
        let left = after_an_end_during_an_import(clears, quit);
        let expected: &[&str] = if clears { &["mine"] } else { &["new", "mine"] };
        assert_eq!(left, expected);
    }
    // The next copy of Hoardling goes on with all of it.
    let left = after_an_end_during_an_import(true, |app| app.view.make_way_at_once());
    assert_eq!(left, ["new", "mine"]);
}

#[test]
fn clearing_at_the_end_takes_imported_clips_and_leaves_backups() {
    let settings = Settings {
        clear_on_quit: true,
        ..Settings::default()
    };
    let app = app_on(&["mine"], settings);
    let folder = tempfile::tempdir().unwrap();
    import(&app, &ditto(folder.path(), &[Some("one"), Some("two")]));
    with(&app, |data| data.invoke_back());
    let backup = folder.path().join("mine.db");
    app.fake.choose(Some(backup.clone()));
    begin(&app, TransferAction::BackupNow);
    assert_eq!(outcome(&app), ["The backup was made."]);
    app.view.finish();
    assert!(stored(&app).is_empty());
    let kept = Store::open(&backup).unwrap().store;
    assert_eq!(kept.clips().unwrap(), 3);
}

#[test]
fn files_that_cannot_be_imported_are_explained() {
    let app = app_on(&["mine"], Settings::default());
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("file");
    let own = app.dir.path().join(HISTORY);
    let noise: Vec<u8> = (0..=255).cycle().take(8192).collect();
    let cases = [
        (
            TransferAction::ImportDitto,
            noise.clone(),
            "Ditto database is encrypted",
        ),
        (TransferAction::ImportFile, noise, "looks encrypted"),
        (
            TransferAction::ImportFile,
            b"hello".to_vec(),
            "cannot import this file",
        ),
    ];
    for (action, bytes, words) in cases {
        fs::write(&file, bytes).unwrap();
        app.fake.choose(Some(file.clone()));
        begin(&app, action);
        let lines = outcome(&app);
        assert!(lines[0].contains(words), "{lines:?}");
        with(&app, |data| data.invoke_back());
        arrive(&app, TransferPage::Home);
    }
    app.fake.choose(Some(own));
    begin(&app, TransferAction::ImportFile);
    let lines = outcome(&app);
    assert!(lines[0].contains("the history you have open"), "{lines:?}");
}

#[test]
fn what_was_exported_can_be_imported() {
    let app = app_on(&["one", "two"], Settings::default());
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("clips.hoard");
    app.fake.choose(Some(file.clone()));
    begin(&app, TransferAction::ExportFile);
    arrive(&app, TransferPage::Export);
    assert!(said(&app).iter().any(|line| line.contains("not encrypted")));
    with(&app, |data| data.invoke_write());
    assert_eq!(outcome(&app), ["Exported 2 clips."]);
    let names = fs::read_dir(folder.path()).unwrap().count();
    assert_eq!(names, 1, "no other file stays");
    with(&app, |data| data.invoke_back());

    let other = app_on(&["two"], Settings::default());
    let lines = import(&other, &file);
    assert!(
        lines[0].starts_with("Added 1 clip. Merged 1 clip"),
        "{lines:?}"
    );
}

#[test]
fn a_result_is_told_also_after_the_window_was_closed() {
    let app = app_on(&["mine"], Settings::default());
    let folder = tempfile::tempdir().unwrap();
    app.fake.choose(Some(ditto(folder.path(), &[Some("one")])));
    begin(&app, TransferAction::ImportDitto);
    arrive(&app, TransferPage::Ask);
    with(&app, |data| data.invoke_yes());
    app.view.close();
    // The work waits for more than a second.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(4);
    app.until("the end of the work", |_| std::time::Instant::now() > end);
    app.view.on_event(HOTKEY);
    app.until("the clips", |app| app.lines().len() == 2);
    let notice = app.window().get_notice();
    assert!(notice.contains("Added 1 clip."), "{notice}");
}

#[test]
fn restore_keeps_the_present_history() {
    let app = app_on(&["old"], Settings::default());
    let folder = tempfile::tempdir().unwrap();
    let backup = folder.path().join("mine.db");
    app.fake.choose(Some(backup.clone()));
    begin(&app, TransferAction::BackupNow);
    assert_eq!(outcome(&app), ["The backup was made."]);
    with(&app, |data| data.invoke_back());
    app.copy("new");

    begin(&app, TransferAction::Restore);
    arrive(&app, TransferPage::Restore);
    app.until("the folder was looked at", |app| {
        with(app, |data| data.get_why()).contains("No backups were found")
    });
    with(&app, |data| data.invoke_other_file());
    arrive(&app, TransferPage::Confirm);
    let lines = said(&app);
    assert!(lines[0].contains("mine.db"), "{lines:?}");
    assert!(lines[1].contains("2 clips"), "{lines:?}");
    let asked = with(&app, |data| data.get_asked());
    // Only the backup that the question is about.
    with(&app, |data| {
        data.invoke_restore("another".into(), "".into())
    });
    assert!(!with(&app, |data| data.get_restoring()));
    with(&app, |data| data.invoke_restore(asked, "".into()));
    assert!(with(&app, |data| data.get_restoring()));
    let lines = outcome(&app);
    assert!(
        lines[0].starts_with("The history was restored."),
        "{lines:?}"
    );
    assert_eq!(clips(&app), ["old"]);

    let kept = kept(app.dir.path());
    assert!(lines[0].contains(kept.file_name().unwrap().to_str().unwrap()));
    let kept = Store::open(&kept).unwrap().store;
    assert_eq!(kept.clips().unwrap(), 2);
}

fn kept(dir: &Path) -> PathBuf {
    let files = fs::read_dir(dir).unwrap().map(|file| file.unwrap().path());
    let mut kept = files.filter(|path| {
        let name = path.file_name().unwrap().to_string_lossy();
        name.contains(".kept-") && !name.ends_with("-wal") && !name.ends_with("-shm")
    });
    kept.next().expect("the history from before")
}

fn weekly(folder: &Path) -> Settings {
    Settings {
        scheduled_backup: ScheduledBackup {
            every: Every::Week,
            folder: folder.to_str().unwrap().into(),
            keep: 5,
        },
        ..Settings::default()
    }
}

fn names(folder: &TempDir) -> Vec<String> {
    let files = fs::read_dir(folder.path()).unwrap();
    files
        .map(|file| file.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn a_regular_backup_is_made_once_and_without_a_private_copy() {
    let folder = tempfile::tempdir().unwrap();
    let app = app_on(&["one"], weekly(folder.path()));
    app.copy("secret");
    backups::look(&app.view);
    app.mark("notepad.exe");
    let last = |app: &App| app.view.backups.state.borrow().last.flatten();
    app.until("the backup", |app| last(app).is_some());
    assert_eq!(last(&app).unwrap().1, 1);
    let made = names(&folder);
    assert_eq!(made.len(), 1, "{made:?}");
    assert!(with(&app, |data| data.get_last_short()).starts_with("Last:"));
    backups::look(&app.view);
    app.wait();
    app.wait();
    assert_eq!(names(&folder), made);
}

#[test]
fn a_regular_backup_waits_for_what_was_deleted() {
    let folder = tempfile::tempdir().unwrap();
    let app = app_on(&["one", "two"], weekly(folder.path()));
    app.view.send(Job::Delete(vec![ClipId(1)]));
    backups::look(&app.view);
    app.wait();
    app.wait();
    assert_eq!(names(&folder), [""; 0]);
    assert_eq!(app.view.backups.state.borrow().trouble, None);
}

#[test]
fn a_missing_folder_is_reported_once() {
    let folder = tempfile::tempdir().unwrap();
    let app = app_on(&["one"], weekly(&folder.path().join("away")));
    let missing = "The backup folder was not found";
    backups::look(&app.view);
    app.until("the notice", |app| {
        app.window().get_notice().contains(missing)
    });
    assert!(with(&app, |data| data.get_problem()).contains(missing));
    app.view.end_notice(Cause::Backup);
    backups::look(&app.view);
    app.wait();
    app.wait();
    assert!(!app.window().get_notice().contains(missing));
    assert!(with(&app, |data| data.get_problem()).contains(missing));
}

#[test]
fn a_new_folder_begins_at_once_and_fewer_backups_are_asked_about() {
    let folder = tempfile::tempdir().unwrap();
    let app = app_on(&["one"], Settings::default());
    begin(&app, TransferAction::Regular);
    arrive(&app, TransferPage::Regular);
    app.fake.choose(Some(folder.path().to_path_buf()));
    with(&app, |data| data.invoke_choose_folder());
    app.until("the folder", |app| {
        with(app, |data| data.get_folder()) == folder.path().to_str().unwrap()
    });
    assert_eq!(names(&folder), [""; 0], "it is still off");
    with(&app, |data| data.invoke_set_every(1));
    app.until("the backup", |_| names(&folder).len() == 1);
    app.until("the end of it", |app| {
        with(app, |data| data.get_last()).contains("with 1 clip")
    });
    // With one backup nothing goes.
    with(&app, |data| data.invoke_set_keep(3));
    app.until("the number", |app| {
        app.view.settings().scheduled_backup.keep == 3
    });
    assert_eq!(with(&app, |data| data.get_page()), TransferPage::Regular);
}

#[test]
fn the_mark_comes_back_to_the_backup_that_was_asked_about() {
    let folder = tempfile::tempdir().unwrap();
    let app = app_on(&["one"], weekly(folder.path()));
    for seconds in [1_700_000_000, 1_700_000_001, 1_600_000_000] {
        let name = format!("hoardling-backup-abc-000001-{seconds}.db");
        fs::write(folder.path().join(name), []).unwrap();
    }
    app.view.send(Job::With(Box::new({
        let folder = folder.path().to_path_buf();
        move |store| {
            for file in fs::read_dir(folder).unwrap() {
                store.backup(&file.unwrap().path()).unwrap();
            }
            Box::new(|_| {})
        }
    })));
    let is_written = |name: &String| fs::metadata(folder.path().join(name)).unwrap().len() > 0;
    app.until("the files", |_| names(&folder).iter().all(is_written));
    app.wait();
    begin(&app, TransferAction::Restore);
    let rows = |app: &App| with(app, |data| data.get_backups().iter().collect::<Vec<_>>());
    app.until("the backups", |app| rows(app).len() == 3);
    let found = rows(&app);
    assert!(found.iter().all(|row| row.opens), "{found:?}");
    // The first two were made in the same minute.
    let has_file: Vec<bool> = found.iter().map(|row| !row.file.is_empty()).collect();
    assert_eq!(has_file, [true, true, false]);
    let second = found[1].id.clone();
    with(&app, |data| {
        data.set_marked(second.clone());
        data.invoke_ask_restore(second.clone());
    });
    arrive(&app, TransferPage::Confirm);
    with(&app, |data| data.invoke_back());
    app.until("the list again", |app| rows(app).len() == 3);
    assert_eq!(with(&app, |data| data.get_marked()), second);
    assert_eq!(with(&app, |data| data.invoke_backup_place(second)), 1);
}

fn history(dir: &Path) -> Store {
    let mut store = Store::open(&dir.join(HISTORY)).unwrap().store;
    for text in ["one", "two"] {
        store.add(&capture(text)).unwrap();
    }
    let mut image = capture("");
    image.formats = vec![Format {
        name: "image/png".into(),
        data: b"not looked at".to_vec(),
    }];
    store.add(&image).unwrap();
    store
}

fn text_export(to: &Path, form: Form) -> Export {
    Export {
        clips: None,
        form,
        separator: "\n".into(),
        to: to.to_path_buf(),
    }
}

#[test]
fn text_goes_into_a_file_and_images_beside_it() {
    let dir = tempfile::tempdir().unwrap();
    let store = history(dir.path());
    let to = tempfile::tempdir().unwrap();
    let file = to.path().join("clips.txt");
    fs::write(&file, "an old one").unwrap();
    let done = work::export(&store, &text_export(&file, Form::Text), &mut |_, _| true);
    let all = Exported {
        written: 3,
        left_out: 0,
        temporary: 0,
    };
    assert_eq!(done, Ok(all));
    assert_eq!(fs::read_to_string(&file).unwrap(), "one\ntwo");
    let images = fs::read_dir(to.path().join("clips-images")).unwrap();
    assert_eq!(images.count(), 1);
}

#[test]
fn a_cancelled_export_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let store = history(dir.path());
    let to = tempfile::tempdir().unwrap();
    let old = to.path().join("clips.csv");
    fs::write(&old, "an old one").unwrap();
    for form in [Form::Hoard, Form::Csv] {
        let done = work::export(&store, &text_export(&old, form), &mut |_, _| false);
        assert_eq!(done, Err(Stopped::Cancelled));
        assert_eq!(names(&to), ["clips.csv"]);
        assert_eq!(fs::read_to_string(&old).unwrap(), "an old one");
    }
    let own = text_export(&dir.path().join(HISTORY), Form::Hoard);
    let done = work::export(&store, &own, &mut |_, _| true);
    assert_eq!(done, Err(Failure::OwnHistory.into()));
    assert_eq!(store.clips().unwrap(), 3);
}

#[test]
fn a_cancelled_export_takes_its_images_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join(HISTORY)).unwrap().store;
    for n in 0..4 {
        let mut image = capture("");
        image.formats = vec![Format {
            name: "image/png".into(),
            data: vec![n; 300_000],
        }];
        store.add(&image).unwrap();
    }
    let to = tempfile::tempdir().unwrap();
    let export = text_export(&to.path().join("clips.txt"), Form::Text);
    let mut was_there = false;
    let images = to.path().join("clips-images");
    // More than a pipe holds has gone through by then.
    let done = work::export(&store, &export, &mut |done, _| {
        was_there |= images.exists();
        done < 900_000
    });
    assert_eq!(done, Err(Stopped::Cancelled));
    assert!(was_there);
    assert_eq!(names(&to), [""; 0]);
}

#[test]
fn a_backup_holds_nothing_that_was_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = history(dir.path());
    let first = store.recent(10, None).unwrap().last().unwrap().id;
    store.delete(&[first]).unwrap();
    let to = tempfile::tempdir().unwrap();
    let file = to.path().join("backup.db");
    let stopped = work::back_up(&mut store, &file, &mut |_, _| false);
    assert_eq!(stopped, Err(Stopped::Cancelled));
    assert_eq!(names(&to), [""; 0]);
    assert_eq!(
        work::back_up(&mut store, &file, &mut |_, _| true),
        Ok(false)
    );
    let bytes = fs::read(&file).unwrap();
    assert!(!bytes.windows(3).any(|part| part == b"one"));
    assert_eq!(work::look_at_backup(&file).unwrap().clips, Some(2));
}

#[test]
fn a_failed_restore_leaves_the_history_in_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(HISTORY);
    drop(history(dir.path()));
    let backup = dir.path().join("broken.db");
    fs::write(&backup, "SQLite format 3\0 and then nothing").unwrap();
    let done = work::restore(&backup, &path);
    assert!(done.failed.is_some() && done.kept.is_none());
    assert_eq!(Store::open(&path).unwrap().store.clips().unwrap(), 3);
    let missing = io::Error::from(ErrorKind::NotFound);
    let done = work::restore(&dir.path().join("none"), &path);
    assert_eq!(done.failed, Some(Failure::from_io(&missing)));
}
