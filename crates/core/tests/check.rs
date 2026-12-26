use hoardling_core::{Capture, Checked, CleanUp, ClipId, Format, Origin, Query, Store};
use rusqlite::Connection;
use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const CLIPS: i64 = 700;

fn text(i: i64) -> Capture {
    let word = i.wrapping_mul(0x9e37_79b9_7f4a_7c15_u64 as i64);
    Capture {
        formats: vec![Format {
            name: "text/plain".into(),
            data: format!("filler {i} {}", format!("{word:x} ").repeat(20)).into(),
        }],
        source_app: None,
        at: i,
        origin: Origin::default(),
    }
}

fn filled() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    for i in 1..=CLIPS {
        store.add(&text(i)).unwrap();
    }
    (dir, path)
}

fn open(path: &Path) -> Store {
    let opened = Store::open(path).unwrap();
    assert!(opened.recovered_from.is_none());
    opened.store
}

fn check(store: &Store) -> Checked {
    store.check(&Arc::default()).unwrap()
}

fn compact(store: &mut Store) -> CleanUp {
    loop {
        match store.compact(256).unwrap() {
            CleanUp::More => {}
            done => return done,
        }
    }
}

fn hits(store: &Store, input: &str) -> usize {
    let query = Query::parse(input, 0, 0).unwrap();
    store.search(&query, 1000).unwrap().len()
}

// Overwrites the first page with content of a table or an index.
fn damage(path: &Path, table: &str) {
    let side = rusqlite::Connection::open(path).unwrap();
    let sql = "SELECT pageno FROM dbstat WHERE name = ?1 AND pagetype = 'leaf' ORDER BY path";
    let page: u64 = side
        .query_row(sql, [table], |r| r.get::<_, i64>(0))
        .unwrap() as u64;
    drop(side);
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start((page - 1) * 4096)).unwrap();
    file.write_all(&[0; 4096]).unwrap();
}

fn sql(path: &Path, statements: &str) {
    let side = rusqlite::Connection::open(path).unwrap();
    side.execute_batch(statements).unwrap();
}

#[test]
fn a_history_in_use_is_fine() {
    let (_dir, path) = filled();
    let mut store = open(&path);
    assert_eq!(check(&store), Checked::Fine);
    let some: Vec<ClipId> = (1..CLIPS / 2).map(ClipId).collect();
    store.delete_now(&some).unwrap();
    assert_eq!(check(&store), Checked::Fine);
    // In the middle of a clean-up, too.
    while store.compact(8).unwrap() != CleanUp::Done {
        assert_eq!(check(&store), Checked::Fine);
    }
    assert!(!store.is_damaged().unwrap());
}

#[test]
fn damage_that_nothing_has_met_is_found_and_noted() {
    for table in ["clips", "formats", "clips_seq", "formats_clip"] {
        let (_dir, path) = filled();
        damage(&path, table);
        let store = open(&path);
        assert!(!store.is_damaged().unwrap(), "{table}: met already");
        let Checked::Damaged(why) = check(&store) else {
            panic!("{table}: not found")
        };
        assert!(!why.is_empty() && !why.contains("filler"), "{table}: {why}");
        assert!(store.is_damaged().unwrap(), "{table}: not noted");
        drop(store);
        assert!(matches!(check(&open(&path)), Checked::Damaged(_)));
    }
}

#[test]
fn damage_in_the_index_is_left_to_the_clean_up() {
    for a_whole_page in [true, false] {
        let (_dir, path) = filled();
        if a_whole_page {
            damage(&path, "clip_text_data");
        } else {
            // The list of its segments, with more levels than FTS5 reads.
            sql(
                &path,
                "UPDATE clip_text_data SET block = x'00000000ff0000018f51000000' WHERE id = 10",
            );
        }
        let mut store = open(&path);
        assert_eq!(check(&store), Checked::Fine);
        // Again while it is on its way back.
        assert_eq!(store.compact(256).unwrap(), CleanUp::More);
        assert_eq!(check(&store), Checked::Fine);
        if a_whole_page {
            // `compact` has never been able to take such an index apart.
            assert_eq!(compact(&mut store), CleanUp::Damaged);
            assert!(matches!(check(&store), Checked::Damaged(_)));
            continue;
        }
        assert_eq!(compact(&mut store), CleanUp::Done);
        assert_eq!(check(&store), Checked::Fine);
        assert_eq!(hits(&store, "filler"), CLIPS as usize);
        drop(store);
        sql(
            &path,
            "INSERT INTO clip_text (clip_text) VALUES ('integrity-check')",
        );
    }
}

// The damage can be old, and then the copy has what the history has lost.
#[test]
fn a_copy_whose_time_is_over_goes_only_when_no_damage_is_found() {
    for damaged in [None, Some("formats"), Some("clip_text_data")] {
        let (_dir, path) = filled();
        // Older than 7 days on every clock.
        let copy = path.with_file_name("clips.db.before-update-1000000000000");
        std::fs::copy(&path, &copy).unwrap();
        if let Some(table) = damaged {
            damage(&path, table);
        }
        let store = open(&path);
        let interrupted = store.check(&Arc::new(AtomicBool::new(true))).unwrap();
        assert_eq!(interrupted, Checked::Interrupted);
        assert!(copy.exists(), "{damaged:?}: before the check");
        check(&store);
        assert_eq!(copy.exists(), damaged.is_some(), "{damaged:?}: after it");
        drop(store);
        check(&open(&path));
        assert_eq!(copy.exists(), damaged.is_some(), "{damaged:?}: later");
    }
}

// Hoardling runs for weeks, and meanwhile something deletes the file. Windows forbids that.
#[test]
#[cfg(unix)]
fn a_copy_stays_when_the_open_history_has_no_file_any_more() {
    let (_dir, path) = filled();
    let copy = path.with_file_name("clips.db.before-update-1000000000000");
    std::fs::copy(&path, &copy).unwrap();
    let store = open(&path);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(check(&store), Checked::Fine);
    assert!(copy.exists());
}

// The power went once the copy was complete, and a page in the middle was damaged. Either
// the next try meets that, or only the check.
#[test]
fn the_copy_of_an_update_that_was_cut_short_stays_when_that_has_damaged_the_history() {
    for table in ["clips", "formats"] {
        let (_dir, path) = filled();
        sql(
            &path,
            "DROP INDEX clips_used; DROP TABLE apps; PRAGMA user_version = 2",
        );
        let copy = path.with_file_name("clips.db.before-unfinished-update-1000000000000");
        std::fs::copy(&path, &copy).unwrap();
        damage(&path, table);

        let opened = Store::open(&path).unwrap();
        assert_eq!(opened.created, table == "clips");
        let found = check(&opened.store);
        assert_eq!(found == Checked::Fine, opened.created, "{table}: {found:?}");
        let side = Connection::open(&copy).unwrap();
        let whole = "SELECT count(CAST(data AS TEXT)) FROM formats";
        let whole: i64 = side.query_row(whole, [], |r| r.get(0)).unwrap();
        assert_eq!(whole, CLIPS, "{table}");
    }
}

#[test]
fn damage_that_lies_in_no_table_is_found() {
    let (_dir, path) = filled();
    let mut store = open(&path);
    let some: Vec<ClipId> = (1..CLIPS / 2).map(ClipId).collect();
    store.delete_now(&some).unwrap();
    drop(store);
    // The number of free pages in the header, which belongs to no table.
    let mut file = OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start(36)).unwrap();
    file.write_all(&[0, 0, 0x10, 0]).unwrap();
    drop(file);
    assert!(matches!(check(&open(&path)), Checked::Damaged(_)));
}

#[test]
fn check_stops_for_a_new_copy() {
    let (_dir, path) = filled();
    damage(&path, "formats_clip");
    let mut store = open(&path);
    let stop = Arc::new(AtomicBool::new(true));
    assert_eq!(store.check(&stop).unwrap(), Checked::Interrupted);
    // It stops only the check, and nothing is taken for damage.
    store.add(&text(CLIPS + 1)).unwrap();
    assert_eq!(hits(&store, "filler 701"), 1);
    assert!(!store.is_damaged().unwrap());
    stop.store(false, Ordering::Relaxed);
    assert!(matches!(store.check(&stop).unwrap(), Checked::Damaged(_)));
}

#[test]
fn damage_that_cannot_be_noted_is_still_told() {
    let (_dir, path) = filled();
    damage(&path, "formats");
    let store = open(&path);
    // Another program writes for a while.
    let side = Connection::open(&path).unwrap();
    side.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(matches!(check(&store), Checked::Damaged(_)));
    side.execute_batch("COMMIT").unwrap();
    assert!(!store.is_damaged().unwrap());
    assert!(matches!(check(&store), Checked::Damaged(_)));
    assert!(store.is_damaged().unwrap());
}

#[test]
fn a_check_that_is_stopped_anywhere_calls_no_damaged_file_fine() {
    let (_dir, path) = filled();
    damage(&path, "formats");
    for i in 0..40 {
        let store = open(&path);
        let stop = Arc::new(AtomicBool::new(false));
        let other = stop.clone();
        let stopper = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_micros(i * 400));
            other.store(true, Ordering::Relaxed);
        });
        let found = store.check(&stop).unwrap();
        stopper.join().unwrap();
        assert_ne!(found, Checked::Fine);
        assert_eq!(store.is_damaged().unwrap(), found != Checked::Interrupted);
        sql(&path, "DELETE FROM meta WHERE key = 'damaged'");
    }
}
