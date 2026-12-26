use hoardling_core::{Checked, Error, Query, Rescue, Store};
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const DAY: u128 = 86_400_000;

fn now() -> u128 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since.as_millis()
}

fn old_history() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; PRAGMA journal_mode = WAL;")
        .unwrap();
    conn.execute_batch(include_str!("fixtures/layout-1.sql"))
        .unwrap();
    (dir, path)
}

fn version(path: &Path) -> i64 {
    let conn = Connection::open(path).unwrap();
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

fn rows(path: &Path) -> Vec<(i64, i64, String, i64, i64, bool)> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare("SELECT id, seq, preview, used_at, size, keep FROM clips ORDER BY seq DESC")
        .unwrap();
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        ))
    });
    rows.unwrap().collect::<Result<_, _>>().unwrap()
}

// The files beside the history and what is in them.
fn beside(path: &Path) -> BTreeMap<String, Vec<u8>> {
    let files = fs::read_dir(path.parent().unwrap()).unwrap();
    files
        .map(|f| f.unwrap())
        .filter(|f| f.path() != path && f.file_type().unwrap().is_file())
        .map(|f| (f.file_name().into_string().unwrap(), f.path()))
        .filter(|(name, _)| !name.ends_with("-wal") && !name.ends_with("-shm"))
        .map(|(name, file)| (name, fs::read(file).unwrap()))
        .collect()
}

fn names(path: &Path) -> Vec<String> {
    beside(path).into_keys().collect()
}

// A start, and the check that comes after it when there is nothing else to do.
fn start_and_check(path: &Path) -> Option<PathBuf> {
    let opened = Store::open(path).unwrap();
    assert_eq!(opened.store.check(&Arc::default()).unwrap(), Checked::Fine);
    opened.saved_before_update
}

fn damage(path: &Path) {
    let mut bytes = fs::read(path).unwrap();
    bytes[100..4096].fill(0xff);
    fs::write(path, bytes).unwrap();
}

#[test]
fn migration_keeps_a_copy() {
    let (dir, path) = old_history();
    let before = fs::read(&path).unwrap();
    let opened = Store::open(&path).unwrap();
    let copy = opened.saved_before_update.unwrap();
    assert!(!opened.created && opened.recovered_from.is_none());
    let folder = copy.parent().unwrap().canonicalize().unwrap();
    assert_eq!(folder, dir.path().canonicalize().unwrap());
    let name = copy.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("clips.db.before-update-"), "{name}");
    assert_eq!(beside(&path), [(name.to_string(), before)].into());
    drop(opened.store);
    assert!(version(&path) > 1);

    // It is made only once, and stays.
    let opened = Store::open(&path).unwrap();
    assert!(opened.saved_before_update.is_none());
    assert_eq!(version(&copy), 1);

    // Its clips can be fetched from it, and it can be deleted.
    let mut empty = Store::in_memory().unwrap();
    let mut rescue = Rescue::open(&copy, &empty).unwrap();
    while rescue.step(&mut empty).unwrap() {}
    drop(rescue);
    assert_eq!(empty.recent(10, None).unwrap().len(), 3);
    Store::delete_set_aside(&copy).unwrap();
    assert!(beside(&path).is_empty());
}

#[test]
fn the_copy_has_what_was_only_in_the_log() {
    let (_dir, path) = old_history();
    let side = Connection::open(&path).unwrap();
    side.execute_batch(
        "PRAGMA wal_autocheckpoint = 0; UPDATE clips SET preview = 'in the log' WHERE id = 1",
    )
    .unwrap();
    let copy = Store::open(&path).unwrap().saved_before_update.unwrap();
    assert_eq!(version(&copy), 1);
    assert!(rows(&copy).iter().any(|row| row.2 == "in the log"));
}

#[test]
#[cfg(target_os = "linux")]
fn the_copy_leaves_the_locks_of_the_store_alone() {
    use std::os::unix::fs::MetadataExt;
    let (_dir, path) = old_history();
    let opened = Store::open(&path).unwrap();
    assert!(opened.saved_before_update.is_some());
    let inode = format!(":{} ", fs::metadata(&path).unwrap().ino());
    // Under load a line can be missing from one reading of it.
    let locked = || (0..20).any(|_| fs::read_to_string("/proc/locks").unwrap().contains(&inode));
    assert!(locked());
}

#[test]
fn failed_copy_stops_the_migration() {
    let (dir, path) = old_history();
    let before = rows(&path);
    // The copy needs this name until it is complete.
    let in_the_way = dir.path().join("clips.db.before-update-new");
    fs::create_dir(&in_the_way).unwrap();
    let Err(e) = Store::open(&path) else {
        panic!("opened without a copy")
    };
    assert!(matches!(e, Error::NotCopied(_)), "{e}");
    assert!(e.to_string().contains("not updated"), "{e}");
    assert_eq!((version(&path), rows(&path)), (1, before));
    assert!(beside(&path).is_empty());

    fs::remove_dir(&in_the_way).unwrap();
    assert!(Store::open(&path).unwrap().saved_before_update.is_some());
}

#[test]
fn a_change_that_fails_leaves_the_history_and_no_copy() {
    let (_dir, path) = old_history();
    let side = Connection::open(&path).unwrap();
    side.execute_batch("CREATE TABLE buffers (id)").unwrap();
    drop(side);
    let before = rows(&path);
    for _ in 0..3 {
        assert!(matches!(Store::open(&path), Err(Error::Db(_))));
    }
    assert_eq!((version(&path), rows(&path)), (1, before));
    assert!(beside(&path).is_empty());
}

#[test]
fn an_unfinished_copy_is_replaced() {
    let (dir, path) = old_history();
    for ending in ["", "-wal", ".key"] {
        let left = dir
            .path()
            .join(format!("clips.db.before-update-new{ending}"));
        fs::write(left, "half of it").unwrap();
    }
    let copy = Store::open(&path).unwrap().saved_before_update.unwrap();
    assert_eq!(version(&copy), 1);
    assert_eq!(beside(&path).len(), 1);
}

// The first of them can have damaged the history, and that is in the later copies too.
#[test]
fn of_several_updates_that_were_cut_short_the_first_copy_stays() {
    let (dir, path) = old_history();
    let place = |made: u128, ending: &str| {
        let name = format!("clips.db.before-unfinished-update-{made}{ending}");
        fs::write(dir.path().join(&name), "clips").unwrap();
        name
    };
    // The history itself never got this name.
    place(now() - 3 * DAY, ".key");
    let first = place(now() - 2 * DAY, "");
    place(now() - DAY, "");
    let copy = Store::open(&path).unwrap().saved_before_update.unwrap();
    let copy = copy.file_name().unwrap().to_str().unwrap();
    assert_eq!(names(&path), [first.as_str(), copy]);

    // The history is not damaged.
    start_and_check(&path);
    assert_eq!(names(&path), [copy]);
}

// As when the drive cannot read the history any more.
#[test]
fn a_waiting_copy_goes_for_nothing_but_room() {
    let (dir, path) = old_history();
    let waiting = format!("clips.db.before-unfinished-update-{}", now());
    fs::write(dir.path().join(&waiting), "clips").unwrap();
    fs::create_dir(dir.path().join("clips.db.before-update-new")).unwrap();
    assert!(matches!(Store::open(&path), Err(Error::NotCopied(_))));
    assert_eq!(names(&path), [waiting]);
}

#[test]
fn same_rows_before_and_after_a_migration() {
    let (_dir, path) = old_history();
    let before = rows(&path);
    assert_eq!(before.len(), 3);
    let store = Store::open(&path).unwrap().store;
    let after: Vec<_> = store
        .recent(100, None)
        .unwrap()
        .into_iter()
        .map(|r| (r.id.0, r.seq, r.preview, r.used_at, r.size as i64, r.keep))
        .collect();
    assert_eq!(after, before);
    // The search shows the same ones at once.
    let every = Query::parse("", 0, 0).unwrap();
    let found = store.search(&every, 100).unwrap();
    assert_eq!(found, store.recent(100, None).unwrap());
    let words = Query::parse("first words", 0, 0).unwrap();
    assert_eq!(store.search(&words, 100).unwrap().len(), 1);
}

#[test]
fn missing_file_is_reported_as_new() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    assert!(Store::open(&path).unwrap().created);
    assert!(!Store::open(&path).unwrap().created);
    // One that is empty is no history either.
    let empty = dir.path().join("empty.db");
    fs::write(&empty, "").unwrap();
    let opened = Store::open(&empty).unwrap();
    assert!(opened.created && opened.saved_before_update.is_none());

    damage(&path);
    let opened = Store::open(&path).unwrap();
    assert!(opened.created && opened.recovered_from.is_some());
}

#[test]
fn a_copy_goes_after_7_days_or_with_the_next_one() {
    let (dir, path) = old_history();
    let place = |of: &str, made: u128| {
        let name = format!("{of}.before-update-{made:013}");
        fs::write(dir.path().join(&name), "a copy").unwrap();
        fs::write(dir.path().join(format!("{name}.key")), "its key").unwrap();
        // Half of it, from a new password.
        fs::write(dir.path().join(format!("{name}.key-new")), "its").unwrap();
        name
    };
    let recent = |days| place("clips.db", now() - days * DAY);
    let of_another = place("other.db", 5);
    let left = |copies: &[&String]| {
        let mut names = Vec::new();
        for copy in [&of_another].iter().chain(copies) {
            names.extend(["", ".key", ".key-new"].map(|ending| format!("{copy}{ending}")));
        }
        names.sort();
        assert_eq!(beside(&path).into_keys().collect::<Vec<_>>(), names);
    };
    let first = recent(6);
    let copy = start_and_check(&path).unwrap();
    assert!(!dir.path().join(first).exists());
    Store::delete_set_aside(&copy).unwrap();
    left(&[]);

    let (young, _old, _from_a_wrong_clock) = (recent(6), recent(8), place("clips.db", now() * 2));
    start_and_check(&path);
    left(&[&young]);
}

#[test]
fn a_file_with_a_date_that_a_person_has_named_stays() {
    let (dir, path) = old_history();
    let own = dir.path().join("clips.db.before-update-20261226");
    fs::copy(&path, &own).unwrap();
    let mut store = Store::open(&path).unwrap().store;
    store.forget_deleted().unwrap();
    let refused = Store::delete_set_aside(&own);
    assert!(matches!(refused, Err(Error::NotSetAside)));
    assert_eq!(rows(&own).len(), 3);
}

#[test]
fn a_copy_goes_when_the_history_is_cleared_for_good() {
    let (dir, path) = old_history();
    let opened = Store::open(&path).unwrap();
    let (mut store, copy) = (opened.store, opened.saved_before_update.unwrap());
    // How old they are does not count.
    let of_another = dir.path().join("other.db.before-update-0000000000005");
    for copy in [
        dir.path().join("clips.db.before-update-0000000000005"),
        of_another,
    ] {
        fs::write(copy, "a copy").unwrap();
    }
    let clips = store.clearable().unwrap() as usize;
    assert!(clips > 0);

    // With an undo it stays.
    assert_eq!(store.clear_history().unwrap(), clips);
    assert_eq!(beside(&path).len(), 3);
    assert_eq!(store.undo_delete().unwrap(), Some(clips));

    assert_eq!(store.clear_for_good().unwrap(), clips);
    assert!(!copy.exists());
    assert_eq!(names(&path), ["other.db.before-update-0000000000005"]);
    assert_eq!(store.undo_delete().unwrap(), None);
    while store.purge_deleted(now() as i64).unwrap() {}
    assert_eq!(store.deleted_waiting().unwrap(), 0);
}

#[test]
fn a_copy_that_cannot_be_deleted_is_reported_and_stops_no_clear() {
    let (dir, path) = old_history();
    let mut store = Store::open(&path).unwrap().store;
    // It is the first one, and the others go all the same.
    let stuck = dir.path().join("clips.db.before-update-0000000000005");
    fs::create_dir(&stuck).unwrap();
    assert_eq!(beside(&path).len(), 1);
    assert!(matches!(store.clear_for_good(), Err(Error::Io(_))));
    assert!(beside(&path).is_empty());
    assert_eq!(store.clearable().unwrap(), 0);
    assert_eq!(store.undo_delete().unwrap(), None);

    fs::remove_dir(&stuck).unwrap();
    assert_eq!(store.clear_for_good().unwrap(), 0);
    assert!(beside(&path).is_empty());
}

#[test]
fn a_copy_goes_when_the_person_forgets_what_is_deleted() {
    let (_dir, path) = old_history();
    let mut store = Store::open(&path).unwrap().store;
    let newest = store.recent(1, None).unwrap()[0].id;
    store.delete(&[newest]).unwrap();
    assert_eq!(beside(&path).len(), 1);
    store.forget_deleted().unwrap();
    assert!(beside(&path).is_empty());
    assert_eq!(store.undo_delete().unwrap(), None);
    assert_eq!(store.recent(10, None).unwrap().len(), 2);
}

#[test]
fn a_copy_that_stays_is_told() {
    let (dir, path) = old_history();
    let opened = Store::open(&path).unwrap();
    let (mut store, last) = (opened.store, opened.saved_before_update.unwrap());
    // It is encrypted, or it is damaged at its beginning.
    let earlier = dir.path().join("clips.db.before-update-1000000000000");
    fs::write(&earlier, [7; 100]).unwrap();
    // Leftovers, copies of another history and files of a person are none.
    for name in [
        "clips.db.before-update-new",
        "clips.db.before-update-1000000000001-wal",
        "clips.db.before-update-20261226",
        "other.db.before-update-1000000000002",
    ] {
        fs::write(dir.path().join(name), "a copy").unwrap();
    }
    // Because of this one they stay. Nobody wants the clips in it.
    let kept = dir.path().join(format!("clips.db.kept-{}", now() + 1));
    fs::write(&kept, "kept").unwrap();
    store.forget_deleted().unwrap();
    let told = store.copies_before_update().unwrap();
    let told: Vec<_> = told.iter().map(|c| (c.made, c.is_readable)).collect();
    let made = last.to_str().unwrap().rsplit_once('-').unwrap().1;
    assert_eq!(
        told,
        [(made.parse().unwrap(), true), (1_000_000_000_000, false)]
    );

    fs::remove_file(kept).unwrap();
    store.forget_deleted().unwrap();
    assert_eq!(store.copies_before_update().unwrap(), []);
    assert_eq!(
        Store::in_memory().unwrap().copies_before_update().unwrap(),
        []
    );
}

// What the damaged one has lost may only be in the copy.
#[test]
fn a_copy_stays_while_a_history_that_was_set_aside_later_lies_beside_it() {
    let (dir, path) = old_history();
    let copy = Store::open(&path).unwrap().saved_before_update.unwrap();
    let old = dir
        .path()
        .join(format!("clips.db.before-update-{}", now() - 8 * DAY));
    fs::rename(copy, &old).unwrap();
    damage(&path);
    let damaged = Store::open(&path).unwrap().recovered_from.unwrap();
    let mut store = Store::open(&path).unwrap().store;
    store.clear_for_good().unwrap();
    assert_eq!(rows(&old).len(), 3);

    drop(store);
    start_and_check(&path);
    assert!(old.exists());
    Store::delete_set_aside(&damaged).unwrap();
    start_and_check(&path);
    assert!(beside(&path).is_empty());

    // It was set aside before the copy was made, so the copy has nothing of it.
    let earlier = dir.path().join("clips.db.damaged-1000");
    fs::write(&earlier, "damaged").unwrap();
    fs::write(dir.path().join("clips.db.before-update-0000000002000"), "").unwrap();
    start_and_check(&path);
    assert_eq!(names(&path), ["clips.db.damaged-1000"]);
}

#[test]
fn a_whole_copy_stays_when_the_history_was_damaged_in_the_update() {
    let (dir, path) = old_history();
    // It has this name while the layout is being changed, see
    // `the_copy_gets_its_name_when_the_layout_is_changed`.
    let copy = format!("clips.db.before-unfinished-update-{}", now());
    let copy = dir.path().join(copy);
    fs::copy(&path, &copy).unwrap();
    damage(&path);
    let damaged = Store::open(&path).unwrap().recovered_from.unwrap();
    start_and_check(&path);
    assert_eq!(rows(&copy).len(), 3);
    // It can be used and deleted like the others.
    Store::delete_set_aside(&copy).unwrap();
    assert_eq!(
        names(&path),
        [damaged.file_name().unwrap().to_str().unwrap()]
    );
}

#[test]
fn the_last_copy_is_told_when_the_history_itself_is_gone() {
    for empty in [false, true] {
        let (dir, path) = old_history();
        let file = |name: String| dir.path().join(name);
        let copy = file(format!("clips.db.before-update-{}", now() - 8 * DAY));
        let earlier = file(format!("clips.db.before-update-{}", now() - 9 * DAY));
        fs::copy(&path, &copy).unwrap();
        fs::write(&earlier, "a copy").unwrap();
        // It was set aside before the copies were made, so they are of a later one.
        fs::write(file(format!("clips.db.damaged-{}", now() - 10 * DAY)), "").unwrap();
        fs::remove_file(&path).unwrap();
        if empty {
            fs::write(&path, "").unwrap();
        }
        for created in [true, false] {
            let opened = Store::open(&path).unwrap();
            assert_eq!(opened.created, created);
            assert_eq!(
                opened.recovered_from.as_ref(),
                Some(&copy),
                "empty: {empty}"
            );
            opened.store.check(&Arc::default()).unwrap();
        }
        assert_eq!(rows(&copy).len(), 3);
        assert!(!earlier.exists());

        Store::open(&path)
            .unwrap()
            .store
            .forget_recovered()
            .unwrap();
        assert_eq!(start_and_check(&path), None);
        assert!(!copy.exists());
    }
}

#[test]
fn a_copy_is_not_told_when_the_person_has_set_the_history_aside() {
    let (_dir, path) = old_history();
    drop(Store::open(&path).unwrap());
    let kept = Store::set_aside(&path).unwrap();
    let opened = Store::open(&path).unwrap();
    assert!(opened.created && opened.recovered_from.is_none());
    assert!(kept.exists());
}

#[test]
fn a_copy_from_a_clock_that_was_ahead_does_not_hide_a_damaged_history() {
    let (dir, path) = old_history();
    let copy = format!("clips.db.before-update-{}", now() + DAY);
    fs::write(dir.path().join(copy), "a copy").unwrap();
    damage(&path);
    let damaged = Store::open(&path).unwrap().recovered_from.unwrap();
    assert!(damaged.to_str().unwrap().contains("damaged"));
    // As if that start had ended before it had made a new history.
    fs::remove_file(&path).unwrap();
    assert_eq!(Store::open(&path).unwrap().recovered_from, Some(damaged));
}

// The clock was ahead in the update, or it was set back before the history was damaged.
#[test]
fn a_copy_stays_beside_a_history_that_was_set_aside_with_the_clock_behind() {
    let (dir, path) = old_history();
    let copy = dir
        .path()
        .join(format!("clips.db.before-update-{}", now() + 8 * DAY));
    fs::copy(&path, &copy).unwrap();
    damage(&path);
    let damaged = Store::open(&path).unwrap().recovered_from.unwrap();
    start_and_check(&path);
    assert!(damaged.exists());
    assert_eq!(rows(&copy).len(), 3);
}

// By then the clock is right, and the time of the copy is over.
#[test]
fn a_copy_stays_when_the_clock_was_some_hours_behind() {
    let (dir, path) = old_history();
    let copy = format!("clips.db.before-update-{}", now() + DAY / 4);
    let copy = dir.path().join(copy);
    fs::copy(&path, &copy).unwrap();
    damage(&path);
    let damaged = Store::open(&path).unwrap().recovered_from.unwrap();
    // As if all of that was 8 days ago.
    let earlier = |file: &Path| {
        let (name, ms) = file.to_str().unwrap().rsplit_once('-').unwrap();
        let ms = ms.parse::<u128>().unwrap() - 8 * DAY;
        let to = PathBuf::from(format!("{name}-{ms}"));
        fs::rename(file, &to).unwrap();
        to
    };
    let (copy, damaged) = (earlier(&copy), earlier(&damaged));
    start_and_check(&path);
    assert!(damaged.exists());
    assert_eq!(rows(&copy).len(), 3);
}

// A history that was set aside long ago lies there too.
#[test]
fn a_copy_from_a_clock_that_was_ahead_is_told_when_the_history_is_gone() {
    let (dir, path) = old_history();
    let long_ago = format!("clips.db.damaged-{}", now() - 100 * DAY);
    fs::write(dir.path().join(long_ago), "").unwrap();
    let copy = format!("clips.db.before-update-{}", now() + 8 * DAY);
    let copy = dir.path().join(copy);
    fs::rename(&path, &copy).unwrap();
    assert_eq!(
        Store::open(&path).unwrap().recovered_from.as_ref(),
        Some(&copy)
    );
    start_and_check(&path);
    assert_eq!(rows(&copy).len(), 3);
}

#[test]
fn a_copy_stays_until_its_clips_are_all_copied_back() {
    let (dir, path) = old_history();
    let opened = Store::open(&path).unwrap();
    let old = dir
        .path()
        .join(format!("clips.db.before-update-{}", now() - 8 * DAY));
    fs::rename(opened.saved_before_update.unwrap(), &old).unwrap();
    // Begun, and stopped by quitting.
    drop(Rescue::open(&old, &opened.store).unwrap());
    drop(opened.store);

    let opened = Store::open(&path).unwrap();
    assert_eq!(opened.recovered_from.as_ref(), Some(&old));
    let mut store = opened.store;
    store.clear_for_good().unwrap();
    let mut rescue = Rescue::open(&old, &store).unwrap();
    while rescue.step(&mut store).unwrap() {}
    // The hashes in this old history are made up, so its clips do not count as whole.
    assert_eq!(rescue.unreadable, 3);
    drop((rescue, store));
    assert_eq!(Store::open(&path).unwrap().recovered_from, None);
    start_and_check(&path);
    assert!(!old.exists());
}

// The history was gone. The person first takes the clips of an older one that lies there too.
#[test]
fn the_named_copy_stays_after_a_rescue_from_another_history() {
    let (dir, path) = old_history();
    let older = format!("clips.db.kept-{}", now() - 100 * DAY);
    let older = dir.path().join(older);
    fs::copy(&path, &older).unwrap();
    let copy = format!("clips.db.before-update-{}", now() - 8 * DAY);
    let copy = dir.path().join(copy);
    fs::rename(&path, &copy).unwrap();

    let mut store = Store::open(&path).unwrap().store;
    let mut rescue = Rescue::open(&older, &store).unwrap();
    while rescue.step(&mut store).unwrap() {}
    drop((rescue, store));
    start_and_check(&path);
    assert_eq!(
        Store::open(&path).unwrap().recovered_from.as_ref(),
        Some(&copy)
    );

    // The next one takes its place for good if its files are gone by the end.
    let mut store = Store::open(&path).unwrap().store;
    let mut rescue = Rescue::open(&older, &store).unwrap();
    Store::delete_set_aside(&copy).unwrap();
    while rescue.step(&mut store).unwrap() {}
    drop((rescue, store));
    fs::write(&copy, "of another history").unwrap();
    assert_eq!(Store::open(&path).unwrap().recovered_from, None);
}

#[test]
fn what_a_crash_has_left_of_a_copy_goes_at_the_next_start() {
    let (dir, path) = old_history();
    let copy = Store::open(&path).unwrap().saved_before_update.unwrap();
    // Each of the three moves can be the last one before the crash.
    let place = |name: String| fs::write(dir.path().join(name), "clips").unwrap();
    for ending in ["", "-wal", ".key"] {
        place(format!("clips.db.before-update-new{ending}"));
    }
    place(format!("clips.db.before-update-{}.key", now()));
    place(format!("clips.db.before-update-{}-wal", now() + 1));
    // From a new password.
    place(format!("clips.db.before-update-{}.key-new", now() + 3));
    // Also beside a damaged history, for which they are of no use.
    place(format!("clips.db.damaged-{}", now() + 2));
    drop(Store::open(&path).unwrap());
    assert_eq!(version(&copy), 1);
    let copy = copy.file_name().unwrap().to_str().unwrap();
    for file in fs::read_dir(dir.path()).unwrap() {
        let name = file.unwrap().file_name().into_string().unwrap();
        assert!(
            name.starts_with(copy) || !name.contains("before-update"),
            "{name}"
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn a_history_whose_path_is_no_text_is_not_updated_without_a_copy() {
    use std::os::unix::ffi::OsStrExt;
    let (dir, path) = old_history();
    let folder = dir.path().join(std::ffi::OsStr::from_bytes(b"M\xfcller"));
    fs::create_dir(&folder).unwrap();
    let moved = folder.join("clips.db");
    fs::rename(&path, &moved).unwrap();
    assert!(matches!(Store::open(&moved), Err(Error::NotCopied(_))));
    assert_eq!(version(&moved), 1);
}

#[test]
fn the_copy_is_whole_while_another_connection_empties_the_log() {
    for round in 0..5 {
        let (_dir, path) = old_history();
        let side = Connection::open(&path).unwrap();
        let checkpoint = |conn: &Connection, how: &str| {
            conn.query_row(&format!("PRAGMA wal_checkpoint({how})"), [], |_| Ok(()))
        };
        side.execute_batch(
            "PRAGMA wal_autocheckpoint = 0;
             CREATE TABLE more (id INTEGER PRIMARY KEY, data BLOB);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 3000)
             INSERT INTO more SELECT i, zeroblob(3000) FROM n;",
        )
        .unwrap();
        checkpoint(&side, "TRUNCATE").unwrap();
        side.execute_batch("UPDATE more SET data = printf('%.3000c', 'x')")
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let other = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(round * 5));
            while !stopped.load(Ordering::Relaxed) {
                let _ = checkpoint(&side, "PASSIVE");
            }
        });
        let copy = Store::open(&path).unwrap().saved_before_update.unwrap();
        stop.store(true, Ordering::Relaxed);
        other.join().unwrap();
        let found: (String, i64) = Connection::open(&copy)
            .unwrap()
            .query_row(
                "SELECT (SELECT integrity_check FROM pragma_integrity_check), count(*)
                 FROM more WHERE data = printf('%.3000c', 'x')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(found, ("ok".to_string(), 3000));
    }
}
