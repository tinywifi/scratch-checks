use hoardling_core::{
    Added, Capture, CleanUp, ClipId, Error, Format, Kind, Limits, Origin, Query, Rescue, Store,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;
use std::time::{Duration, Instant};

fn text(s: &str, at: i64) -> Capture {
    Capture {
        formats: vec![Format {
            name: "text/plain".into(),
            data: s.as_bytes().to_vec(),
        }],
        source_app: Some("notes".into()),
        at,
        origin: Origin::default(),
    }
}

fn new_id(added: Added) -> ClipId {
    match added {
        Added::New(id) => id,
        other => panic!("expected a new clip, got {other:?}"),
    }
}

fn previews(store: &Store, limit: u32) -> Vec<String> {
    let rows = store.recent(limit, None).unwrap();
    rows.into_iter().map(|r| r.preview).collect()
}

#[test]
fn newest_first() {
    let mut store = Store::in_memory().unwrap();
    for (i, word) in ["one", "two", "three"].iter().enumerate() {
        store.add(&text(word, i as i64)).unwrap();
    }
    assert_eq!(previews(&store, 10), ["three", "two", "one"]);
    let top = &store.recent(1, None).unwrap()[0];
    assert_eq!(top.kind, Kind::Text);
    assert_eq!(top.source_app.as_deref(), Some("notes"));
    assert_eq!(top.size, 5);
    assert_eq!(top.used_at, 2);
}

#[test]
fn equal_timestamps_keep_insertion_order() {
    let mut store = Store::in_memory().unwrap();
    for word in ["a", "b", "c"] {
        store.add(&text(word, 7)).unwrap();
    }
    assert_eq!(previews(&store, 10), ["c", "b", "a"]);
}

#[test]
fn paging_has_no_gaps_or_repeats() {
    let mut store = Store::in_memory().unwrap();
    for i in 0..250 {
        store.add(&text(&format!("clip {i}"), 1)).unwrap();
    }
    let mut seen = Vec::new();
    let mut before = None;
    loop {
        let page = store.recent(100, before).unwrap();
        let Some(last) = page.last() else { break };
        before = Some(last.seq);
        seen.extend(page.into_iter().map(|r| r.preview));
    }
    let expected: Vec<String> = (0..250).rev().map(|i| format!("clip {i}")).collect();
    assert_eq!(seen, expected);
}

#[test]
fn copying_again_moves_to_top() {
    let mut store = Store::in_memory().unwrap();
    let first = new_id(store.add(&text("first", 1)).unwrap());
    store.add(&text("second", 2)).unwrap();

    let mut again = text("first", 3);
    again.formats.push(Format {
        name: "text/html".into(),
        data: b"<b>first</b>".to_vec(),
    });
    assert_eq!(store.add(&again).unwrap(), Added::Moved(first));

    assert_eq!(previews(&store, 10), ["first", "second"]);
    let names: Vec<String> = store
        .formats(first)
        .unwrap()
        .into_iter()
        .map(|f| f.name)
        .collect();
    assert_eq!(names, ["text/plain", "text/html"]);
    assert_eq!(store.recent(1, None).unwrap()[0].used_at, 3);
}

#[test]
fn formats_round_trip() {
    let mut store = Store::in_memory().unwrap();
    let bytes: Vec<u8> = (0..=255).collect();
    let capture = Capture {
        formats: vec![Format {
            name: "win:Custom".into(),
            data: bytes.clone(),
        }],
        source_app: None,
        at: 1,
        origin: Origin::default(),
    };
    let id = new_id(store.add(&capture).unwrap());
    let back = store.formats(id).unwrap();
    assert_eq!(back, capture.formats);
    assert_eq!(back[0].data, bytes);
    assert_eq!(store.recent(1, None).unwrap()[0].kind, Kind::Other);
}

#[test]
fn too_large_is_skipped() {
    let mut store = Store::in_memory().unwrap();
    store.set_max_clip_bytes(10);
    assert_eq!(store.add(&text("12345678901", 1)).unwrap(), Added::TooLarge);
    assert!(store.recent(10, None).unwrap().is_empty());
    assert!(matches!(
        store.add(&text("1234567890", 1)).unwrap(),
        Added::New(_)
    ));
}

#[test]
fn delete_removes_formats() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let a = new_id(store.add(&text("a", 1)).unwrap());
    let b = new_id(store.add(&text("b", 2)).unwrap());
    store.add(&text("c", 3)).unwrap();
    assert_eq!(store.delete_now(&[a, b, ClipId(9999)]).unwrap(), 2);
    assert_eq!(previews(&store, 10), ["c"]);
    assert!(store.formats(a).unwrap().is_empty());
    let side = rusqlite::Connection::open(&path).unwrap();
    let rows: i64 = side
        .query_row("SELECT count(*) FROM formats", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
    let indexed: i64 = side
        .query_row("SELECT count(*) FROM clip_text_docsize", [], |r| r.get(0))
        .unwrap();
    assert_eq!(indexed, 1);
    assert_eq!(store.delete_now(&[]).unwrap(), 0);
}

#[test]
fn text_beside_an_image_is_found_as_it_was_copied_last() {
    let mut store = Store::in_memory().unwrap();
    for word in ["firstword", "secondword"] {
        let mut image = text("same picture", 1);
        image.formats[0].name = "image/png".into();
        // Not valid UTF-8, or it would be a text clip.
        image.formats.push(Format {
            name: "text/plain".into(),
            data: [b"\xff ", word.as_bytes()].concat(),
        });
        store.add(&image).unwrap();
    }
    assert_eq!(store.recent(10, None).unwrap().len(), 1);
    assert_eq!(hits(&store, "firstword"), 0);
    assert_eq!(hits(&store, "secondword"), 1);
}

#[test]
fn a_delete_is_no_failure_when_pages_cannot_be_given_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    store_with_secrets(&path);
    // Giving pages back has to move this one sooner or later, and the note
    // that it cannot be moved is refused, as on a full disk.
    damage_page(&path, "formats", 100);
    let side = rusqlite::Connection::open(&path).unwrap();
    side.execute_batch(
        "CREATE TRIGGER refuse BEFORE INSERT ON meta WHEN NEW.key = 'damaged'
         BEGIN SELECT RAISE(FAIL, 'no room'); END",
    )
    .unwrap();
    let mut store = Store::open(&path).unwrap().store;
    for id in 1..=30 {
        assert_eq!(store.delete_now(&[ClipId(id)]).unwrap(), 1, "clip {id}");
    }
    let next = side.query_row("PRAGMA incremental_vacuum(1)", [], |_| Ok(()));
    let next = next.unwrap_err().to_string();
    assert!(next.contains("malformed"), "{next}");
}

#[test]
fn touch_moves_to_top() {
    let mut store = Store::in_memory().unwrap();
    let a = new_id(store.add(&text("a", 1)).unwrap());
    store.add(&text("b", 2)).unwrap();
    store.touch(a, 50).unwrap();
    assert_eq!(previews(&store, 10), ["a", "b"]);
    assert_eq!(store.recent(1, None).unwrap()[0].used_at, 50);
}

#[test]
fn a_paste_of_the_clip_on_top_leaves_the_search_index_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let [a, b, c] =
        ["first", "second", "third"].map(|word| new_id(store.add(&text(word, 1)).unwrap()));
    let side = rusqlite::Connection::open(&path).unwrap();
    let index = || -> String {
        let all = "SELECT group_concat(id || hex(block)) FROM clip_text_data";
        side.query_row(all, [], |r| r.get(0)).unwrap()
    };
    let before = index();
    store.touch(c, 50).unwrap();
    assert!(index() == before);
    let top = &store.recent(1, None).unwrap()[0];
    assert_eq!((top.id, top.used_at), (c, 50));

    // One that waits for an undo comes back to its place, so this one goes above it.
    store.delete(&[c]).unwrap();
    store.touch(b, 60).unwrap();
    store.undo_delete().unwrap();
    assert_eq!(previews(&store, 10), ["second", "third", "first"]);
    store.touch(a, 70).unwrap();
    assert_eq!(previews(&store, 10), ["first", "second", "third"]);
    assert_index_follows_the_list(&path);
}

#[test]
fn reopen_keeps_clips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    {
        let mut opened = Store::open(&path).unwrap();
        assert!(opened.recovered_from.is_none());
        opened.store.add(&text("kept", 1)).unwrap();
    }
    let opened = Store::open(&path).unwrap();
    assert!(opened.recovered_from.is_none());
    assert_eq!(previews(&opened.store, 10), ["kept"]);
}

#[test]
fn damaged_file_is_kept_aside() {
    // Once with the rest of the file header, which starts with the page size.
    for damage_from in [16, 100] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        drop(Store::open(&path).unwrap());
        let mut damaged = fs::read(&path).unwrap();
        damaged[damage_from..4096].fill(0xa5);
        fs::write(&path, &damaged).unwrap();

        let mut opened = Store::open(&path).unwrap();
        let kept = opened.recovered_from.clone().expect("file was set aside");
        assert!(
            fs::read(&kept).unwrap() == damaged,
            "the damaged file was changed"
        );
        let name = kept.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("clips.db.damaged-"), "{name}");
        assert!(opened.store.recent(10, None).unwrap().is_empty());
        opened.store.add(&text("fresh", 1)).unwrap();
    }
}

#[test]
fn a_damaged_history_is_told_at_every_start_until_it_is_copied() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let file = |name: &str| {
        let from = dir.path().join(name);
        drop(Store::open(&from).unwrap());
        from
    };
    file("clips.db.damaged-900");
    let newest = file("clips.db.damaged-1000");
    fs::write(dir.path().join("clips.db.damaged-1000-wal"), "").unwrap();
    file("clips.db.kept-950");
    file("other.db.damaged-2000");
    let told = || Store::open(&path).unwrap().recovered_from;
    // The first start ended before it had made a new history.
    assert_eq!(told(), Some(newest.clone()));
    assert_eq!(told(), Some(newest.clone()));
    // It ended when SQLite had made the file and nothing in it.
    for ending in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(dir.path().join(format!("clips.db{ending}")));
    }
    let side = rusqlite::Connection::open(&path).unwrap();
    side.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; PRAGMA journal_mode = WAL")
        .unwrap();
    drop(side);
    assert!(fs::metadata(&path).unwrap().len() > 0);
    assert_eq!(told(), Some(newest.clone()));

    let mut store = Store::open(&path).unwrap().store;
    let mut rescue = Rescue::open(&newest, &store).unwrap();
    while rescue.step(&mut store).unwrap() {}
    drop(store);
    assert_eq!(told(), None);

    // The person asked for this one.
    Store::set_aside(&path).unwrap();
    assert_eq!(told(), None);
}

#[test]
fn a_damaged_history_is_told_until_its_files_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    drop(Store::open(&path).unwrap());
    let mut damaged = fs::read(&path).unwrap();
    damaged[100..4096].fill(0xa5);
    fs::write(&path, &damaged).unwrap();
    // Set aside by a clock that was ahead, and done with.
    fs::write(dir.path().join("clips.db.damaged-4099680000000"), "").unwrap();

    let kept = Store::open(&path).unwrap().recovered_from.unwrap();
    assert!(fs::read(&kept).unwrap() == damaged);
    assert_eq!(
        Store::open(&path).unwrap().recovered_from,
        Some(kept.clone())
    );
    Store::delete_set_aside(&kept).unwrap();
    assert_eq!(Store::open(&path).unwrap().recovered_from, None);
}

#[test]
fn an_empty_file_starts_a_new_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    fs::write(&path, b"").unwrap();
    let mut opened = Store::open(&path).unwrap();
    assert!(opened.recovered_from.is_none());
    opened.store.add(&text("fresh", 1)).unwrap();
    assert_eq!(previews(&opened.store, 10), ["fresh"]);
}

fn files_in(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let files = fs::read_dir(dir).unwrap().map(|e| {
        let e = e.unwrap();
        let name = e.file_name().into_string().unwrap();
        (name, fs::read(e.path()).unwrap())
    });
    files.collect()
}

// Histories that are not plain SQLite files, and a log that SQLite would replay
// into them.
fn histories_to_leave_alone() -> ([(&'static str, Vec<u8>); 3], Vec<u8>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    store.add(&text("in the log", 1)).unwrap();
    let log = fs::read(dir.path().join("clips.db-wal")).unwrap();
    assert!(!log.is_empty());
    let mut changed = fs::read(&path).unwrap();
    changed[0] ^= 1;
    let random: Vec<u8> = (0..8192u32).map(|i| (i * 7919 % 251) as u8).collect();
    let short = random[..10].to_vec();
    let histories = [
        ("random bytes", random),
        ("ten bytes", short),
        ("one changed byte", changed),
    ];
    (histories, log)
}

#[test]
fn a_history_that_is_not_plain_is_left_alone() {
    let (histories, log) = histories_to_leave_alone();
    for (what, history) in histories {
        for with_log in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("clips.db");
            fs::write(&path, &history).unwrap();
            fs::write(dir.path().join("clips.db.key"), b"wrapped key").unwrap();
            if with_log {
                fs::write(dir.path().join("clips.db-wal"), &log).unwrap();
            }
            let before = files_in(dir.path());

            let result = Store::open(&path).map(|opened| opened.recovered_from);
            let names: Vec<String> = files_in(dir.path()).into_keys().collect();
            assert!(
                matches!(result, Err(Error::NotPlain)),
                "{what}, log {with_log}: {result:?}, {names:?}"
            );
            assert_eq!(
                result.unwrap_err().to_string(),
                "the history is encrypted or was changed by something else, and was left alone"
            );
            assert!(
                files_in(dir.path()) == before,
                "{what}, log {with_log}: {names:?}"
            );
        }
    }
}

#[test]
fn a_history_set_aside_on_request_keeps_its_key_and_log() {
    let (histories, log) = histories_to_leave_alone();
    for (what, history) in histories {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        fs::write(&path, &history).unwrap();
        fs::write(dir.path().join("clips.db.key"), b"wrapped key").unwrap();
        fs::write(dir.path().join("clips.db-wal"), &log).unwrap();

        let kept = Store::set_aside(&path).unwrap();
        let name = kept.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(name.starts_with("clips.db.kept-"), "{name}");
        let mut opened = Store::open(&path).unwrap();
        assert!(opened.recovered_from.is_none());
        opened.store.add(&text("fresh", 1)).unwrap();
        assert_eq!(previews(&opened.store, 10), ["fresh"]);
        drop(opened);

        let files = files_in(dir.path());
        let expected = BTreeMap::from([
            ("clips.db".to_owned(), files["clips.db"].clone()),
            (name.clone(), history),
            (format!("{name}-wal"), log.clone()),
            (format!("{name}.key"), b"wrapped key".to_vec()),
        ]);
        assert!(files == expected, "{what}: {:?}", files.keys());
    }
}

// Without this lock another program can take itself for the last one that uses
// the history, and delete its log.
#[cfg(target_os = "linux")]
#[test]
fn opening_twice_keeps_the_lock_on_the_file() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    store.add(&text("first", 1)).unwrap();
    let inode = format!(":{} ", fs::metadata(&path).unwrap().ino());
    // The list is of the whole system, and a line can be missing from it or be
    // there twice when another program takes or drops a lock while it is read.
    let locked = || (0..20).any(|_| fs::read_to_string("/proc/locks").unwrap().contains(&inode));
    assert!(locked());
    let _second = Store::open(&path).unwrap().store;
    assert!(locked(), "after opening it again");
}

// The files of a history with a clip that is only in its log.
fn files_of_a_history() -> [(&'static str, Vec<u8>); 4] {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    store.add(&text("in the log", 1)).unwrap();
    let files = files_in(dir.path());
    [
        ("", files["clips.db"].clone()),
        ("-wal", files["clips.db-wal"].clone()),
        (".key", b"wrapped key".to_vec()),
        ("-journal", b"journal".to_vec()),
    ]
}

#[test]
fn a_crash_while_a_history_is_set_aside_loses_nothing() {
    let files = files_of_a_history();
    // The files are renamed in this order, and back again if one fails.
    for moved in 1..files.len() {
        let dir = tempfile::tempdir().unwrap();
        for (i, (ending, bytes)) in files.iter().enumerate() {
            let name = if i < moved {
                "clips.db.kept-1"
            } else {
                "clips.db"
            };
            fs::write(dir.path().join(format!("{name}{ending}")), bytes).unwrap();
        }
        let mut opened = Store::open(&dir.path().join("clips.db")).unwrap();
        assert!(opened.recovered_from.is_none());
        assert!(opened.store.recent(10, None).unwrap().is_empty());
        opened.store.add(&text("fresh", 1)).unwrap();
        drop(opened);

        let after = files_in(dir.path());
        for (ending, bytes) in &files {
            let kept = after
                .iter()
                .any(|(name, b)| name != &format!("clips.db{ending}") && b == bytes);
            assert!(
                kept,
                "{moved} moved: {ending:?} is gone, {:?}",
                after.keys()
            );
        }
    }
}

#[test]
fn a_crash_while_a_history_is_set_aside_leaves_its_files_together() {
    let files = files_of_a_history();
    let now = std::time::SystemTime::now();
    let ms = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    for moved in 1..files.len() {
        // The second one was set aside before the log was last written, so the
        // log belongs to a history that something else has removed.
        for (aside, together) in [(ms + 60_000, true), (ms - 60_000, false)] {
            let dir = tempfile::tempdir().unwrap();
            let aside = format!("clips.db.damaged-{aside}");
            for (i, (ending, bytes)) in files.iter().enumerate() {
                let name = if i < moved { &aside } else { "clips.db" };
                fs::write(dir.path().join(format!("{name}{ending}")), bytes).unwrap();
            }
            let opened = Store::open(&dir.path().join("clips.db")).unwrap();
            assert_eq!(opened.recovered_from, Some(dir.path().join(&aside)));
            drop(opened);
            let after = files_in(dir.path());
            for (ending, bytes) in &files[moved..] {
                let there = after.get(&format!("{aside}{ending}")) == Some(bytes);
                assert_eq!(there, together, "{moved} moved: {ending}");
            }
        }
    }
}

#[test]
fn a_history_set_aside_by_a_clock_that_was_ahead_gets_no_files_of_another() {
    let files = files_of_a_history();
    let now = std::time::SystemTime::now();
    let ms = now
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let dir = tempfile::tempdir().unwrap();
    // The clock is right again for the second one, but its name comes after the first.
    let [ahead, last] = [0, 1].map(|i| format!("clips.db.kept-{}", ms + 3_600_000 + i));
    drop(Store::open(&dir.path().join(&ahead)).unwrap());
    // The crash came when only the history itself had its new name.
    for (ending, bytes) in &files {
        let name = if ending.is_empty() { &last } else { "clips.db" };
        fs::write(dir.path().join(format!("{name}{ending}")), bytes).unwrap();
    }
    drop(Store::open(&dir.path().join("clips.db")).unwrap());
    let after = files_in(dir.path());
    for (ending, bytes) in &files {
        assert_eq!(after.get(&format!("{last}{ending}")), Some(bytes));
        let is_history = ending.is_empty();
        assert_eq!(after.contains_key(&format!("{ahead}{ending}")), is_history);
    }
}

#[test]
fn a_history_of_which_only_the_key_is_left_can_be_set_aside() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let nothing = Store::set_aside(&path);
    assert!(
        matches!(&nothing, Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound),
        "{nothing:?}"
    );
    for ending in [".key", "-wal"] {
        fs::write(dir.path().join(format!("clips.db{ending}")), ending).unwrap();
    }
    let kept = Store::set_aside(&path).unwrap();
    let name = kept.file_name().unwrap().to_str().unwrap();
    let expected = [".key", "-wal"].map(|e| (format!("{name}{e}"), e.as_bytes().to_vec()));
    assert_eq!(files_in(dir.path()), BTreeMap::from(expected));
    Store::delete_set_aside(&kept).unwrap();
    assert!(files_in(dir.path()).is_empty());
}

#[test]
fn a_history_emptied_by_something_else_leaves_its_log_and_key() {
    let [_, log, key, _] = files_of_a_history();
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("clips.db"), b"").unwrap();
    for (ending, bytes) in [&log, &key] {
        fs::write(dir.path().join(format!("clips.db{ending}")), bytes).unwrap();
    }
    drop(Store::open(&dir.path().join("clips.db")).unwrap());
    let after = files_in(dir.path());
    for (ending, bytes) in [log, key] {
        let kept = after
            .iter()
            .find(|(name, _)| name.contains(".left-") && name.ends_with(ending));
        assert!(kept.is_some_and(|k| *k.1 == bytes), "{:?}", after.keys());
    }
}

// Puts other bytes at the start of the first page in a log and corrects its
// checksums, so that SQLite takes the page over as it is.
fn encrypt_first_page(log: &mut [u8]) {
    let word = |b: &[u8]| u32::from_le_bytes(b.try_into().unwrap());
    let sum = |mut s: [u32; 2], bytes: &[u8]| {
        for pair in bytes.as_chunks::<8>().0 {
            s[0] = s[0].wrapping_add(word(&pair[..4])).wrapping_add(s[1]);
            s[1] = s[1].wrapping_add(word(&pair[4..])).wrapping_add(s[0]);
        }
        s
    };
    let (header, frames) = log.split_at_mut(32);
    assert_eq!(header[..4], [0x37, 0x7f, 0x06, 0x82]);
    let mut s = sum([0, 0], &header[..24]);
    for frame in frames.as_chunks_mut::<{ 24 + 4096 }>().0 {
        if frame[..4] == [0, 0, 0, 1] {
            frame[24..40].fill(0xe5);
        }
        s = sum(sum(s, &frame[..8]), &frame[24..]);
        frame[16..20].copy_from_slice(&s[0].to_be_bytes());
        frame[20..24].copy_from_slice(&s[1].to_be_bytes());
    }
}

#[test]
fn a_file_that_turns_out_to_be_encrypted_is_not_set_aside() {
    let [(_, history), (_, mut log), ..] = files_of_a_history();
    encrypt_first_page(&mut log);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    fs::write(&path, &history).unwrap();
    fs::write(dir.path().join("clips.db-wal"), &log).unwrap();

    // It starts like a plain file until SQLite closes it and copies the log.
    let result = Store::open(&path).map(|opened| opened.recovered_from);
    assert!(matches!(result, Err(Error::NotPlain)), "{result:?}");
    assert_eq!(files_in(dir.path()).keys().next().unwrap(), "clips.db");
}

#[test]
fn setting_aside_never_replaces_an_earlier_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    // Many of these fall into the same millisecond.
    for i in 0..200 {
        fs::write(&path, format!("history {i}")).unwrap();
        Store::set_aside(&path).unwrap();
    }
    assert_eq!(files_in(dir.path()).len(), 200);
}

#[test]
fn locked_is_an_error_not_a_reset() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let holder = rusqlite::Connection::open(&path).unwrap();
    holder
        .execute_batch(
            "PRAGMA locking_mode=EXCLUSIVE; CREATE TABLE t(x); INSERT INTO t VALUES (1);",
        )
        .unwrap();
    let before = fs::read(&path).unwrap();

    assert!(Store::open(&path).err().unwrap().may_pass());

    let after = fs::read(&path).unwrap();
    assert_eq!(before, after);
    let files = fs::read_dir(dir.path()).unwrap().count();
    drop(holder);
    assert!(files <= 2, "no damaged copy may be made");
}

#[test]
fn a_file_that_can_only_be_read_is_not_opened() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    drop(Store::open(&path).unwrap());
    // Stands in for a program that lets others read the file and not write it.
    let path = path.to_str().unwrap().replace('\\', "/");
    let uri = format!("file:///{}?mode=ro", path.trim_start_matches('/'));
    let error = Store::open(Path::new(&uri)).err().unwrap();
    assert!(error.may_pass() && !error.is_locked());
}

#[test]
fn a_file_that_cannot_be_looked_at_is_an_error_that_may_pass() {
    let dir = tempfile::tempdir().unwrap();
    // Stands in for a program that has the file for itself.
    assert!(Store::open(dir.path()).err().unwrap().may_pass());
}

#[test]
fn an_add_does_not_have_to_wait_for_another_writer() {
    let one = text("one", 1);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = Instant::now();
    let error = store.try_add(&one, &one.hash()).unwrap_err();
    assert!(error.may_pass() && error.is_locked());
    assert!(start.elapsed() < Duration::from_secs(1));
    // The next one waits again.
    assert!(store.add(&one).is_err());
    assert!(start.elapsed() > Duration::from_secs(2));
    other.execute_batch("COMMIT").unwrap();
    store.try_add(&one, &one.hash()).unwrap();
}

#[test]
fn newer_schema_is_an_error_not_damage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    drop(Store::open(&path).unwrap());
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    drop(conn);

    let err = Store::open(&path).err().expect("must refuse");
    assert!(matches!(err, Error::NewerSchema { found: 99, .. }), "{err}");
    assert!(!err.may_pass());
    assert!(
        !fs::read_dir(dir.path()).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains("damaged"))
    );
}

#[test]
fn a_newer_layout_that_cannot_be_read_is_not_damage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    store.add(&text("precious", 1)).unwrap();
    drop(store);
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch(
        "CREATE TABLE later (x);
         PRAGMA writable_schema = ON;
         UPDATE sqlite_schema SET sql = 'CREATE TABLE later (x) NEWWORD' WHERE name = 'later';
         PRAGMA user_version = 99;",
    )
    .unwrap();
    drop(conn);
    let before = files_in(dir.path());

    let result = Store::open(&path).map(|opened| opened.recovered_from);
    assert!(
        matches!(result, Err(Error::NewerSchema { found: 99, .. })),
        "{result:?}"
    );
    assert!(files_in(dir.path()) == before);
}

#[test]
fn deleting_gives_space_back_in_steps() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let big = Capture {
        formats: vec![Format {
            name: "win:Big".into(),
            data: vec![7; 16 * 1024 * 1024],
        }],
        source_app: None,
        at: 1,
        origin: Origin::default(),
    };
    let id = new_id(store.add(&big).unwrap());
    store.delete_now(&[id]).unwrap();
    let side = rusqlite::Connection::open(&path).unwrap();
    let free = || -> i64 {
        side.query_row("PRAGMA freelist_count", [], |r| r.get(0))
            .unwrap()
    };

    // The first step sees that nothing of it is in the search index.
    assert_eq!(store.compact(200).unwrap(), CleanUp::More);
    // 4,096 pages, 200 at a time.
    let before = free();
    assert_eq!(store.compact(200).unwrap(), CleanUp::More);
    assert_eq!(before - free(), 200);
    let steps = compact_all(&mut store);
    assert!((15..40).contains(&steps), "cleared in {steps} steps");
    let size = fs::metadata(&path).unwrap().len();
    assert!(size < 256 * 1024, "{size} bytes left");
}

#[test]
fn deleting_a_large_clip_does_not_write_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let mut big = text("", 1);
    big.formats[0].name = "win:Big".into();
    big.formats[0].data = b"qjzxkwvq".repeat(2 << 20);
    let id = new_id(store.add(&big).unwrap());
    store.add(&text("stays", 2)).unwrap();
    let side = rusqlite::Connection::open(&path).unwrap();
    side.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();

    store.delete_now(&[id]).unwrap();
    let wal = fs::metadata(dir.path().join("clips.db-wal")).unwrap().len();
    assert!(wal < 2 << 20, "deleting 16 MiB wrote {wal} bytes");

    // Its bytes may stay on free pages, but not once the clean-up is done.
    assert_eq!(store.compact(0).unwrap(), CleanUp::More);
    assert_eq!(
        store.compact(0).unwrap(),
        CleanUp::More,
        "zero pages must leave work"
    );
    compact_all(&mut store);
    assert!(!contains(&disk_bytes(&path), b"qjzxkwvq"));
}

#[test]
fn emptying_a_buffer_with_a_large_image_does_not_write_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let image = Format {
        name: "image/png".into(),
        data: vec![7; 16 << 20],
    };
    store.set_buffer(1, &[image]).unwrap();
    let side = rusqlite::Connection::open(&path).unwrap();
    side.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    store.set_buffer(1, &[]).unwrap();
    let wal = fs::metadata(dir.path().join("clips.db-wal")).unwrap().len();
    assert!(wal < 2 << 20, "emptying 16 MiB wrote {wal} bytes");
}

#[test]
fn clip_ids_are_never_reused() {
    let mut store = Store::in_memory().unwrap();
    let a = new_id(store.add(&text("a", 1)).unwrap());
    let b = new_id(store.add(&text("b", 2)).unwrap());
    store.delete_now(&[b]).unwrap();
    let c = new_id(store.add(&text("c", 3)).unwrap());
    assert!(c.0 > b.0 && b.0 > a.0, "{a:?} {b:?} {c:?}");
}

fn compact_all(store: &mut Store) -> usize {
    let (steps, end) = compact_to_the_end(store);
    assert_eq!(end, CleanUp::Done);
    steps
}

fn compact_to_the_end(store: &mut Store) -> (usize, CleanUp) {
    for steps in 1..5000 {
        let step = store.compact(200).unwrap();
        if matches!(step, CleanUp::Done | CleanUp::Damaged) {
            assert_eq!(store.is_damaged().unwrap(), step == CleanUp::Damaged);
            return (steps, step);
        }
    }
    panic!("the clean-up never ends");
}

// Deleted text in these tests has letters outside ASCII. The index stores three
// letters at a time, and three bytes of ASCII also turn up by chance, for
// example among the numbers in its pages.
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn disk_bytes(path: &Path) -> Vec<u8> {
    let mut all = fs::read(path).unwrap();
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    all.extend(fs::read(wal).unwrap_or_default());
    all
}

#[test]
fn deleted_text_leaves_the_disk_after_compact() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let marker = "жщъэюя-secret";
    let mut body = format!("password is {marker} ");
    body.push_str(&"lorem ipsum dolor sit amet ".repeat(400));
    let doomed = new_id(store.add(&text(&body, 1)).unwrap());
    for i in 0..30 {
        store
            .add(&text(&format!("filler clip number {i} lorem ipsum"), 2 + i))
            .unwrap();
    }
    let probes = ["жщъэюя-secret", "жщъ", "щъэ"].map(str::as_bytes);
    let before = disk_bytes(&path);
    for p in probes {
        assert!(contains(&before, p), "probe must be visible before delete");
    }

    store.delete_now(&[doomed]).unwrap();
    compact_all(&mut store);

    let after = disk_bytes(&path);
    for p in probes {
        let shown = String::from_utf8_lossy(p).into_owned();
        assert!(!contains(&after, p), "{shown} is still on disk");
    }
}

#[test]
fn a_clip_that_moved_before_it_was_deleted_leaves_the_disk_too() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = filled_store(&path, 300);
    let id = new_id(store.add(&text("жщъэюя", 1000)).unwrap());
    for i in 0..3 {
        store.add(&text(&filler(1000 + i), 1001)).unwrap();
        store.touch(id, 1002).unwrap();
        store.add(&text(&filler(2000 + i), 1003)).unwrap();
        store.add(&text("жщъэюя", 1004)).unwrap();
    }
    assert_eq!(hits(&store, "жщъэюя"), 1);
    store.delete_now(&[id]).unwrap();
    compact_all(&mut store);
    assert!(!contains(&disk_bytes(&path), "жщъ".as_bytes()));
}

#[test]
fn clips_that_move_during_the_clean_up_do_not_keep_it_going() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = filled_store(&path, 600);
    let doomed = new_id(store.add(&text("жщъэюя", 1000)).unwrap());
    let ids: Vec<ClipId> = store
        .recent(600, Some(500))
        .unwrap()
        .iter()
        .map(|r| r.id)
        .collect();
    store.delete_now(&[doomed]).unwrap();
    let mut steps = 0;
    while store.compact(200).unwrap() != CleanUp::Done {
        store.touch(ids[steps % ids.len()], 2000).unwrap();
        assert_eq!(index_state(&path), None, "a whole index was taken apart");
        steps += 1;
        assert!(steps < 1000, "the clean-up never ends");
    }
    assert!(steps > 10, "the index was rewritten in {steps} steps");
    assert!(!contains(&disk_bytes(&path), "жщъ".as_bytes()));
    assert_index_is_whole(&path, "filler", 600);
}

#[test]
fn an_index_that_many_clips_have_moved_in_is_merged_when_idle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = filled_store(&path, 600);
    let side = rusqlite::Connection::open(&path).unwrap();
    let count = |sql: &str| -> i64 { side.query_row(sql, [], |r| r.get(0)).unwrap() };
    let marks = || count("SELECT count(*) FROM clip_text_data WHERE id >= 1 << 53");
    let ids: Vec<ClipId> = (1..=600).map(ClipId).collect();
    for id in &ids[..300] {
        store.touch(*id, 1000).unwrap();
    }
    assert!(compact_all(&mut store) <= 2, "merged for a few marks");
    assert!(marks() > 0);
    for id in &ids[300..] {
        store.touch(*id, 1000).unwrap();
    }
    assert!(compact_all(&mut store) > 10);
    assert_eq!(marks(), 0);
    let segments = count("SELECT count(DISTINCT segid) FROM clip_text_idx");
    assert_eq!(segments, 1);
    assert_index_is_whole(&path, "filler", 600);
    assert_eq!(store.compact(200).unwrap(), CleanUp::Done);
}

#[test]
fn a_place_taken_again_during_the_rebuild_is_indexed_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = filled_store(&path, 20);
    break_index(&path, BROKEN_INDEX[0]);
    assert_eq!(hits(&store, "filler"), 20);
    while index_state(&path) != Some(21) {
        assert_eq!(store.compact(200).unwrap(), CleanUp::More);
    }
    // Now the index is empty and nothing is back in it.
    let newest = store.recent(1, None).unwrap().remove(0);
    store.delete_now(&[newest.id]).unwrap();
    let id = new_id(store.add(&text("filler жщъэюя", 100)).unwrap());
    assert_eq!(store.recent(1, None).unwrap()[0].seq, newest.seq);
    compact_all(&mut store);
    assert_index_is_whole(&path, "filler", 20);

    // A second copy in the index would outlive the clip.
    store.delete_now(&[id]).unwrap();
    assert_eq!(hits(&store, "жщъэюя"), 0);
    compact_all(&mut store);
    assert_index_is_whole(&path, "filler", 19);
    assert!(!contains(&disk_bytes(&path), "жщъ".as_bytes()));
}

#[test]
fn deleted_text_is_not_left_behind_the_end_of_a_new_one() {
    type Replace = fn(&mut Store, ClipId, &str);
    let edit: Replace = |s, id, next| {
        s.set_text(id, next).unwrap();
    };
    let copy_another: Replace = |s, id, next| {
        s.delete_now(&[id]).unwrap();
        s.add(&text(next, 9)).unwrap();
    };
    for (what, replace) in [("edit", edit), ("copy another", copy_another)] {
        for size in (5_000..45_000).step_by(3_400) {
            for less in [300, 1_500, 3_000] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("clips.db");
                let mut store = filled_store(&path, 5);
                let id = new_id(store.add(&text(&"SECRET ".repeat(size / 7), 8)).unwrap());
                replace(&mut store, id, &"other ".repeat((size - less) / 6));
                compact_all(&mut store);
                let there = contains(&disk_bytes(&path), b"SECRET");
                assert!(!there, "{what}: {size} characters, then {less} less");
            }
        }
    }
}

#[test]
fn a_pending_clean_up_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let id = new_id(store.add(&text("ζφωξψχ-gone ζφωξψχ-gone", 1)).unwrap());
    store.add(&text("stays", 2)).unwrap();
    store.delete_now(&[id]).unwrap();
    drop(store);

    let mut store = Store::open(&path).unwrap().store;
    assert_eq!(
        store.compact(200).unwrap(),
        CleanUp::More,
        "work must be left"
    );
    compact_all(&mut store);
    let after = disk_bytes(&path);
    assert!(!contains(&after, "ζφω".as_bytes()));
    assert!(!contains(&after, "φωξ".as_bytes()));
}

// Enough different text that the search index takes many steps to rewrite.
fn filler(i: u64) -> String {
    let mut n = i.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut out = format!("filler {i}");
    for _ in 0..40 {
        n ^= n << 13;
        n ^= n >> 7;
        n ^= n << 17;
        out.push_str(&format!(" {:x}", n >> 24));
    }
    out
}

fn filled_store(path: &Path, clips: u64) -> Store {
    let mut store = Store::open(path).unwrap().store;
    for i in 0..clips {
        store.add(&text(&filler(i), i as i64)).unwrap();
    }
    store
}

fn hits(store: &Store, word: &str) -> usize {
    let q = Query::parse(word, 0, 0).unwrap();
    store.search(&q, 100).unwrap().len()
}

fn cut_short(store: &Store, word: &str) -> bool {
    let q = Query::parse(word, 0, 0).unwrap();
    store.search_report(&q, 1000).unwrap().cut_short
}

#[test]
fn clean_up_leaves_room_for_adds_and_deletes_between_steps() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = filled_store(&path, 600);
    let first = new_id(store.add(&text("жщъэюя-first", 1000)).unwrap());
    let second = new_id(store.add(&text("ζφωξψχ-second", 1001)).unwrap());
    // The index is one large segment once its oldest clip is cleaned up.
    let oldest = store.recent(1, Some(2)).unwrap()[0].id;
    store.delete_now(&[oldest]).unwrap();
    compact_all(&mut store);

    let mut other = Store::open(&path).unwrap().store;
    store.delete_now(&[first]).unwrap();
    let mut steps = 0;
    while store.compact(200).unwrap() != CleanUp::Done {
        steps += 1;
        assert!(steps < 1000, "adds keep the clean-up from finishing");
        let word = format!("between-{steps}-");
        other.add(&text(&word, 2000 + steps)).unwrap();
        assert_eq!(hits(&store, &word), 1);
        assert_eq!(hits(&store, "filler").min(1), 1);
        assert_eq!(index_state(&path), None, "a whole index was taken apart");
        if steps == 5 {
            other.delete_now(&[second]).unwrap();
        }
    }
    assert!(steps > 10, "the index was rewritten in {steps} steps");

    let after = disk_bytes(&path);
    for p in ["жщъ", "щъэ", "ζφω", "φωξ"].map(str::as_bytes) {
        let shown = String::from_utf8_lossy(p).into_owned();
        assert!(!contains(&after, p), "{shown} is still on disk");
    }
    assert_eq!(hits(&store, &filler(7)), 1);
    assert_eq!(hits(&store, "between-3-"), 1);
}

#[test]
fn one_compact_step_writes_little() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    // The oldest clip, so the largest segment of the index is rewritten.
    let mut store = Store::open(&path).unwrap().store;
    let id = new_id(store.add(&text("жщъэюя", 0)).unwrap());
    drop(store);
    let mut store = filled_store(&path, 1500);
    store.delete_now(&[id]).unwrap();

    // The log is emptied before each step and a reader keeps it from being
    // truncated after, so its size is what the step wrote.
    let side = rusqlite::Connection::open(&path).unwrap();
    let wal = dir.path().join("clips.db-wal");
    let limit = 300 * 4096;
    let mut steps = 0;
    loop {
        side.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); BEGIN; SELECT count(*) FROM clips;")
            .unwrap();
        let more = store.compact(u32::MAX).unwrap() != CleanUp::Done;
        side.execute_batch("COMMIT").unwrap();
        let wrote = fs::metadata(&wal).unwrap().len();
        if !more || wrote == 0 {
            break;
        }
        assert!(wrote < limit, "a step wrote {wrote} bytes");
        steps += 1;
        assert!(steps < 1000, "the clean-up never ends");
    }
    assert!(steps > 10, "the index was rewritten in {steps} steps");
    compact_all(&mut store);
    assert!(!contains(&disk_bytes(&path), "жщъ".as_bytes()));
}

#[test]
fn an_add_during_the_clean_up_does_not_do_its_work() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = filled_store(&path, 1500);
    let mut other = Store::open(&path).unwrap().store;
    let old = store.recent(1, Some(100)).unwrap()[0].id;
    store.delete_now(&[old]).unwrap();

    let side = rusqlite::Connection::open(&path).unwrap();
    let wal = dir.path().join("clips.db-wal");
    let mut i = 5000;
    while store.compact(200).unwrap() != CleanUp::Done {
        side.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        let long: String = (i..i + 10).map(filler).collect();
        other.add(&text(&long, i as i64)).unwrap();
        let pages = fs::metadata(&wal).unwrap().len() / 4096;
        assert!(pages < 130, "add {i} wrote {pages} pages");
        assert_eq!(index_state(&path), None, "a whole index was taken apart");
        i += 1;
        assert!(i < 6000, "the clean-up never ends");
    }
    assert!(i > 5010);
}

#[test]
fn clearing_a_history_takes_its_index_apart_in_small_steps() {
    for with_undo in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = filled_store(&path, 1500);
        let all: Vec<ClipId> = store
            .recent(1500, None)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        if with_undo {
            store.set_keep(&[all[0]], true).unwrap();
            assert_eq!(store.clear_history().unwrap(), 1499);
            store.end_undo().unwrap();
        } else {
            store.delete_now(&all[1..]).unwrap();
        }

        let side = rusqlite::Connection::open(&path).unwrap();
        let rows = || -> i64 {
            side.query_row("SELECT count(*) FROM clip_text_data", [], |r| r.get(0))
                .unwrap()
        };
        let mut before = rows();
        let mut fewer = |what: &str| {
            let gone = before - rows();
            assert!(gone < 100, "{what} went through {gone} rows");
            before -= gone;
        };
        while store.purge_deleted(0).unwrap() {
            fewer("a step of the purge");
        }
        // An `add` must not do it all at once either.
        store.add(&text("filler new", 2000)).unwrap();
        fewer("an add");
        let mut steps = 0;
        while store.compact(200).unwrap() != CleanUp::Done {
            fewer("a step");
            steps += 1;
            assert!(steps < 1000, "the clean-up never ends");
            assert_eq!(hits(&store, "filler"), 2);
        }
        assert_index_is_whole(&path, "filler", 2);
        assert!(!contains(&disk_bytes(&path), b"filler 7 "));
    }
}

#[test]
fn adds_with_a_clean_up_that_nobody_does_stay_small() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = filled_store(&path, 20);
    store.delete_now(&[ClipId(1)]).unwrap();

    let side = rusqlite::Connection::open(&path).unwrap();
    let wal = dir.path().join("clips.db-wal");
    let mut most = 0;
    for i in 1..300 {
        side.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        let long: String = (i * 100..i * 100 + 10).map(filler).collect();
        store.add(&text(&long, i as i64)).unwrap();
        most = most.max(fs::metadata(&wal).unwrap().len() / 4096);
    }
    assert!(most < 150, "one add wrote {most} pages");
    compact_all(&mut store);
    assert_index_is_whole(&path, "filler", 318);
}

#[test]
fn no_add_merges_much_of_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    // Each clean-up leaves the index a level higher, and FTS5 lets one insert
    // merge 64 pages for every level.
    for i in 0..70 {
        let id = new_id(store.add(&text(&format!("short {i}"), i)).unwrap());
        store.delete_now(&[id]).unwrap();
        compact_all(&mut store);
    }

    let side = rusqlite::Connection::open(&path).unwrap();
    let wal = dir.path().join("clips.db-wal");
    let mut most = 0;
    for i in 0..1300 {
        if i >= 700 {
            side.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                .unwrap();
        }
        store.add(&text(&filler(i), i as i64)).unwrap();
        if i >= 700 {
            most = most.max(fs::metadata(&wal).unwrap().len() / 4096);
        }
    }
    assert!(most < 150, "one add wrote {most} pages");

    // Merging in small pieces still has to keep up with the clips.
    let segments: i64 = side
        .query_row("SELECT count(DISTINCT segid) FROM clip_text_idx", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(segments < 40, "{segments} segments");
}

#[test]
fn long_gaps_take_no_room_in_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let gap = " ".repeat(100_000);
    store
        .add(&text(&format!("left{gap}right one gap\n\n\nnext"), 1))
        .unwrap();
    let side = rusqlite::Connection::open(&path).unwrap();
    let size: i64 = side
        .query_row("SELECT sum(length(block)) FROM clip_text_data", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(size < 10_000, "{size} bytes of index");

    for found in ["left right", "right one", "gap next"] {
        assert_eq!(hits(&store, found), 1, "{found}");
    }
}

#[test]
fn thousands_of_clean_ups_do_not_break_the_index() {
    let mut store = Store::in_memory().unwrap();
    let ids: Vec<ClipId> = (0..2060)
        .map(|i| new_id(store.add(&text(&format!("clip {i}"), i)).unwrap()))
        .collect();
    // FTS5 cannot read an index with more than 2,000 levels, and rewriting a
    // single segment puts it one level higher.
    for id in &ids[..2050] {
        store.delete_now(&[*id]).unwrap();
        compact_all(&mut store);
    }
    new_id(store.add(&text("one more", 3000)).unwrap());
    assert_eq!(hits(&store, "one more"), 1);
    assert_eq!(hits(&store, "clip 2055"), 1);
}

// Both make `add` fail: a structure record with more levels than FTS5 reads,
// and one that says the index is empty while its pages are still there.
const BROKEN_INDEX: [&str; 2] = ["x'00000000ff0000018f51000000'", "zeroblob(9)"];

fn break_index(path: &Path, record: &str) {
    let side = rusqlite::Connection::open(path).unwrap();
    let changed = side
        .execute(
            &format!("UPDATE clip_text_data SET block = {record} WHERE id = 10"),
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
}

fn assert_index_is_whole(path: &Path, word: &str, clips: i64) {
    let side = rusqlite::Connection::open(path).unwrap();
    let count = |sql: &str| -> i64 { side.query_row(sql, [], |r| r.get(0)).unwrap() };
    let indexed = count("SELECT count(*) FROM clip_text_docsize");
    assert_eq!(indexed, clips, "clips in the index");
    let found = count(&format!(
        "SELECT count(*) FROM clip_text WHERE clip_text MATCH '{word}'"
    ));
    assert_eq!(found, clips, "clips the index finds");
    let work = "SELECT count(*) FROM meta WHERE key <> 'marks'";
    assert_eq!(count(work), 0, "work left");
    assert_index_follows_the_list(path);
}

// Each clip with text has its place in the list as its number in the index.
fn assert_index_follows_the_list(path: &Path) {
    let side = rusqlite::Connection::open(path).unwrap();
    let list = |sql: &str| -> Vec<i64> {
        let mut stmt = side.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(|r| r.unwrap()).collect()
    };
    let indexed = list("SELECT id FROM clip_text_docsize ORDER BY id");
    assert_eq!(indexed, list("SELECT seq FROM clips ORDER BY seq"));
}

#[test]
fn whatever_moves_a_clip_moves_its_text_in_the_index() {
    type Work = fn(&mut Store, [ClipId; 3]);
    let moves: [(&str, Work); 6] = [
        ("paste", |s, [old, ..]| s.touch(old, 50).unwrap()),
        ("copy again", |s, _| {
            let copied = s.add(&text("old words", 51)).unwrap();
            assert!(matches!(copied, Added::Moved(_)));
        }),
        ("received again", |s, _| {
            let copied = s.add_received(&text("old words", 51), "far").unwrap();
            assert!(matches!(copied, Added::Moved(_)));
        }),
        ("copy a deleted one", |s, [old, ..]| {
            s.delete(&[old]).unwrap();
            s.add(&text("old words", 51)).unwrap();
        }),
        ("one text for two", |s, [old, _, new]| {
            assert_eq!(s.set_text(new, "old words").unwrap(), old);
            s.add(&text("new words", 51)).unwrap();
        }),
        ("one cleaned text for two", |s, [old, _, new]| {
            s.set_title(new, Some("a name")).unwrap();
            assert_eq!(s.set_text(new, "old words").unwrap(), old);
            s.add(&text("new words", 51)).unwrap();
            assert_eq!(hits(s, "a name"), 1);
        }),
    ];
    for (name, work) in moves {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = Store::open(&path).unwrap().store;
        let ids = ["old words", "middle words", "new words"]
            .map(|words| new_id(store.add(&text(words, 1)).unwrap()));
        work(&mut store, ids);
        assert_index_follows_the_list(&path);
        assert_eq!(hits(&store, "words"), 3, "{name}");
        for words in ["old words", "middle words", "new words"] {
            let q = Query::parse(words, 0, 0).unwrap();
            let found = store.search(&q, 10).unwrap();
            assert_eq!(found.len(), 1, "{name}: {words}");
            assert_eq!(found[0].preview, words, "{name}");
        }
    }
}

#[test]
fn a_damaged_index_loses_no_clip_and_is_rebuilt() {
    for record in BROKEN_INDEX {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = Store::open(&path).unwrap().store;
        let doomed = new_id(store.add(&text("filler жщъэюя", 0)).unwrap());
        drop(store);
        let mut store = filled_store(&path, 40);
        break_index(&path, record);

        new_id(store.add(&text("filler new", 100)).unwrap());
        new_id(store.add(&text("filler newer", 101)).unwrap());
        assert_eq!(previews(&store, 1), ["filler newer"]);
        // Nothing is missing from a search while the index is out of use.
        assert_eq!(hits(&store, "filler new"), 2);
        assert_eq!(hits(&store, &filler(7)), 1);
        assert_eq!(store.delete_now(&[doomed]).unwrap(), 1);

        // Clips come and go while it is rebuilt, too.
        assert_eq!(store.compact(200).unwrap(), CleanUp::More);
        new_id(store.add(&text("filler during", 102)).unwrap());
        assert_eq!(store.compact(200).unwrap(), CleanUp::More);
        assert_eq!(hits(&store, "filler during"), 1);
        compact_all(&mut store);

        assert_index_is_whole(&path, "filler", 43);
        assert!(!cut_short(&store, "filler"));
        assert_eq!(hits(&store, "filler during"), 1);
        assert_eq!(hits(&store, &filler(7)), 1);
        assert!(!contains(&disk_bytes(&path), "жщъ".as_bytes()), "{record}");
    }
}

#[test]
fn whatever_meets_a_damaged_index_first_has_it_rebuilt() {
    type Work = fn(&mut Store, ClipId);
    let first: [(&str, Work); 10] = [
        ("paste", |s, id| s.touch(id, 60).unwrap()),
        ("delete", |s, id| {
            assert_eq!(s.delete_now(&[id]).unwrap(), 1)
        }),
        ("delete for later", |s, id| {
            s.delete(&[id]).unwrap();
            s.end_undo().unwrap();
            while s.purge_deleted(0).unwrap() {}
        }),
        ("expire", |s, id| {
            s.set_expires_at(&[id], Some(5)).unwrap();
            while s.expire(&Limits::default(), 10).unwrap() {}
        }),
        ("title", |s, id| s.set_title(id, Some("name")).unwrap()),
        ("edit", |s, id| {
            assert_eq!(s.set_text(id, "filler edited").unwrap(), id);
        }),
        ("cleaned text", |s, _| {
            let added = s.add_cleaned(&text("filler  as copied", 50), "filler cleaned");
            let id = new_id(added.unwrap());
            assert_eq!(s.restore_original(id).unwrap(), id);
        }),
        ("copy again", |s, _| {
            assert!(matches!(
                s.add(&text(&filler(3), 60)).unwrap(),
                Added::Moved(_)
            ));
            assert_eq!(hits(s, "filler 12"), 1);
        }),
        ("search", |s, _| assert_eq!(hits(s, "filler 12"), 1)),
        ("compact", |s, _| {
            assert_eq!(s.compact(200).unwrap(), CleanUp::More)
        }),
    ];
    for (name, work) in first {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = filled_store(&path, 20);
        let ids: Vec<ClipId> = store
            .recent(2, None)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        // Leaves something for `compact` to do.
        store.delete_now(&[ids[0]]).unwrap();
        break_index(&path, BROKEN_INDEX[0]);
        work(&mut store, ids[1]);
        compact_all(&mut store);
        let clips = store.recent(100, None).unwrap().len() as i64;
        assert!(clips >= 18, "{name}");
        assert_index_is_whole(&path, "filler", clips);
    }
}

// Overwrites a page of a table or an index with zeros: its first leaf, the one
// in the middle or its last for 0, 50 and 100. No store may be open.
fn damage_page(path: &Path, table: &str, percent: usize) {
    let side = rusqlite::Connection::open(path).unwrap();
    let pages: Vec<i64> = side
        .prepare("SELECT pageno FROM dbstat WHERE name = ?1 AND pagetype = 'leaf' ORDER BY path")
        .unwrap()
        .query_map([table], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    drop(side);
    let page = pages[(pages.len() - 1) * percent / 100];
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start((page as u64 - 1) * 4096))
        .unwrap();
    file.write_all(&[0; 4096]).unwrap();
}

fn index_state(path: &Path) -> Option<i64> {
    let side = rusqlite::Connection::open(path).unwrap();
    let mut stmt = side
        .prepare("SELECT value FROM meta WHERE key = 'reindex'")
        .unwrap();
    let mut rows = stmt.query([]).unwrap();
    rows.next().unwrap().map(|r| r.get(0).unwrap())
}

#[test]
fn damage_to_the_clips_is_not_blamed_on_the_index() {
    for table in ["formats", "clips", "formats_clip", "clips_seq"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        drop(filled_store(&path, 700));
        damage_page(&path, table, 0);

        let mut opened = Store::open(&path).unwrap();
        assert!(opened.recovered_from.is_none());
        let store = &mut opened.store;
        assert!(store.delete_now(&[ClipId(1)]).is_err(), "{table}");
        assert_eq!(index_state(&path), None, "{table}: the index was blamed");
        assert_eq!(hits(store, &filler(699)), 1, "{table}");
        // This one has to read the damaged page.
        assert!(hits(store, &filler(0)) <= 1, "{table}");
        assert_eq!(index_state(&path), None, "{table}: the index was blamed");

        new_id(store.add(&text("filler new", 1000)).unwrap());
        let gone = store.recent(1, None).unwrap()[0].id;
        assert_eq!(store.delete_now(&[gone]).unwrap(), 1);
        compact_to_the_end(store);
        assert_eq!(index_state(&path), None, "{table}: the index was blamed");
    }
}

#[test]
fn a_clip_that_damage_keeps_from_being_saved_or_removed_is_noted() {
    type Work = fn(&mut Store) -> bool;
    let save: Work = |s| s.add(&text("filler new", 1000)).is_err();
    let remove: Work = |s| s.delete_now(&[ClipId(1)]).is_err();
    let expire: Work = |s| {
        let rule = Limits {
            max_clips: Some(600),
            max_age_days: None,
            ..Limits::default()
        };
        while s.expire(&rule, 0).unwrap() {}
        s.recent(u32::MAX, None).is_ok_and(|left| left.len() > 600)
    };
    for (what, table, at, work) in [
        ("save", "clips", 100, save),
        ("save", "formats", 100, save),
        ("save", "clips_seq", 100, save),
        ("remove", "formats", 0, remove),
        ("expire", "formats", 0, expire),
    ] {
        // With the search index in use, and after it was found damaged as well.
        for broken_index in [false, true] {
            let what = format!("{what} {table} {broken_index}");
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("clips.db");
            drop(filled_store(&path, 700));
            damage_page(&path, table, at);
            if broken_index {
                break_index(&path, BROKEN_INDEX[0]);
            }
            let mut store = Store::open(&path).unwrap().store;
            assert!(!store.is_damaged().unwrap(), "{what}: nothing met it yet");
            assert!(work(&mut store), "{what}: it worked");
            assert!(store.is_damaged().unwrap(), "{what}: not noted");
            drop(store);
            let mut store = Store::open(&path).unwrap().store;
            assert!(store.is_damaged().unwrap(), "{what}: forgotten");
            assert_eq!(compact_to_the_end(&mut store).1, CleanUp::Damaged);
        }
    }
}

#[test]
fn damage_that_stops_an_expiry_or_a_purge_is_noted() {
    type Step = fn(&mut Store) -> Result<bool, Error>;
    let expire: Step = |s| s.expire(&Limits::default(), 10);
    let purge: Step = |s| s.purge_deleted(0);
    for (index, step) in [("clips_expires", expire), ("clips_deleted", purge)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = filled_store(&path, 20);
        store.set_expires_at(&[ClipId(1)], Some(5)).unwrap();
        store.delete(&[ClipId(2)]).unwrap();
        drop(store);
        damage_page(&path, index, 0);
        let mut store = Store::open(&path).unwrap().store;
        assert!(!store.is_damaged().unwrap());
        assert!(step(&mut store).is_err(), "{index}");
        assert!(store.is_damaged().unwrap(), "{index}: not noted");
        assert_eq!(compact_to_the_end(&mut store).1, CleanUp::Damaged);
    }
}

#[test]
fn a_history_whose_notes_cannot_be_read_is_damaged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    drop(filled_store(&path, 5));
    damage_page(&path, "meta", 0);
    let opened = Store::open(&path).unwrap();
    assert_eq!(opened.recovered_from, None);
    assert!(opened.store.is_damaged().unwrap());
}

#[test]
fn free_pages_that_cannot_be_given_back_are_said() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let long = "filler ".repeat(2000);
    for i in 0..30 {
        store.add(&text(&format!("{i} {long}"), i)).unwrap();
    }
    let ids: Vec<ClipId> = (1..=15).map(ClipId).collect();
    store.delete_now(&ids).unwrap();
    drop(store);
    // The second page says which page points to which.
    let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start(4096)).unwrap();
    file.write_all(&[0; 4096]).unwrap();
    drop(file);

    let mut store = Store::open(&path).unwrap().store;
    let (_, end) = compact_to_the_end(&mut store);
    let side = rusqlite::Connection::open(&path).unwrap();
    let free: i64 = side
        .query_row("PRAGMA freelist_count", [], |r| r.get(0))
        .unwrap();
    assert!(free > 0, "nothing was in the way");
    assert_eq!(end, CleanUp::Damaged);
}

#[test]
fn a_rebuilt_index_finds_titles() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = filled_store(&path, 40);
    store.set_title(ClipId(7), Some("electricity")).unwrap();
    drop(store);
    break_index(&path, BROKEN_INDEX[0]);
    let mut store = Store::open(&path).unwrap().store;
    assert_eq!(hits(&store, "filler 12"), 1);
    assert!(index_state(&path).is_some());
    compact_all(&mut store);
    let side = rusqlite::Connection::open(&path).unwrap();
    let found: Vec<i64> = side
        .prepare("SELECT rowid FROM clip_text WHERE clip_text MATCH 'electricity'")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(found, [7]);
}

// Data that nothing can make smaller, like that of an image.
fn image(i: u64) -> Capture {
    let mut n = i.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut image = text("", i as i64);
    image.formats[0].name = "image/png".into();
    image.formats[0].data = (0..300_000 / 8)
        .flat_map(|_| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            n.to_le_bytes()
        })
        .collect();
    image
}

#[test]
fn adding_leaves_the_copy_of_the_log_to_a_quiet_moment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let size = |ending: &str| {
        let file = dir.path().join(format!("clips.db{ending}"));
        fs::metadata(file).map_or(0, |f| f.len())
    };
    store.copy_log().unwrap();
    let before = size("");
    for i in 0..40 {
        store.add(&image(i)).unwrap();
    }
    assert_eq!(size(""), before, "the log was copied by an `add`");
    assert!(size("-wal") > 12_000_000);
    store.copy_log().unwrap();
    assert!(size("") > 12_000_000);
    // The next one begins at the start of the log again, and shortens it.
    store.add(&image(40)).unwrap();
    assert!(size("-wal") < 5_000_000, "{}", size("-wal"));
}

// The history grows while the log is copied into it. An `add` that begins and ends
// while it has begun to grow and has not reached its end has not waited.
#[test]
fn a_second_store_copies_the_log_without_stopping_an_add() {
    // On a busy machine this thread can sleep through a whole copy.
    let beside = (0..20).any(|_| {
        // A new history each time: what is left in the log of the last one could make an `add`
        // copy it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = Store::open(&path).unwrap().store;
        let size = || fs::metadata(&path).unwrap().len();
        for i in 0..30 {
            store.add(&image(i)).unwrap();
        }
        let before = size();
        let mut added = Vec::new();
        std::thread::scope(|scope| {
            let copy = scope.spawn(|| Store::open(&path).unwrap().store.copy_log());
            while !copy.is_finished() {
                let begin = size();
                store.add(&text("moved to the top", 1)).unwrap();
                added.push((begin, size()));
            }
            copy.join().unwrap().unwrap();
        });
        let after = size();
        assert!(after > before + 8_000_000);
        added.iter().any(|&(a, b)| before < a && b < after)
    });
    assert!(beside, "every `add` waited until the log was copied");
}

#[test]
fn the_log_does_not_grow_without_end_when_nothing_copies_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    for i in 0..150 {
        store.add(&image(i)).unwrap();
        let log = fs::metadata(dir.path().join("clips.db-wal")).unwrap();
        assert!(log.len() < 18 << 20, "{} bytes after {i}", log.len());
    }
}

#[test]
fn clips_that_are_only_in_a_long_log_survive_a_crash_and_a_clean_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let crashed = tempfile::tempdir().unwrap();
    for i in 0..30 {
        store.add(&image(i)).unwrap();
    }
    for (name, bytes) in files_in(dir.path()) {
        fs::write(crashed.path().join(name), bytes).unwrap();
    }
    drop(store);
    assert_eq!(files_in(dir.path()).len(), 1, "the log is still there");
    for dir in [dir, crashed] {
        let opened = Store::open(&dir.path().join("clips.db")).unwrap();
        assert_eq!(opened.recovered_from, None);
        let rows = opened.store.recent(100, None).unwrap();
        assert_eq!(rows.len(), 30);
        for (row, i) in rows.iter().rev().zip(0..) {
            assert!(opened.store.formats(row.id).unwrap() == image(i).formats);
        }
    }
}

#[test]
fn a_start_after_a_crash_does_not_copy_a_long_log() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("clips.db")).unwrap().store;
    for i in 0..30 {
        store.add(&image(i)).unwrap();
    }
    let crashed = tempfile::tempdir().unwrap();
    for (name, bytes) in files_in(dir.path()) {
        fs::write(crashed.path().join(name), bytes).unwrap();
    }
    let path = crashed.path().join("clips.db");
    let _store = Store::open(&path).unwrap().store;
    assert!(fs::metadata(&path).unwrap().len() < 1_000_000);
    let log = fs::metadata(crashed.path().join("clips.db-wal")).unwrap();
    assert!(log.len() > 9_000_000);
}

#[test]
fn deleted_text_leaves_a_long_log_too() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let id = new_id(store.add(&text("жщъэюя gone", 1)).unwrap());
    for i in 0..30 {
        store.add(&image(i)).unwrap();
    }
    store.delete_now(&[id]).unwrap();
    assert!(contains(&disk_bytes(&path), "жщъ".as_bytes()));
    compact_all(&mut store);
    assert!(!contains(&disk_bytes(&path), "жщъ".as_bytes()));
}

#[test]
fn a_search_with_a_nul_is_not_blamed_on_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = filled_store(&path, 20);
    store.add(&text("filler abc\0def", 100)).unwrap();
    assert_eq!(hits(&store, "abc\0def"), 1);
    assert_index_is_whole(&path, "filler", 21);
}

#[test]
fn a_rebuild_leaves_out_clips_that_cannot_be_read() {
    for table in ["formats", "clips", "formats_clip"] {
        for at in [0, 50, 100] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("clips.db");
            drop(filled_store(&path, 300));
            damage_page(&path, table, at);
            break_index(&path, BROKEN_INDEX[0]);

            let mut store = Store::open(&path).unwrap().store;
            hits(&store, "filler");
            assert!(index_state(&path).is_some(), "{table} {at}: not noticed");
            compact_to_the_end(&mut store);
            assert_eq!(index_state(&path), None, "{table} {at}: not rebuilt");
            // One page holds the text of 7 clips, the rows of 30 or the names of 200.
            let side = rusqlite::Connection::open(&path).unwrap();
            let indexed: i64 = side
                .query_row("SELECT count(*) FROM clip_text_docsize", [], |r| r.get(0))
                .unwrap();
            assert!((60..300).contains(&indexed), "{table} {at}: {indexed}");
            for id in 1..=300 {
                let there = |sql: &str| side.query_row(sql, [id], |r| r.get::<_, bool>(0));
                let readable = there("SELECT preview != '' FROM clips WHERE id = ?1").is_ok()
                    && store.formats(ClipId(id)).is_ok_and(|f| !f.is_empty());
                let indexed = "SELECT EXISTS (SELECT 1 FROM clip_text_docsize WHERE id = ?1)";
                assert!(!readable || there(indexed).unwrap(), "{table} {at}: {id}");
            }
            assert!(cut_short(&store, "filler"), "{table} {at}: not said");
        }
    }
}

// A new clip is saved, nothing is written for ever, and deleted text leaves the
// disk unless the store says that it cannot. Returns how the clean-up ended.
fn assert_store_goes_on(path: &Path, what: &str) -> CleanUp {
    let mut opened = Store::open(path).unwrap();
    assert!(opened.recovered_from.is_none(), "{what}");
    let store = &mut opened.store;
    let added = store.add(&text("filler new", 1000));
    assert!(matches!(added, Ok(Added::New(_))), "{what}: {added:?}");
    let deleted = store.delete_now(&[ClipId(1), ClipId(2)]);
    assert!(matches!(deleted, Ok(2)), "{what}: {deleted:?}");
    let (_, end) = compact_to_the_end(store);
    let disk = disk_bytes(path);
    for secret in ["жщъэюя", "wzzyxqjv", "жщъ", "щъэ"].map(str::as_bytes) {
        let shown = String::from_utf8_lossy(secret).into_owned();
        let there = contains(&disk, secret);
        assert!(
            !there || end == CleanUp::Damaged,
            "{what}: {shown} is on disk"
        );
    }
    assert_eq!(store.compact(200).unwrap(), end);
    assert!(disk == disk_bytes(path), "{what}: still writing");
    assert_eq!(hits(store, "filler new"), 1, "{what}");
    assert_eq!(hits(store, "жщъэюя"), 0, "{what}");
    end
}

// Clips 1 and 2 are the ones that `assert_store_goes_on` deletes.
fn store_with_secrets(path: &Path) {
    let mut store = Store::open(path).unwrap().store;
    store.add(&text("жщъэюя secret", 0)).unwrap();
    let mut big = text("", 0);
    big.formats[0].name = "win:Big".into();
    big.formats[0].data = b"wzzyxqjv".repeat(250_000);
    store.add(&big).unwrap();
    drop(store);
    drop(filled_store(path, 400));
    // As the index writes them: one byte as in the entry before, and 6 new ones.
    let disk = disk_bytes(path);
    for entry in ["\u{1}\u{6}жщъ", "\u{1}\u{6}щъэ"] {
        assert!(contains(&disk, entry.as_bytes()), "{entry}");
    }
}

#[test]
fn a_damaged_page_of_the_index_is_said_for_good() {
    for table in ["data", "idx", "docsize", "config"] {
        for at in [0, 50, 100] {
            let what = format!("{table} {at}");
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("clips.db");
            store_with_secrets(&path);
            damage_page(&path, &format!("clip_text_{table}"), at);
            assert_eq!(assert_store_goes_on(&path, &what), CleanUp::Damaged);
            let mut store = Store::open(&path).unwrap().store;
            assert!(store.is_damaged().unwrap(), "{what}: forgotten");
            assert_eq!(store.delete_now(&[ClipId(3)]).unwrap(), 1);
            assert_eq!(compact_to_the_end(&mut store).1, CleanUp::Damaged);
        }
    }
}

#[test]
fn an_index_without_its_version_is_given_up() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    store_with_secrets(&path);
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch("DELETE FROM clip_text_config WHERE k = 'version'")
        .unwrap();
    let end = assert_store_goes_on(&path, "no version");
    assert_eq!(end, CleanUp::Damaged);
}

#[test]
fn marks_of_deleted_rows_that_never_go_do_not_keep_the_clean_up_going() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    store_with_secrets(&path);
    // For a segment that does not exist, so no merge drops them.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute(
            "INSERT INTO clip_text_data (id, block) VALUES (?1, zeroblob(4096))",
            [(65_536i64 + 1900) << 37],
        )
        .unwrap();
    assert_eq!(assert_store_goes_on(&path, "marks"), CleanUp::Done);
    assert_index_is_whole(&path, "filler", 401);
}

#[test]
fn an_index_damaged_again_during_its_rebuild_is_given_up() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    store_with_secrets(&path);
    break_index(&path, BROKEN_INDEX[0]);
    let mut store = Store::open(&path).unwrap().store;
    store.add(&text("found damaged", 1000)).unwrap();
    while index_state(&path).unwrap() > 300 {
        assert_eq!(store.compact(200).unwrap(), CleanUp::More);
    }
    drop(store);
    break_index(&path, BROKEN_INDEX[0]);

    let end = assert_store_goes_on(&path, "damaged again");
    assert_eq!(end, CleanUp::Damaged);
    let given_up = index_state(&path);
    assert!(given_up.is_some());
    // It works without the index from here on.
    let mut store = Store::open(&path).unwrap().store;
    let id = new_id(store.add(&text("ζφωξψχ gone", 2000)).unwrap());
    assert_eq!(hits(&store, "ζφωξψχ"), 1);
    assert_eq!(store.delete_now(&[id]).unwrap(), 1);
    assert_eq!(compact_to_the_end(&mut store).1, CleanUp::Damaged);
    assert!(!contains(&disk_bytes(&path), "ζφω".as_bytes()));
    assert_eq!(index_state(&path), given_up);
}

#[test]
fn a_scan_goes_past_clips_that_cannot_be_read() {
    for table in ["formats", "clips", "formats_clip", "clips_seq"] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        drop(filled_store(&path, 600));
        damage_page(&path, table, 50);

        let mut store = Store::open(&path).unwrap().store;
        store.set_search_budget(Duration::from_secs(60));
        for query in ["/^filler/", "kind:text /^filler/", "fi"] {
            let q = Query::parse(query, 0, 0).unwrap();
            let found = store.search_report(&q, 1000).unwrap();
            assert!(found.cut_short, "{table} {query}");
            assert!(found.rows.len() < 600);
            assert_eq!(found.rows[0].id, ClipId(600), "{table} {query}");
            // The order itself is lost where its index is damaged.
            if table != "clips_seq" {
                assert_eq!(found.rows.last().unwrap().id, ClipId(1), "{table} {query}");
                assert!(found.rows.len() > 300, "{table}: {}", found.rows.len());
            }
        }
    }
}

#[test]
fn a_search_by_time_goes_on_without_the_index_of_the_times() {
    const DAY: i64 = 86_400_000;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    for (filter, damaged) in [("until:1d", 0), ("since:1d", 100)] {
        let _ = fs::remove_file(&path);
        let mut store = Store::open(&path).unwrap().store;
        for i in 0..600 {
            store.add(&text(&format!("filler {i}"), i)).unwrap();
        }
        let ask = |store: &Store| {
            ["", "filler ", "/filler/ "].map(|word| {
                let q = Query::parse(&format!("{word}{filter}"), DAY + 300, 0).unwrap();
                let found = store.search_report(&q, 1000).unwrap();
                assert!(!found.cut_short, "{word}{filter}");
                assert_eq!(found.rows.len(), 300, "{word}{filter}");
                found.rows
            })
        };
        store.set_search_budget(Duration::from_secs(600));
        let before = ask(&store);
        drop(store);
        damage_page(&path, "clips_used", damaged);
        let mut store = Store::open(&path).unwrap().store;
        store.set_search_budget(Duration::from_secs(600));
        assert_eq!(ask(&store), before);
    }
}

#[test]
fn expiry_and_purge_go_past_clips_that_cannot_be_removed() {
    type Prepare = fn(&mut Store, &[ClipId]);
    type Step = fn(&mut Store) -> bool;
    let limits: Step = |s| {
        let rule = Limits {
            max_clips: Some(50),
            max_age_days: None,
            ..Limits::default()
        };
        s.expire(&rule, 0).unwrap()
    };
    let own_time: Step = |s| s.expire(&Limits::default(), 10).unwrap();
    let purge: Step = |s| s.purge_deleted(0).unwrap();
    let group: Prepare = |s, old| {
        let group = s.add_group(None, "one").unwrap();
        s.set_group(old, Some(group)).unwrap();
        s.remove_group(group, true).unwrap();
    };
    let cases: [(&str, &str, Prepare, Step); 4] = [
        ("limits", "formats", |_, _| {}, limits),
        (
            "own time",
            "formats",
            |s, old| s.set_expires_at(old, Some(5)).unwrap(),
            own_time,
        ),
        ("purge", "formats", group, purge),
        ("purge of rows", "clips", group, purge),
    ];
    for (what, table, prepare, step) in cases {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = filled_store(&path, 400);
        let old: Vec<ClipId> = (1..=350).map(ClipId).collect();
        prepare(&mut store, &old);
        drop(store);
        damage_page(&path, table, 0);

        let mut store = Store::open(&path).unwrap().store;
        store.end_undo().unwrap();
        let mut steps = 0;
        while step(&mut store) {
            steps += 1;
            assert!(steps < 500, "{what}: it never ends");
        }
        // What is left has the text of a handful of clips, or the rows of some.
        let side = rusqlite::Connection::open(&path).unwrap();
        let left: i64 = side
            .query_row("SELECT count(*) FROM clip_text_docsize", [], |r| r.get(0))
            .unwrap();
        assert!((51..110).contains(&left), "{what}: {left} clips left");
        assert_eq!(index_state(&path), None, "{what}: the index was blamed");
    }
}

#[test]
fn compact_gives_up_at_once_when_it_cannot_get_a_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let id = new_id(store.add(&text("жщъэюя", 1)).unwrap());
    let side = rusqlite::Connection::open(&path).unwrap();

    // A reader keeps the log from being truncated.
    side.execute_batch("BEGIN; SELECT count(*) FROM clips;")
        .unwrap();
    store.delete_now(&[id]).unwrap();
    let mut slowest = Duration::ZERO;
    let mut last = CleanUp::More;
    for _ in 0..10 {
        let t = Instant::now();
        last = store.compact(200).unwrap();
        slowest = slowest.max(t.elapsed());
        assert_ne!(last, CleanUp::Done, "the log still has the text");
    }
    assert_eq!(last, CleanUp::Locked, "by the reader");
    side.execute_batch("COMMIT").unwrap();

    // A writer keeps every step out.
    side.execute_batch("BEGIN IMMEDIATE").unwrap();
    let t = Instant::now();
    assert_eq!(store.compact(200).unwrap(), CleanUp::Locked, "the writer");
    slowest = slowest.max(t.elapsed());
    side.execute_batch("COMMIT").unwrap();
    assert!(slowest < Duration::from_millis(1000), "took {slowest:?}");

    compact_all(&mut store);
    assert!(!contains(&disk_bytes(&path), "жщъ".as_bytes()));
}

#[test]
fn the_clean_up_of_a_store_in_memory_ends() {
    let mut store = Store::in_memory().unwrap();
    let big = "words ".repeat(100_000);
    let id = new_id(store.add(&text(&big, 1)).unwrap());
    store.delete_now(&[id]).unwrap();
    compact_all(&mut store);
}

#[test]
fn compact_with_nothing_to_do_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = filled_store(&path, 3);
    let before = disk_bytes(&path);
    assert_eq!(store.compact(200).unwrap(), CleanUp::Done);
    assert!(before == disk_bytes(&path));
}

#[test]
fn a_repeated_copy_does_not_have_the_index_rewritten() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = filled_store(&path, 600);
    // Leaves one segment, or `add` might still find something to merge.
    let oldest = store.recent(1, Some(2)).unwrap()[0].id;
    store.delete_now(&[oldest]).unwrap();
    assert!(compact_all(&mut store) > 10);

    let side = rusqlite::Connection::open(&path).unwrap();
    let index = || -> Vec<(i64, Vec<u8>)> {
        let mut stmt = side
            .prepare("SELECT id, block FROM clip_text_data")
            .unwrap();
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    };
    let before = index();
    assert!(before.len() > 50);
    for i in 0..20 {
        let copied = store.add(&text(&filler(300 + i), 1000)).unwrap();
        assert!(matches!(copied, Added::Moved(_)));
    }
    // Only the log is left to empty.
    assert!(compact_all(&mut store) <= 2);
    // Up to 10 are records that change with every clip.
    let after: BTreeMap<i64, Vec<u8>> = index().into_iter().collect();
    let same = |(id, block): &(i64, Vec<u8>)| *id <= 10 || after.get(id) == Some(block);
    assert!(before.iter().all(same), "the index was written again");
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    sorted[(sorted.len() - 1) * p / 100]
}

fn report(name: &str, mut times: Vec<Duration>) {
    times.sort();
    println!(
        "{name}: n {} median {:?} p99 {:?} longest {:?}",
        times.len(),
        percentile(&times, 50),
        percentile(&times, 99),
        times.iter().rev().take(4).collect::<Vec<_>>()
    );
}

// Runs on a file of 50,000 clips in the build folder, since /tmp may be held in
// memory. COMPACT_TEXT names a file to cut the clips from, instead of random
// words.
#[test]
#[ignore]
fn compact_speed() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join("speed.db");
    let sample = std::env::var("COMPACT_TEXT").map(|p| fs::read(p).unwrap());
    let body = |i: u64| match &sample {
        Ok(bytes) => {
            let start = i as usize * 500 % (bytes.len() - 500);
            format!(
                "{i} {}",
                String::from_utf8_lossy(&bytes[start..start + 500])
            )
        }
        Err(_) => filler(i),
    };
    let mut store = Store::open(&path).unwrap().store;
    let clips = 50_000;
    let mut filling = Vec::new();
    for i in 0..clips {
        let clip = text(&body(i), i as i64);
        let t = Instant::now();
        store.add(&clip).unwrap();
        filling.push(t.elapsed());
    }
    report("filling", filling);
    println!(
        "{clips} clips, {} MB",
        fs::metadata(&path).unwrap().len() >> 20
    );

    let busy = AtomicBool::new(true);
    let mut next = clips;
    let mut others = |run: &mut dyn FnMut()| {
        busy.store(true, Ordering::Relaxed);
        let first = next;
        next += 100_000;
        std::thread::scope(|s| {
            let adder = s.spawn(|| {
                let mut other = Store::open(&path).unwrap().store;
                let mut times = Vec::new();
                for i in first.. {
                    if !busy.load(Ordering::Relaxed) {
                        break;
                    }
                    let clip = text(&body(i), i as i64);
                    let t = Instant::now();
                    other.add(&clip).unwrap();
                    times.push(t.elapsed());
                    std::thread::sleep(Duration::from_millis(20));
                }
                times
            });
            // No such clip: this takes the write lock and writes nothing, so it
            // times only the wait.
            let prober = s.spawn(|| {
                let mut other = Store::open(&path).unwrap().store;
                let mut times = Vec::new();
                while busy.load(Ordering::Relaxed) {
                    let t = Instant::now();
                    other.touch(ClipId(0), 0).unwrap();
                    times.push(t.elapsed());
                    std::thread::sleep(Duration::from_millis(3));
                }
                times
            });
            run();
            busy.store(false, Ordering::Relaxed);
            report("  add", adder.join().unwrap());
            report("  lock wait", prober.join().unwrap());
        });
    };

    println!("no clean-up");
    others(&mut || std::thread::sleep(Duration::from_secs(10)));

    let mut work = |name: &str, step: &mut dyn FnMut() -> bool| {
        println!("{name}");
        others(&mut || {
            // The other two connections have to be open first.
            std::thread::sleep(Duration::from_millis(300));
            let started = Instant::now();
            let mut steps = Vec::new();
            loop {
                let t = Instant::now();
                let more = step();
                steps.push(t.elapsed());
                if !more {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            println!("  took {:?}", started.elapsed());
            report("  step", steps);
        });
    };

    // An old clip, so the largest segment of the index has to be rewritten.
    let doomed = store.recent(1, Some(1000)).unwrap()[0].id;
    store.delete_now(&[doomed]).unwrap();
    work("clean-up", &mut || {
        store.compact(256).unwrap() != CleanUp::Done
    });

    let mut image = text("", 1);
    image.formats[0].name = "win:Big".into();
    image.formats[0].data = vec![7; 60 << 20];
    let image = new_id(store.add(&image).unwrap());
    work("deleting 60 MiB", &mut || {
        store.delete_now(&[image]).unwrap() == 0
    });
    work("clean-up after 60 MiB", &mut || {
        store.compact(256).unwrap() != CleanUp::Done
    });

    let clips = store.recent(u32::MAX, None).unwrap().len() as u32;
    let rule = Limits {
        max_clips: Some(clips - 10_000),
        max_age_days: None,
        ..Limits::default()
    };
    work("expiry of 10,000 clips", &mut || {
        store.expire(&rule, 0).unwrap()
    });
    work("clean-up after it", &mut || {
        store.compact(256).unwrap() != CleanUp::Done
    });

    break_index(&path, BROKEN_INDEX[0]);
    store.add(&text("found damaged", 1)).unwrap();
    work("rebuild of the index", &mut || {
        store.compact(256).unwrap() != CleanUp::Done
    });

    compact_all(&mut store);
    let t = Instant::now();
    for _ in 0..10_000 {
        assert_eq!(store.compact(256).unwrap(), CleanUp::Done);
    }
    println!("nothing to do: {:?} a call", t.elapsed() / 10_000);
}
