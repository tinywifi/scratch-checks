use hoardling_core::archive::{ArchiveError, Entry, Reader, Writer};
use hoardling_core::{
    Added, Capture, CleanUp, ClipId, Error, Format, HotkeyTarget, ImportError, Incoming, Limits,
    Origin, Outcome, Pin, Query, Rescue, Skipped, Store, Unlock, check_backup,
    lock::{self, Found, LockError},
    restore,
};
use rusqlite::Connection;
use rusqlite::types::Value;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

fn clip(formats: &[(&str, &[u8])], at: i64) -> Capture {
    let format = |(name, data): &(&str, &[u8])| Format {
        name: (*name).into(),
        data: data.to_vec(),
    };
    Capture {
        formats: formats.iter().map(format).collect(),
        source_app: Some("editor".into()),
        at,
        origin: Origin::default(),
    }
}

fn text(s: &str, at: i64) -> Capture {
    clip(&[("text/plain", s.as_bytes())], at)
}

fn incoming(s: &str, at: i64) -> Incoming {
    Incoming {
        capture: text(s, at),
        group: Vec::new(),
        keep: false,
        title: None,
        app_name: None,
    }
}

fn organised(s: &str, at: i64, group: &[&str], title: &str) -> Incoming {
    Incoming {
        group: group.iter().map(|g| (*g).into()).collect(),
        keep: true,
        title: Some(title.into()),
        ..incoming(s, at)
    }
}

fn add(store: &mut Store, s: &str, at: i64) -> ClipId {
    match store.add(&text(s, at)).unwrap() {
        Added::New(id) | Added::Moved(id) | Added::Restored(id) => id,
        Added::TooLarge => panic!("too large"),
    }
}

fn open(path: &Path) -> Store {
    Store::open(path).unwrap().store
}

fn import(store: &mut Store, clips: &[Incoming]) -> Outcome {
    let read = |each: &mut hoardling_core::Clips<'_>| {
        for clip in clips {
            if !each(Ok(clip.clone())) {
                break;
            }
        }
        Ok::<(), io::Error>(())
    };
    store.import(read, |_| true).unwrap()
}

fn came(added: u64, merged: u64) -> Outcome {
    Outcome {
        added,
        merged,
        ..Outcome::default()
    }
}

fn read_file(
    bytes: &[u8],
) -> impl FnMut(&mut hoardling_core::Clips<'_>) -> Result<(), ArchiveError> {
    move |each| {
        for entry in Reader::new(bytes)? {
            if !each(Ok(entry?.into())) {
                break;
            }
        }
        Ok(())
    }
}

fn previews(store: &Store) -> Vec<String> {
    let rows = store.recent(1000, None).unwrap();
    rows.into_iter().map(|r| r.preview).collect()
}

fn find(store: &Store, input: &str) -> Vec<String> {
    let rows = store
        .search(&Query::parse(input, 0, 0).unwrap(), 1000)
        .unwrap();
    rows.into_iter().map(|r| r.preview).collect()
}

// Everything that a person can see of a history, without the numbers in it that
// nobody sees.
fn everything(store: &Store) -> Vec<String> {
    let groups = store.groups().unwrap();
    let name = |id| &groups.iter().find(|g| g.id == id).unwrap().name;
    let clips = store.recent(100_000, None).unwrap();
    let clips = clips.into_iter().map(|r| {
        let formats = store.formats(r.id).unwrap();
        let group = r.group.map(name);
        format!(
            "{:?} {} {:?} {} {} {} {group:?} {:?} {:?} {:?} {formats:?}",
            r.kind, r.preview, r.source_app, r.used_at, r.size, r.keep, r.pin, r.title, r.hotkey,
        )
    });
    let tree = groups
        .iter()
        .map(|g| format!("{} in {:?}: {}", g.name, g.parent.map(name), g.clips));
    clips.chain(tree).collect()
}

fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn holds(dir: &Path, marker: &str) -> bool {
    files(dir).iter().any(|name| {
        let bytes = fs::read(dir.join(name)).unwrap();
        bytes.windows(marker.len()).any(|w| w == marker.as_bytes())
    })
}

#[test]
fn import_keeps_dates_groups_and_keep() {
    let mut store = Store::in_memory().unwrap();
    for (s, at) in [("old one", 100), ("old two", 200), ("old three", 300)] {
        add(&mut store, s, at);
    }
    let clips = [
        organised("newest", 400, &["work", "letters"], "a title"),
        incoming("between", 250),
        organised("oldest", 50, &["work"], "  "),
        incoming("also between", 150),
        incoming("just after", 251),
    ];
    assert_eq!(import(&mut store, &clips), came(5, 0));
    assert_eq!(
        previews(&store),
        [
            "newest",
            "old three",
            "just after",
            "between",
            "old two",
            "also between",
            "old one",
            "oldest"
        ]
    );
    let rows = store.recent(10, None).unwrap();
    let dates: Vec<i64> = rows.iter().map(|r| r.used_at).collect();
    assert_eq!(dates, [400, 300, 251, 250, 200, 150, 100, 50]);
    assert_eq!(store.details(rows[7].id).unwrap().unwrap().created_at, 50);
    assert!(rows[0].keep && rows[7].keep && !rows[1].keep && !rows[2].keep);
    assert_eq!(rows[0].title.as_deref(), Some("a title"));
    assert_eq!(rows[7].title, None);
    let groups = store.groups().unwrap();
    let names: Vec<_> = groups.iter().map(|g| (g.name.as_str(), g.clips)).collect();
    assert_eq!(names, [("work", 1), ("letters", 1)]);
    assert_eq!(rows[0].group, Some(groups[1].id));
    assert_eq!(groups[1].parent, Some(groups[0].id));
    assert_eq!(rows[7].group, Some(groups[0].id));

    // What is copied afterwards is on top.
    add(&mut store, "copied now", 500);
    assert_eq!(previews(&store)[0], "copied now");
}

#[test]
fn import_twice_adds_nothing() {
    let mut store = Store::in_memory().unwrap();
    add(&mut store, "here already", 120);
    let clips = [
        organised("one", 100, &["a", "b"], "first"),
        incoming("two", 200),
        organised("here already", 110, &["a"], "found"),
        incoming("two", 150),
    ];
    assert_eq!(import(&mut store, &clips), came(2, 2));
    let before = everything(&store);
    assert_eq!(import(&mut store, &clips), came(0, 4));
    assert_eq!(everything(&store), before);
    assert_eq!(previews(&store), ["two", "here already", "one"]);
}

#[test]
fn merge_does_not_move_a_grouped_clip() {
    let mut store = Store::in_memory().unwrap();
    let ids = ["mine", "bare", "top"].map(|s| add(&mut store, s, 100));
    let group = store.add_group(None, "my group").unwrap();
    store.set_group(&ids[..1], Some(group)).unwrap();
    store.set_title(ids[0], Some("my title")).unwrap();

    let clips = [
        organised("mine", 50, &["other"], "other title"),
        organised("bare", 60, &["theirs"], "their title"),
    ];
    assert_eq!(import(&mut store, &clips), came(0, 2));
    // Nothing is in the group "other", so it was not made.
    let groups = store.groups().unwrap();
    let names: Vec<_> = groups.iter().map(|g| (g.name.as_str(), g.clips)).collect();
    assert_eq!(names, [("my group", 1), ("theirs", 1)]);
    let mine = store.row(ids[0]).unwrap().unwrap();
    assert_eq!((mine.group, mine.keep), (Some(group), true));
    assert_eq!(mine.title.as_deref(), Some("my title"));
    let bare = store.row(ids[1]).unwrap().unwrap();
    assert_eq!((bare.group, bare.keep), (Some(groups[1].id), true));
    assert_eq!(bare.title.as_deref(), Some("their title"));
    // An older date moves nothing in the list.
    assert_eq!(previews(&store), ["top", "bare", "mine"]);
    assert_eq!((mine.used_at, bare.used_at), (100, 100));
}

#[test]
fn a_merged_clip_keeps_the_later_date_and_stands_there() {
    let mut store = Store::in_memory().unwrap();
    let first = add(&mut store, "first", 100);
    add(&mut store, "second", 200);
    add(&mut store, "third", 300);
    // The same clip twice in one source counts with its later date.
    let clips = [incoming("first", 250), incoming("first", 240)];
    assert_eq!(import(&mut store, &clips), came(0, 2));
    assert_eq!(previews(&store), ["third", "first", "second"]);
    assert_eq!(store.row(first).unwrap().unwrap().used_at, 250);
    assert_eq!(store.details(first).unwrap().unwrap().created_at, 100);
}

#[test]
fn an_import_brings_back_a_clip_that_waits_for_an_undo() {
    let mut store = Store::in_memory().unwrap();
    let ids =
        [("a", 100), ("b", 200), ("c", 300), ("d", 400)].map(|(s, at)| add(&mut store, s, at));
    store.set_title(ids[1], Some("still known")).unwrap();
    store.delete(&ids[..3]).unwrap();
    assert_eq!(
        import(&mut store, &[incoming("b", 150), incoming("new", 250)]),
        came(2, 0)
    );
    assert_eq!(previews(&store), ["d", "new", "b"]);
    assert_eq!(find(&store, "still"), ["b"]);
    // The undo of what was deleted before goes on working, with every clip in its place.
    assert_eq!(store.undo_delete().unwrap(), Some(2));
    assert_eq!(previews(&store), ["d", "c", "new", "b", "a"]);
    assert_eq!(store.undo_delete().unwrap(), None);
}

#[test]
fn a_clip_out_of_a_deleted_group_comes_back_without_it() {
    let mut store = Store::in_memory().unwrap();
    let id = add(&mut store, "a", 100);
    let group = store.add_group(None, "gone").unwrap();
    store.set_group(&[id], Some(group)).unwrap();
    store.remove_group(group, true).unwrap();
    assert_eq!(import(&mut store, &[incoming("a", 100)]), came(1, 0));
    assert_eq!(store.row(id).unwrap().unwrap().group, None);
}

// A list out of the order of its dates is possible, after a clock was set back.
#[test]
fn clips_that_were_here_keep_their_order() {
    let mut store = Store::in_memory().unwrap();
    let mut seed = 7u64;
    let mut random = move |n: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) % n
    };
    for round in 0..30 {
        for i in 0..random(12) {
            add(
                &mut store,
                &format!("copied {round} {i}"),
                random(1000) as i64,
            );
        }
        let some = store.recent(4, None).unwrap();
        let ids: Vec<ClipId> = some.iter().map(|r| r.id).collect();
        if round % 3 == 0 {
            store.delete(&ids[..ids.len().min(2)]).unwrap();
        }
        let before: Vec<ClipId> = store
            .recent(10_000, None)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        let clips: Vec<Incoming> = (0..random(20))
            .map(|i| incoming(&format!("came {round} {i}"), random(1000) as i64))
            .collect();
        import(&mut store, &clips);
        let after = store.recent(10_000, None).unwrap();
        assert_eq!(after.len(), before.len() + clips.len());
        let old: Vec<ClipId> = after
            .iter()
            .map(|r| r.id)
            .filter(|id| before.contains(id))
            .collect();
        assert_eq!(old, before, "round {round}");
        let new: Vec<i64> = after
            .iter()
            .filter(|r| !before.contains(&r.id))
            .map(|r| r.used_at)
            .collect();
        assert!(new.is_sorted_by(|a, b| a >= b), "round {round}: {new:?}");
        store.undo_delete().unwrap();
        let back = store.recent(10_000, None).unwrap();
        assert!(back.is_sorted_by(|a, b| a.seq > b.seq));
    }
}

#[test]
fn cancelled_import_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = open(&path);
    let id = add(&mut store, "here", 100);
    store.add_group(None, "mine").unwrap();
    let before = everything(&store);
    // More than fits into memory, so that the log is in use before the end.
    let rest = "-".repeat(20_000);
    let clips: Vec<Incoming> = (0..50)
        .map(|i| organised(&format!("SECRETWORD {i} {rest}"), i, &["g"], "t"))
        .chain([organised("here", 900, &["g"], "SECRETWORD")])
        .collect();
    // The last time while the clips get their places.
    for stop_after in [0, 30, 51, 80] {
        let mut seen = Vec::new();
        let cancelled = store.import(
            |each| {
                clips.iter().all(|c| each(Ok(c.clone())));
                Ok::<(), io::Error>(())
            },
            |done| {
                seen.push(done);
                seen.len() <= stop_after
            },
        );
        assert!(
            matches!(cancelled, Err(ImportError::Cancelled)),
            "{cancelled:?}"
        );
        let taken = (0..=stop_after).map(|n| n.min(51) as u64);
        assert_eq!(seen, taken.collect::<Vec<_>>());
        assert_eq!(everything(&store), before);
        // Not even the log keeps anything of it.
        assert!(!holds(dir.path(), "SECRETWORD"), "after {stop_after}");
    }
    // The store works as before.
    store.touch(id, 200).unwrap();
    assert_eq!(import(&mut store, &clips), came(50, 1));
}

#[test]
fn an_import_that_cannot_be_read_to_its_end_changes_nothing() {
    let mut source = Store::in_memory().unwrap();
    let ids: Vec<ClipId> = (0..20)
        .map(|i| add(&mut source, &format!("clip {i}"), i))
        .collect();
    let mut file = Vec::new();
    source.export(&ids, &mut file).unwrap();

    let mut store = Store::in_memory().unwrap();
    add(&mut store, "here", 100);
    let before = everything(&store);
    let whole = store.import(read_file(&file), |_| true).unwrap();
    assert_eq!(whole, came(20, 0));
    let mut store = Store::in_memory().unwrap();
    add(&mut store, "here", 100);
    for cut in [file.len() - 1, file.len() - 9, file.len() / 2, 13] {
        let failed = store.import(read_file(&file[..cut]), |_| true);
        assert!(
            matches!(failed, Err(ImportError::Read(ArchiveError::Truncated))),
            "{cut}: {failed:?}"
        );
        assert_eq!(everything(&store), before);
    }
    // A length far beyond the end of the file.
    let mut lying = file.clone();
    let at = file.windows(10).position(|w| w == b"text/plain").unwrap() + 10;
    lying[at..at + 8].copy_from_slice(&(1u64 << 29).to_le_bytes());
    let failed = store.import(read_file(&lying), |_| true);
    assert!(
        matches!(failed, Err(ImportError::Read(ArchiveError::Truncated))),
        "{failed:?}"
    );
    assert_eq!(everything(&store), before);
}

#[test]
fn what_cannot_be_taken_is_counted_with_its_reason() {
    let mut store = Store::in_memory().unwrap();
    store.set_max_clip_bytes(10);
    let empty = Incoming {
        capture: clip(&[], 1),
        ..incoming("", 1)
    };
    let said = Skipped {
        what: "a picture".into(),
        why: "it lists files on another computer",
    };
    let clips = [
        Ok(incoming("ten bytes!", 1)),
        Ok(incoming("eleven byte", 2)),
        Ok(empty),
        Err(said),
    ];
    let outcome = store
        .import(
            |each| {
                clips.iter().all(|c| each(c.clone()));
                Ok::<(), io::Error>(())
            },
            |_| true,
        )
        .unwrap();
    assert_eq!((outcome.added, outcome.merged), (1, 0));
    assert_eq!(
        outcome.skipped,
        [
            "it is too large",
            "nothing is stored for it",
            "it lists files on another computer"
        ]
    );
}

#[test]
fn imported_clips_are_found_and_stay_so() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = open(&path);
    let old = add(&mut store, "an old recipe", 100);
    let mut clips: Vec<Incoming> = (0..3000)
        .map(|i| incoming(&format!("numbered w{i}w"), i))
        .collect();
    clips.push(organised("untitled", 1, &[], "marmalade"));
    clips.push(organised("an old recipe", 1, &[], "quince"));
    import(&mut store, &clips);
    let check = |store: &Store| {
        for (input, found) in [
            ("w17w", "numbered w17w"),
            ("w2999w", "numbered w2999w"),
            ("marmalade", "untitled"),
            ("quince", "an old recipe"),
            ("recipe", "an old recipe"),
        ] {
            assert_eq!(find(store, input), [found], "{input}");
        }
    };
    check(&store);
    store.delete_now(&[old]).unwrap();
    assert!(find(&store, "quince").is_empty());
    import(&mut store, &clips[3001..]);
    for _ in 0..10_000 {
        if store.compact(200).unwrap() == CleanUp::Done {
            break;
        }
    }
    assert_eq!(store.compact(200).unwrap(), CleanUp::Done);
    check(&store);
    drop(store);
    check(&open(&path));
}

#[test]
fn the_list_can_be_read_during_an_import() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = open(&path);
    let mut other = open(&path);
    add(&mut other, "here", 100);
    let clips: Vec<Incoming> = (0..200)
        .map(|i| incoming(&format!("clip {i}"), i))
        .collect();
    store
        .import(
            |each| {
                clips.iter().all(|c| each(Ok(c.clone())));
                Ok::<(), io::Error>(())
            },
            |_| {
                assert_eq!(previews(&other), ["here"]);
                true
            },
        )
        .unwrap();
    assert_eq!(previews(&other).len(), 201);
    add(&mut other, "copied meanwhile", 101);
    assert_eq!(previews(&store)[0], "copied meanwhile");
}

// The app has to ask before that happens.
#[test]
fn the_limits_take_imported_clips_by_their_own_dates() {
    let mut store = Store::in_memory().unwrap();
    add(&mut store, "today", 1000);
    let clips = [incoming("long ago", 1), organised("kept", 2, &[], "t")];
    import(&mut store, &clips);
    let rule = Limits {
        max_clips: Some(1),
        max_age_days: None,
        ..Limits::default()
    };
    while store.expire(&rule, 1000).unwrap() {}
    assert_eq!(previews(&store), ["today", "kept"]);
}

#[test]
fn export_then_import_is_the_same() {
    let mut store = Store::in_memory().unwrap();
    // Two with the same date, to see that they keep their order.
    let ids = ["one", "two", "three"].map(|s| add(&mut store, s, 100));
    let rich = clip(
        &[("text/plain", b"rich"), ("text/html", b"<b>rich</b>")],
        200,
    );
    let Added::New(rich) = store.add(&rich).unwrap() else {
        panic!()
    };
    let Added::New(image) = store
        .add(&clip(&[("image/png", &[7; 100_000])], 300))
        .unwrap()
    else {
        panic!()
    };
    let outer = store.add_group(None, "outer").unwrap();
    let inner = store.add_group(Some(outer), "inner").unwrap();
    store.set_group(&ids[..2], Some(inner)).unwrap();
    store.set_title(ids[1], Some("a title")).unwrap();
    store.set_keep(&[rich, image], true).unwrap();
    let everyone: Vec<ClipId> = store
        .recent(10, None)
        .unwrap()
        .iter()
        .map(|r| r.id)
        .collect();
    let before = everything(&store);

    let mut file = Vec::new();
    assert_eq!(store.export(&everyone, &mut file).unwrap(), 5);
    let mut new = Store::in_memory().unwrap();
    assert_eq!(new.import(read_file(&file), |_| true).unwrap(), came(5, 0));
    assert_eq!(everything(&new), before);
    // Back into the history it is from.
    assert_eq!(
        store.import(read_file(&file), |_| true).unwrap(),
        came(0, 5)
    );
    assert_eq!(everything(&store), before);
}

#[test]
fn a_clip_that_is_protected_here_is_kept_where_it_arrives() {
    let mut store = Store::in_memory().unwrap();
    let ids = ["pinned", "with a key", "plain", "deleted"].map(|s| add(&mut store, s, 100));
    store.set_pin(&ids[..1], Some(Pin::Bottom)).unwrap();
    store
        .set_hotkey(HotkeyTarget::Clip(ids[1]), Some("Ctrl+1"))
        .unwrap();
    store.delete(&ids[3..]).unwrap();
    let mut file = Vec::new();
    // One that is gone is left out, and one that is named twice is written once.
    let named = [ids[2], ids[0], ids[1], ids[3], ids[0], ClipId(99)];
    assert_eq!(store.export(&named, &mut file).unwrap(), 3);
    let mut new = Store::in_memory().unwrap();
    new.import(read_file(&file), |_| true).unwrap();
    let kept: Vec<_> = new
        .recent(10, None)
        .unwrap()
        .into_iter()
        .map(|r| (r.preview, r.keep))
        .collect();
    assert_eq!(
        kept,
        [
            ("plain".into(), false),
            ("with a key".into(), true),
            ("pinned".to_string(), true)
        ]
    );
}

#[test]
fn a_clip_that_no_file_can_hold_does_not_stop_the_export() {
    let mut store = Store::in_memory().unwrap();
    let ids = ["one", "two", "three"].map(|s| add(&mut store, s, 100));
    store.set_title(ids[1], Some(&"t".repeat(70_000))).unwrap();
    let mut file = Vec::new();
    assert_eq!(store.export(&ids, &mut file).unwrap(), 2);
    let mut new = Store::in_memory().unwrap();
    new.import(read_file(&file), |_| true).unwrap();
    assert_eq!(previews(&new), ["three", "one"]);
}

#[test]
fn an_export_that_cannot_be_written_says_so() {
    struct Full(usize);
    impl Write for Full {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.0 < bytes.len() {
                return Err(io::ErrorKind::StorageFull.into());
            }
            self.0 -= bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut store = Store::in_memory().unwrap();
    let ids: Vec<ClipId> = (0..5)
        .map(|i| add(&mut store, &format!("{i}{}", "x".repeat(9000)), i))
        .collect();
    // The last one is short by the end mark alone.
    let mut whole = Vec::new();
    store.export(&ids, &mut whole).unwrap();
    for room in [0, 20_000, whole.len() - 1] {
        let failed = store.export(&ids, Full(room));
        assert!(
            matches!(&failed, Err(Error::Io(e)) if e.kind() == io::ErrorKind::StorageFull),
            "{room}: {failed:?}"
        );
    }
    assert_eq!(store.export(&ids, Full(whole.len())).unwrap(), 5);
}

// Also after a failed assertion, or the writing would never end.
struct SetAtTheEnd<'a>(&'a AtomicBool);

impl Drop for SetAtTheEnd<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[test]
fn backup_while_writing_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut writer = open(&path);
    for i in 0..500 {
        add(&mut writer, &format!("before {i}"), i);
    }
    let store = open(&path);
    let done = AtomicBool::new(false);
    thread::scope(|s| {
        s.spawn(|| {
            let mut i = 500;
            while !done.load(Ordering::Relaxed) {
                add(&mut writer, &format!("meanwhile {i}"), i);
                i += 1;
                thread::sleep(Duration::from_millis(1));
            }
        });
        let _end = SetAtTheEnd(&done);
        // Windows allows no question mark in a name.
        let odd = if cfg!(windows) { "#%20" } else { "#?%20" };
        for n in 0..5 {
            let to = dir.path().join(format!("backup {n} {odd}.db"));
            store.backup(&to).unwrap();
            let clips = check_backup(&to, None).unwrap();
            assert!(clips >= 500);
            assert!(!files(dir.path()).contains(&format!("backup {n} {odd}.db-wal")));
            let copy = open(&to);
            assert_eq!(copy.recent(100_000, None).unwrap().len() as u64, clips);
            assert_eq!(find(&copy, "before 77"), ["before 77"]);
        }
    });
}

#[test]
fn a_backup_fills_an_empty_file_and_replaces_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(&dir.path().join("clips.db"));
    let to = dir.path().join("backup.db");
    fs::write(&to, "").unwrap();
    store.backup(&to).unwrap();
    let written = fs::read(&to).unwrap();
    let refused = store.backup(&to);
    assert!(
        matches!(&refused, Err(Error::Io(e)) if e.kind() == io::ErrorKind::AlreadyExists),
        "{refused:?}"
    );
    assert_eq!(fs::read(&to).unwrap(), written);
    let nowhere = store.backup(&dir.path().join("no folder/backup.db"));
    assert!(nowhere.is_err());
}

#[test]
fn a_backup_is_checked_without_the_log_beside_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = open(&path);
    add(&mut store, "one", 100);
    add(&mut store, "two", 100);
    let to = dir.path().join("backup.db");
    store.backup(&to).unwrap();
    assert_eq!(check_backup(&to, None).unwrap(), 2);
    // Those that wait for an undo do not count, in one from another program.
    let side = Connection::open(&to).unwrap();
    side.execute_batch("UPDATE clips SET deleted_at = 1 WHERE preview = 'one'")
        .unwrap();
    drop(side);
    assert_eq!(check_backup(&to, None).unwrap(), 1);

    // Somebody else has put a log there that brings a trigger along.
    let forged = dir.path().join("forged.db");
    fs::copy(&to, &forged).unwrap();
    let other = Connection::open(&forged).unwrap();
    other
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TRIGGER t AFTER INSERT ON formats BEGIN SELECT 1; END;",
        )
        .unwrap();
    let log = dir.path().join("forged.db-wal");
    fs::copy(&log, dir.path().join("backup.db-wal")).unwrap();
    let before = files(dir.path());
    assert_eq!(check_backup(&to, None).unwrap(), 1);
    assert_eq!(files(dir.path()), before);

    drop(other);
    assert!(matches!(check_backup(&forged, None), Err(Error::NotOurs)));
    let missing = check_backup(&dir.path().join("none.db"), None);
    assert!(missing.is_err());
    assert!(!files(dir.path()).contains(&"none.db".into()));
    // Damage in the middle of a page.
    let mut bytes = fs::read(&to).unwrap();
    let page = bytes.len() / 4096 - 2;
    bytes[page * 4096..(page + 1) * 4096].fill(0xa5);
    let damaged = dir.path().join("damaged.db");
    fs::write(&damaged, bytes).unwrap();
    assert!(matches!(check_backup(&damaged, None), Err(Error::Db(_))));
}

// A history with the clip "present", and a backup from when it held "past".
fn two_times(dir: &Path) -> (PathBuf, PathBuf) {
    let (path, to) = (dir.join("clips.db"), dir.join("backup.db"));
    let mut store = open(&path);
    let past = add(&mut store, "past", 100);
    store.backup(&to).unwrap();
    store.delete_now(&[past]).unwrap();
    add(&mut store, "present", 200);
    (path, to)
}

#[test]
fn restore_keeps_the_old_file() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = two_times(dir.path());
    // As after a crash: the newest clip is only in the log.
    let mut store = open(&path);
    add(&mut store, "in the log", 300);
    let [db, log] = ["clips.db", "clips.db-wal"].map(|f| fs::read(dir.path().join(f)).unwrap());
    drop(store);
    fs::write(&path, db).unwrap();
    fs::write(dir.path().join("clips.db-wal"), log).unwrap();

    let backup = fs::read(&to).unwrap();
    let kept = restore(&to, None, &path).unwrap().unwrap();
    assert_eq!(fs::read(&to).unwrap(), backup);
    let names = files(dir.path());
    let kept_name = kept.file_name().unwrap().to_str().unwrap().to_string();
    assert!(!names.iter().any(|n| n.contains("restore")), "{names:?}");
    assert!(
        names.contains(&kept_name) && !names.contains(&"clips.db-wal".into()),
        "{names:?}"
    );
    let mut store = open(&path);
    assert_eq!(previews(&store), ["past"]);
    assert_eq!(find(&store, "past"), ["past"]);
    add(&mut store, "after", 400);
    drop(store);
    assert_eq!(previews(&open(&path)), ["after", "past"]);

    // And back again.
    let second = restore(&kept, None, &path).unwrap().unwrap();
    assert_ne!(second, kept);
    assert_eq!(previews(&open(&path)), ["in the log", "present"]);
    Store::delete_set_aside(&second).unwrap();
}

#[test]
fn apps_are_found_by_their_names_after_a_restore() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = two_times(dir.path());
    fs::remove_file(&to).unwrap();
    let mut store = open(&path);
    settle(&mut store);
    store.set_app_name("editor", "Letters").unwrap();
    store.backup(&to).unwrap();
    drop(store);
    restore(&to, None, &path).unwrap();
    assert_eq!(find(&open(&path), "app:letters"), ["present"]);

    // A backup from before there were such names.
    let old = dir.path().join("old.db");
    let side = Connection::open(&old).unwrap();
    side.execute_batch(concat!(
        include_str!("fixtures/layout-1.sql"),
        include_str!("fixtures/layout-2.sql")
    ))
    .unwrap();
    side.execute_batch("UPDATE clips SET source_app = 'editor'")
        .unwrap();
    drop(side);
    let clips = check_backup(&old, None).unwrap();
    restore(&old, None, &path).unwrap();
    let mut store = open(&path);
    assert_eq!(previews(&store).len() as u64, clips);
    assert!(find(&store, "app:letters").is_empty());
    store.set_app_name("editor", "Letters").unwrap();
    assert_eq!(find(&store, "app:letters"), previews(&store));
}

#[test]
fn a_backup_can_be_restored_where_no_history_is() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = two_times(dir.path());
    fs::remove_file(&path).unwrap();
    fs::write(dir.path().join("clips.db-wal"), "left over").unwrap();
    assert_eq!(restore(&to, None, &path).unwrap(), None);
    assert_eq!(previews(&open(&path)), ["past"]);
}

#[test]
fn restore_refuses_a_file_that_is_not_ours() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = two_times(dir.path());
    let file = |name: &str| dir.path().join(name);
    let changed = |name: &str, sql: &str| {
        fs::copy(&to, file(name)).unwrap();
        let conn = Connection::open(file(name)).unwrap();
        conn.execute_batch(sql).unwrap();
        file(name)
    };
    let trigger = "CREATE TRIGGER t AFTER INSERT ON formats BEGIN SELECT 1; END;";
    let altered = changed("altered.db", trigger);
    let newer = changed("newer.db", "PRAGMA user_version = 99;");
    fs::write(file("empty.db"), "").unwrap();
    let other = Connection::open(file("other.db")).unwrap();
    other
        .execute_batch("CREATE TABLE notes (body TEXT);")
        .unwrap();
    drop(other);
    let mut bytes = fs::read(&to).unwrap();
    bytes.truncate(bytes.len() / 2);
    fs::write(file("cut off.db"), bytes).unwrap();
    fs::write(file("unclosed.db"), fs::read(&to).unwrap()).unwrap();
    fs::write(file("unclosed.db-wal"), "the newest clips").unwrap();

    let before = files(dir.path());
    let refused = |name: &Path| restore(name, None, &path).unwrap_err();
    assert!(matches!(refused(&altered), Error::NotOurs));
    assert!(matches!(
        refused(&newer),
        Error::NewerSchema { found: 99, .. }
    ));
    assert!(matches!(refused(&file("empty.db")), Error::NotOurs));
    assert!(matches!(refused(&file("other.db")), Error::NotOurs));
    assert!(matches!(refused(&file("cut off.db")), Error::Db(_)));
    assert!(matches!(refused(&file("unclosed.db")), Error::NotClosed));
    assert!(matches!(refused(&file("missing.db")), Error::Io(_)));
    let mut after = files(dir.path());
    after.retain(|n| n != "clips.db.lock");
    assert_eq!(after, before);
    assert_eq!(previews(&open(&path)), ["present"]);
}

#[test]
fn restore_refuses_while_the_history_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = two_times(dir.path());
    let mut store = open(&path);
    let refused = restore(&to, None, &path);
    assert!(matches!(refused, Err(Error::StillOpen)), "{refused:?}");
    add(&mut store, "goes on", 300);
    drop(store);
    assert_eq!(previews(&open(&path)), ["goes on", "present"]);
}

#[test]
fn an_encrypted_backup_is_restored_with_its_key_file() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = two_times(dir.path());
    let file = |name: &str| dir.path().join(name);
    let plain = file("plain.db");
    fs::copy(&to, &plain).unwrap();
    let key = lock::encrypt(&to, "then").unwrap();
    assert_eq!(check_backup(&to, Some(&key)).unwrap(), 1);
    assert!(check_backup(&to, None).is_err());

    let before = fs::read(&path).unwrap();
    assert!(matches!(
        restore(&to, None, &path),
        Err(Error::NeedsPassword)
    ));
    assert!(matches!(
        restore(&to, Some(Unlock::Password("wrong")), &path),
        Err(Error::Lock(LockError::WrongPassword))
    ));
    fs::rename(file("backup.db.key"), file("elsewhere")).unwrap();
    assert!(matches!(
        restore(&to, Some(Unlock::Password("then")), &path),
        Err(Error::Lock(LockError::KeyFileMissing))
    ));
    fs::rename(file("elsewhere"), file("backup.db.key")).unwrap();
    assert_eq!(fs::read(&path).unwrap(), before);
    assert!(!files(dir.path()).iter().any(|n| n.contains("restore")));

    restore(&to, Some(Unlock::Password("then")), &path).unwrap();
    let conn = Connection::open(&path).unwrap();
    lock::unlock(&path, "then").unwrap().apply(&conn).unwrap();
    let clip: String = conn
        .query_row("SELECT preview FROM clips", [], |r| r.get(0))
        .unwrap();
    assert_eq!(clip, "past");
    drop(conn);

    // From here on no readable history may take its place.
    let refused = restore(&plain, None, &path);
    assert!(matches!(refused, Err(Error::NotEncrypted)), "{refused:?}");
    fs::remove_file(&path).unwrap();
    let refused = restore(&plain, None, &path);
    assert!(matches!(refused, Err(Error::NotEncrypted)), "{refused:?}");
    fs::write(&path, "").unwrap();
    fs::write(file("clips.db-wal"), "a log").unwrap();
    let refused = restore(&plain, None, &path);
    assert!(matches!(refused, Err(Error::NotEncrypted)), "{refused:?}");
    assert!(file("clips.db-wal").exists() && file("clips.db.key").exists());
    fs::remove_file(file("clips.db-wal")).unwrap();

    // The key file of the history that goes stays with it.
    fs::copy(&to, &path).unwrap();
    let kept = restore(&to, Some(Unlock::Password("then")), &path)
        .unwrap()
        .unwrap();
    let mut key_file = kept.into_os_string();
    key_file.push(".key");
    assert!(Path::new(&key_file).exists());
}

#[test]
fn a_history_is_known_by_any_of_its_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let store = open(&path);
    fs::create_dir(dir.path().join("sub")).unwrap();
    assert!(store.is_at(&path));
    assert!(store.is_at(&dir.path().join("sub/../clips.db")));
    // Closing one of these would drop locks as well.
    assert!(store.is_at(&dir.path().join("clips.db-shm")));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&path, dir.path().join("link")).unwrap();
        fs::hard_link(&path, dir.path().join("hard")).unwrap();
        assert!(store.is_at(&dir.path().join("link")) && store.is_at(&dir.path().join("hard")));
    }
    fs::write(dir.path().join("other.db"), "").unwrap();
    assert!(!store.is_at(&dir.path().join("other.db")));
    assert!(!store.is_at(&dir.path().join("missing.db")));
    assert!(!Store::in_memory().unwrap().is_at(&path));
}

fn settle(store: &mut Store) {
    while store.compact(200).unwrap() == CleanUp::More {}
}

#[test]
fn a_backup_waits_until_no_deleted_text_is_left() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir.path().join("clips.db"));
    for i in 0..300 {
        add(&mut store, &format!("ordinary clip number {i}"), i);
    }
    let secret = "Ω≈ç√∫µ≤Ж";
    let id = add(&mut store, secret, 1000);
    for i in 300..600 {
        add(&mut store, &format!("ordinary clip number {i}"), 1000 + i);
    }
    let to = dir.path().join("backup.db");
    let refused = |store: &Store| {
        assert!(store.holds_deleted_text().unwrap());
        assert!(matches!(store.backup(&to), Err(Error::HoldsDeletedText)));
        assert!(!to.exists());
    };

    store.delete(&[id]).unwrap();
    refused(&store);
    store.end_undo().unwrap();
    while store.purge_deleted(i64::MAX / 2).unwrap() {}
    assert_eq!(store.deleted_waiting().unwrap(), 0);
    refused(&store);
    settle(&mut store);
    store.backup(&to).unwrap();
    // The index holds a text as all the pieces of three letters in it.
    let bytes = fs::read(&to).unwrap();
    let letters: Vec<char> = secret.chars().collect();
    for piece in letters.windows(3) {
        let piece: String = piece.iter().collect();
        assert!(!bytes.windows(piece.len()).any(|b| b == piece.as_bytes()));
    }

    // The same copy once more leaves nothing behind that a backup could hold.
    add(&mut store, "ordinary clip number 7", 3000);
    fs::remove_file(&to).unwrap();
    store.backup(&to).unwrap();
    fs::remove_file(&to).unwrap();
    // An old text and the name of a group are deleted text too.
    let edited = store.recent(1, None).unwrap()[0].id;
    store.set_text(edited, "something else").unwrap();
    refused(&store);
    settle(&mut store);
    let group = store.add_group(None, "Ω≈ç√").unwrap();
    store.remove_group(group, true).unwrap();
    refused(&store);
    while store.undo_delete().unwrap().is_some() {}
    store.remove_group(group, false).unwrap();
    settle(&mut store);
    store.backup(&to).unwrap();
    let name = "Ω≈ç√".as_bytes();
    let bytes = fs::read(&to).unwrap();
    assert!(!bytes.windows(name.len()).any(|b| b == name));
}

#[test]
fn two_backups_to_one_name_do_not_spoil_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let long = "x".repeat(2000);
    let clips: Vec<Incoming> = (0..1500)
        .map(|i| incoming(&format!("clip {i} {long}"), i))
        .collect();
    import(&mut open(&path), &clips);
    for round in 0..10 {
        let to = dir.path().join(format!("backup {round}.db"));
        let back_up = |wait| {
            let store = open(&path);
            thread::sleep(Duration::from_micros(wait));
            store.backup(&to).is_ok()
        };
        let made = thread::scope(|s| {
            let second = s.spawn(|| back_up(round * 1000));
            [back_up(0), second.join().unwrap()]
        });
        assert_eq!(made.iter().filter(|made| **made).count(), 1, "{round}");
        assert_eq!(check_backup(&to, None).unwrap(), 1500, "{round}");
        fs::remove_file(&to).unwrap();
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

fn rows(path: &Path, sql: &str) -> Vec<Vec<Value>> {
    let conn = Connection::open(path).unwrap();
    let mut query = conn.prepare(sql).unwrap();
    let columns = query.column_count();
    query
        .query_map([], |r| (0..columns).map(|i| r.get(i)).collect())
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn assert_sound(path: &Path) {
    assert_eq!(
        rows(path, "PRAGMA integrity_check"),
        [[Value::Text("ok".into())]]
    );
}

#[test]
fn an_import_changes_only_what_it_says() {
    let mut random = Random(11);
    for round in 0..40 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = open(&path);
        let ids: Vec<ClipId> = (0..1 + random.below(15))
            .map(|i| add(&mut store, &format!("clip {i}"), random.below(100) as i64))
            .collect();
        let groups = ["a", "b"].map(|name| store.add_group(None, name).unwrap());
        for (n, id) in ids.iter().enumerate() {
            let one = [*id];
            if random.one_in(4) {
                store.set_pin(&one, Some(Pin::Top)).unwrap();
            }
            if random.one_in(3) {
                let group = groups[random.below(2) as usize];
                store.set_group(&one, Some(group)).unwrap();
            }
            if random.one_in(4) {
                store.set_title(*id, Some(&format!("title {n}"))).unwrap();
            }
            if random.one_in(4) {
                store.set_expires_at(&one, Some(5000 + n as i64)).unwrap();
            }
            if random.one_in(4) {
                store.set_wipe_after_paste(&one, true).unwrap();
            }
            if random.one_in(4) {
                store.set_template(*id, true).unwrap();
            }
            if random.one_in(4) {
                let clip = HotkeyTarget::Clip(*id);
                store.set_hotkey(clip, Some(&format!("key {n}"))).unwrap();
            }
            if random.one_in(4) {
                store.set_keep(&one, true).unwrap();
            }
        }
        store.set_buffer(1, &text("buffered", 0).formats).unwrap();
        for id in &ids {
            if random.one_in(4) {
                store.delete(&[*id]).unwrap();
            }
        }
        if random.one_in(4) {
            store.remove_group(groups[1], true).unwrap();
        }
        let clips: Vec<Incoming> = (0..random.below(25))
            .map(|_| Incoming {
                group: match random.below(3) {
                    0 => vec![],
                    1 => vec!["a".into()],
                    _ => vec!["b".into(), "c".into()],
                },
                keep: random.one_in(3),
                title: random.one_in(3).then(|| "their title".into()),
                ..incoming(
                    &format!("clip {}", random.below(25)),
                    random.below(150) as i64,
                )
            })
            .collect();

        let fixed = [
            "SELECT id, hash, kind, preview, source_app, size, pin, pin_order, expires_at,
                wipe_after_paste, template, hotkey, window_title, page_address, received_from
             FROM clips ORDER BY id",
            "SELECT * FROM formats ORDER BY id",
            "SELECT * FROM buffers ORDER BY id",
            "SELECT * FROM clip_groups ORDER BY id",
        ];
        let moving = "SELECT id, hash, used_at, created_at, keep, group_id, title, deleted_at
             FROM clips ORDER BY id";
        let before = fixed.map(|sql| rows(&path, sql));
        let moving_before = rows(&path, moving);
        import(&mut store, &clips);
        for (sql, before) in fixed.iter().zip(before) {
            assert_eq!(rows(&path, sql)[..before.len()], before, "{round}: {sql}");
        }
        for (before, after) in moving_before.iter().zip(rows(&path, moving)) {
            let came: Vec<&Incoming> = clips
                .iter()
                .filter(|clip| Value::Blob(clip.capture.hash().to_vec()) == before[1])
                .collect();
            if came.is_empty() {
                assert_eq!(before[2..], after[2..], "{round}");
                continue;
            }
            assert_eq!(after[7], Value::Null, "{round}: still deleted");
            let number = |value: &Value| match value {
                Value::Integer(n) => *n,
                other => panic!("{other:?}"),
            };
            let latest = came.iter().map(|clip| clip.capture.at).max().unwrap();
            assert_eq!(number(&after[2]), latest.max(number(&before[2])));
            let kept = came.iter().any(|clip| clip.keep) || number(&before[4]) == 1;
            assert_eq!(number(&after[4]) == 1, kept);
            assert!(before[6] == Value::Null || before[6] == after[6]);
        }
        let in_order = |store: &Store| {
            let list = store.recent(1000, None).unwrap();
            assert!(list.windows(2).all(|two| two[0].seq > two[1].seq));
        };
        in_order(&store);
        while store.undo_delete().unwrap().is_some() {}
        in_order(&store);
        settle(&mut store);
        drop(store);
        assert_sound(&path);
    }
}

// The search index has each clip under its place in the list, which an import can
// change for all of them.
#[test]
fn a_search_finds_after_an_import_what_reading_every_clip_finds() {
    let words: Vec<String> = (0..25)
        .flat_map(|n| [format!("w{n}w"), format!("t{n}t")])
        .chain(["even".into(), "uneven".into()])
        .collect();
    let check = |store: &Store, words: &[String], when: &str| {
        let all = store.recent(1000, None).unwrap();
        for word in words {
            let read: Vec<ClipId> = all
                .iter()
                .filter(|r| {
                    let title = r.title.as_deref().unwrap_or_default();
                    r.preview.contains(word) || title.contains(word)
                })
                .map(|r| r.id)
                .collect();
            let query = Query::parse(word, 0, 0).unwrap();
            let found = store.search(&query, 1000).unwrap();
            let found: Vec<ClipId> = found.into_iter().map(|r| r.id).collect();
            assert_eq!(found, read, "{when}: {word}");
        }
    };
    let mut random = Random(23);
    let mut partly_filled = 0;
    for round in 0..60 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let in_place = |when: &str| {
            assert_eq!(
                rows(&path, "SELECT id FROM clip_text_docsize ORDER BY id"),
                rows(&path, "SELECT seq FROM clips ORDER BY seq"),
                "{when}"
            );
        };
        // So long that the index is only filled again in several steps.
        let long = round % 8 == 0;
        // A search without the index reads all of that, so a few words have to do.
        let words = if long {
            &words[round % 40..][..6]
        } else {
            &words
        };
        let rest = "- ".repeat(if long { 10_000 } else { 1 });
        let words_of = |n: u64| {
            let kind = if n.is_multiple_of(2) {
                "even"
            } else {
                "uneven"
            };
            format!("w{n}w {kind} {rest}")
        };
        let mut store = open(&path);
        store.set_search_budget(Duration::from_secs(60));
        for _ in 0..random.below(20) {
            let (n, at) = (random.below(25), random.below(100) as i64);
            let id = add(&mut store, &words_of(n), at);
            if random.one_in(4) {
                store.set_title(id, Some(&format!("t{n}t"))).unwrap();
            }
        }
        for row in store.recent(1000, None).unwrap() {
            if random.one_in(3) {
                store.delete(&[row.id]).unwrap();
            }
        }
        if long {
            settle(&mut store);
            let side = Connection::open(&path).unwrap();
            side.execute_batch(&format!(
                "INSERT INTO meta (key, value) VALUES ('reindex', {}), ('scrub', 1)",
                i64::MAX
            ))
            .unwrap();
            // The import comes while the old index is being emptied, or while the new
            // one has some of the clips.
            let steps = if random.one_in(3) { 1 } else { 50 };
            let clips = rows(&path, "SELECT id FROM clips").len();
            for _ in 0..steps {
                store.compact(200).unwrap();
                let back = rows(&path, "SELECT id FROM clip_text_docsize").len();
                if (1..clips).contains(&back) {
                    partly_filled += 1;
                    break;
                }
            }
        }
        for _ in 0..1 + random.below(2) {
            let clips: Vec<Incoming> = (0..random.below(25))
                .map(|_| {
                    let (n, at) = (random.below(25), random.below(150) as i64);
                    Incoming {
                        title: random.one_in(3).then(|| format!("t{n}t")),
                        ..incoming(&words_of(n), at)
                    }
                })
                .collect();
            import(&mut store, &clips);
            check(&store, words, &format!("{round}, imported"));
            if !long {
                in_place(&format!("{round}, imported"));
            }
        }
        while store.undo_delete().unwrap().is_some() {}
        check(&store, words, &format!("{round}, undone"));
        settle(&mut store);
        check(&store, words, &format!("{round}, cleaned up"));
        in_place(&format!("{round}, cleaned up"));
        drop(store);
        assert_sound(&path);
    }
    assert!(partly_filled > 1, "{partly_filled}");
}

#[test]
fn an_export_file_with_any_values_does_no_harm() {
    let mut random = Random(5);
    let names = [
        "",
        " ",
        "\0",
        "a\0b",
        "text/plain",
        "text/uri-list",
        "image/png",
        "text/html",
        "\u{202e}x",
        "/",
        "..",
        "é",
    ];
    let dates = [i64::MIN, i64::MIN + 1, -1, 0, 1, 1 << 62, i64::MAX];
    let contents: [&[u8]; 7] = [
        b"",
        b"\0",
        b"\xff\xfe",
        b"abc",
        b"file:///x\r\n",
        &[0x89, b'P', b'N', b'G'],
        b"   ",
    ];
    for round in 0..40 {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = open(&path);
        add(&mut store, "abc", 5);
        let name = |random: &mut Random| names[random.below(12) as usize].to_string();
        let mut file = Writer::new(Vec::new()).unwrap();
        for _ in 0..random.below(20) {
            let formats = (0..random.below(5)).map(|_| Format {
                name: name(&mut random),
                data: contents[random.below(7) as usize].to_vec(),
            });
            let formats = formats.collect();
            let entry = Entry {
                formats,
                source_app: random.one_in(2).then(|| name(&mut random)),
                used_at: dates[random.below(7) as usize],
                title: random.one_in(2).then(|| name(&mut random)),
                group: (0..random.below(65)).map(|_| name(&mut random)).collect(),
                keep: random.one_in(2),
            };
            file.add(&entry).unwrap();
        }
        let file = file.finish().unwrap();
        let done = store.import(read_file(&file), |_| true).unwrap();
        let list = store.recent(1000, None).unwrap();
        assert_eq!(list.len() as u64, 1 + done.added, "{round}");
        store.groups().unwrap();
        for row in &list {
            store.formats(row.id).unwrap();
            store.details(row.id).unwrap();
        }
        find(&store, "abc");
        add(&mut store, "copied after", 1_700_000_000_000);
        assert_eq!(previews(&store)[0], "copied after");
        let ids: Vec<ClipId> = list.iter().map(|row| row.id).collect();
        store.export(&ids, io::sink()).unwrap();
        let limits = Limits {
            max_clips: Some(3),
            max_age_days: Some(30),
            ..Limits::default()
        };
        while store.expire(&limits, 1_700_000_000_000).unwrap() {}
        settle(&mut store);
        drop(store);
        assert_sound(&path);
    }
}

#[test]
fn a_clip_in_too_many_groups_is_not_exported_to_another_one() {
    let mut store = Store::in_memory().unwrap();
    let ids = ["deep enough", "too deep"].map(|s| add(&mut store, s, 1));
    let mut group = None;
    for level in 1..=65 {
        group = Some(store.add_group(group, &format!("level {level}")).unwrap());
        if level == 64 {
            store.set_group(&ids[..1], group).unwrap();
        }
    }
    store.set_group(&ids[1..], group).unwrap();
    let mut file = Vec::new();
    assert_eq!(store.export(&ids, &mut file).unwrap(), 1);
    let entries: Vec<Entry> = Reader::new(&file[..])
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(entries[0].group.len(), 64);
    assert_eq!(entries[0].group[0], "level 1");
}

// A backup with these clips, on which `sql` was run.
fn changed_backup(dir: &Path, clips: i64, sql: &str) -> PathBuf {
    let to = dir.join("backup.db");
    let mut store = Store::in_memory().unwrap();
    let group = store.add_group(None, "a group").unwrap();
    for i in 0..clips {
        let id = add(&mut store, &format!("clip {i}"), i);
        store.set_group(&[id], Some(group)).unwrap();
    }
    store.backup(&to).unwrap();
    Connection::open(&to).unwrap().execute_batch(sql).unwrap();
    to
}

#[test]
fn a_backup_that_cannot_be_listed_is_refused() {
    for broken in [
        "UPDATE clips SET preview = CAST(x'ff41' AS TEXT) WHERE id = 7",
        "UPDATE clip_groups SET name = CAST(x'ff41' AS TEXT)",
        // One wrong bit in the head of a row can do that.
        "UPDATE clips SET preview = CAST(preview AS BLOB) WHERE id = 7",
        "UPDATE clip_groups SET name = CAST(name AS BLOB)",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let backup = changed_backup(dir.path(), 50, broken);
        let checked = check_backup(&backup, None);
        assert!(matches!(checked, Err(Error::Db(_))), "{checked:?}");
        let path = dir.path().join("clips.db");
        assert!(restore(&backup, None, &path).is_err() && !path.exists());
    }
}

const PAGE: usize = 4096;

// The first page of a table or index in a backup, as a place in the file.
fn first_page(backup: &Path, name: &str) -> usize {
    let sql = format!("SELECT rootpage FROM sqlite_schema WHERE name = '{name}'");
    let Value::Integer(page) = rows(backup, &sql)[0][0] else {
        panic!("{name} has no page")
    };
    (page as usize - 1) * PAGE
}

#[test]
fn a_backup_with_an_index_that_misses_clips_is_refused() {
    let dirs = [30, 60].map(|clips| (tempfile::tempdir().unwrap(), clips));
    let [half, full] = dirs
        .each_ref()
        .map(|(dir, clips)| changed_backup(dir.path(), *clips, ""));
    let whole = fs::read(&full).unwrap();
    for index in ["clips_seq", "clips_hash", "clips_group"] {
        let [from, to] = [&half, &full].map(|file| first_page(file, index));
        let mut bytes = whole.clone();
        bytes[to..to + PAGE].copy_from_slice(&fs::read(&half).unwrap()[from..from + PAGE]);
        assert!(bytes != whole, "{index}");
        let bad = full.with_file_name("bad.db");
        fs::write(&bad, bytes).unwrap();
        let checked = check_backup(&bad, None);
        assert!(matches!(checked, Err(Error::Db(_))), "{index}: {checked:?}");
    }
}

// SEED and ROUNDS change what the slow tests try.
fn setting(name: &str, usual: u64) -> u64 {
    let set = std::env::var(name).ok();
    set.and_then(|n| n.parse().ok()).unwrap_or(usual)
}

#[test]
#[ignore = "slow, run it in release"]
fn a_backup_with_one_wrong_bit_can_be_listed_or_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let whole = fs::read(changed_backup(dir.path(), 200, "")).unwrap();
    let bad = dir.path().join("bad.db");
    let mut random = Random(setting("SEED", 5));
    let mut passed = 0;
    for round in 0..setting("ROUNDS", 6000) {
        let mut bytes = whole.clone();
        bytes[random.below(whole.len() as u64) as usize] ^= 1 << random.below(8);
        fs::write(&bad, bytes).unwrap();
        if check_backup(&bad, None).is_ok() {
            passed += 1;
            let listed = open(&bad).recent(1000, None);
            assert!(listed.is_ok(), "{round}: {listed:?}");
        }
    }
    println!("{passed} passed the check");
}

#[test]
#[ignore = "slow, run it in release"]
fn a_backup_that_passes_the_check_is_usable() {
    let mut random = Random(setting("SEED", 1));
    let dir = tempfile::tempdir().unwrap();
    let mut store = open(&dir.path().join("clips.db"));
    let clips: Vec<Incoming> = (0..400)
        .map(|i| {
            let words = "word ".repeat(if i % 40 == 0 { 1800 } else { 12 });
            organised(&format!("clip {i} {words}"), i, &["group"], "title")
        })
        .collect();
    import(&mut store, &clips);
    let good = dir.path().join("good.db");
    store.backup(&good).unwrap();
    let whole = fs::read(&good).unwrap();
    let pages = (whole.len() / PAGE) as u64;
    let (mut passed, mut wrong) = (0, Vec::new());
    for round in 0..setting("ROUNDS", 1500) {
        let mut bytes = whole.clone();
        let page = random.below(pages) as usize * PAGE;
        match random.below(5) {
            0 => bytes[page..page + PAGE].fill(0),
            1 => {
                for _ in 0..1 + random.below(4) {
                    bytes[page + random.below(PAGE as u64) as usize] = random.below(256) as u8;
                }
            }
            2 => {
                let from = random.below(pages) as usize * PAGE;
                bytes.copy_within(from..from + PAGE, page);
            }
            3 => bytes[page + random.below(40) as usize] ^= 1 << random.below(8),
            _ => bytes.truncate(whole.len() - PAGE * (1 + random.below(5) as usize)),
        }
        let bad = dir.path().join("bad.db");
        fs::write(&bad, bytes).unwrap();
        let Ok(said) = check_backup(&bad, None) else {
            continue;
        };
        passed += 1;
        let here = tempfile::tempdir_in(dir.path()).unwrap();
        let path = here.path().join("clips.db");
        // Returns what is not as it should be.
        let used = || -> Result<Vec<&str>, Error> {
            restore(&bad, None, &path)?;
            let opened = Store::open(&path)?;
            let mut store = opened.store;
            let list = store.recent(1000, None)?;
            let mut formats = true;
            for row in &list {
                formats &= store.formats(row.id)?.len() == 1;
            }
            store.add(&text("a new one", 5000))?;
            store.delete_now(&[list[5].id])?;
            while store.compact(200)? == CleanUp::More {}
            let found = store.search(&Query::parse("clip 17 ", 0, 0).unwrap(), 10)?;
            let all = [
                ("set aside", opened.recovered_from.is_none()),
                ("number of clips", (said, list.len()) == (400, 400)),
                ("formats", formats),
                ("search", !found.is_empty()),
                ("damage", !store.is_damaged()?),
            ];
            let wrong = all.into_iter().filter(|(_, right)| !right);
            Ok(wrong.map(|(what, _)| what).collect())
        };
        match used() {
            Ok(what) if what.is_empty() => {}
            other => wrong.push((round, other)),
        }
    }
    println!(
        "{passed} passed the check, {} of them wrong: {wrong:?}",
        wrong.len()
    );
    assert!(wrong.len() * 100 <= passed);
}

// The history at `path` gets damaged and is set aside at the next start, which is
// returned.
fn damage(path: &Path) -> PathBuf {
    let mut bytes = fs::read(path).unwrap();
    bytes[100..200].fill(0xff);
    fs::write(path, bytes).unwrap();
    Store::open(path).unwrap().recovered_from.unwrap()
}

fn to_rescue(path: &Path) -> Option<PathBuf> {
    Store::open(path).unwrap().recovered_from
}

#[test]
fn a_restore_does_not_end_the_rescue_of_a_damaged_history() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = (dir.path().join("clips.db"), dir.path().join("backup.db"));
    let mut store = open(&path);
    add(&mut store, "yesterday", 1);
    store.backup(&to).unwrap();
    add(&mut store, "today", 2);
    drop(store);
    let first = damage(&path);
    let kept = restore(&to, None, &path).unwrap().unwrap();
    assert_eq!(to_rescue(&path), Some(first.clone()));
    assert_eq!(previews(&open(&path)), ["yesterday"]);
    // One that was in use, and not written by `backup`, takes the note as well.
    restore(&kept, None, &path).unwrap();
    assert_eq!(to_rescue(&path), Some(first.clone()));

    // This backup waits for the first one itself. The one that the present history
    // waits for wins, and it names the first one in turn.
    let store = open(&path);
    fs::remove_file(&to).unwrap();
    store.backup(&to).unwrap();
    drop(store);
    let second = damage(&path);
    restore(&to, None, &path).unwrap();
    assert_eq!(to_rescue(&path), Some(second));
    // Nothing is left to wait for in the present one, so the backup's own note counts.
    let store = open(&path);
    store.forget_recovered().unwrap();
    store.forget_recovered().unwrap();
    drop(store);
    assert_eq!(to_rescue(&path), None);
    restore(&to, None, &path).unwrap();
    assert_eq!(to_rescue(&path), Some(first));
}

#[test]
fn a_history_that_was_only_just_set_aside_is_rescued_after_a_restore_too() {
    // The second one is a copy from before an update, when the history itself is lost.
    for name in ["damaged-1", "before-update-0000000000001"] {
        let dir = tempfile::tempdir().unwrap();
        let (path, to) = two_times(dir.path());
        let left = dir.path().join(format!("clips.db.{name}"));
        // As if the program had ended before it could start a new history.
        fs::rename(&path, &left).unwrap();
        assert_eq!(restore(&to, None, &path).unwrap(), None);
        assert_eq!(to_rescue(&path), Some(left));
    }
}

// SQLite cannot open its log while a folder has that name.
#[test]
fn a_restore_waits_while_nobody_can_read_what_is_still_to_be_rescued() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = two_times(dir.path());
    let damaged = damage(&path);
    let before = fs::read(&path).unwrap();
    let in_the_way = dir.path().join("clips.db-wal");
    let _ = fs::remove_file(&in_the_way);
    fs::create_dir(&in_the_way).unwrap();
    let refused = restore(&to, None, &path);
    assert!(matches!(refused, Err(Error::Db(_))), "{refused:?}");
    assert!(fs::read(&path).unwrap() == before);
    fs::remove_dir(&in_the_way).unwrap();
    restore(&to, None, &path).unwrap();
    assert_eq!(to_rescue(&path), Some(damaged));
}

#[test]
fn a_restore_mends_a_history_whose_notes_are_broken() {
    for broken in [
        "DROP TABLE meta",
        "INSERT INTO meta VALUES ('recovered', x'ff')",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (path, to) = two_times(dir.path());
        Connection::open(&path)
            .unwrap()
            .execute_batch(broken)
            .unwrap();
        assert!(restore(&to, None, &path).unwrap().is_some(), "{broken}");
        assert_eq!(previews(&open(&path)), ["past"], "{broken}");
    }
}

#[test]
fn a_restore_keeps_the_log_beside_an_empty_history() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = (dir.path().join("clips.db"), dir.path().join("backup.db"));
    let mut store = open(&path);
    add(&mut store, "past", 1);
    store.backup(&to).unwrap();
    add(&mut store, "only in the log", 2);
    let log = fs::read(dir.path().join("clips.db-wal")).unwrap();
    assert!(!log.is_empty());
    let there = tempfile::tempdir().unwrap();
    let empty = there.path().join("clips.db");
    fs::write(&empty, "").unwrap();
    fs::write(there.path().join("clips.db-wal"), &log).unwrap();
    restore(&to, None, &empty).unwrap();
    let is_the_log = |name: &String| fs::read(there.path().join(name)).unwrap() == log;
    assert!(files(there.path()).iter().any(is_the_log));
}

// As a restore leaves it that ended before the copy got its name.
fn half_restored(dir: &Path) -> PathBuf {
    let (path, past) = (dir.join("clips.db"), dir.join("past.db"));
    add(&mut open(&past), "past", 1);
    lock::encrypt(&past, "then").unwrap();
    for ending in ["", ".key"] {
        let copy = dir.join(format!("clips.db.restore{ending}"));
        fs::copy(dir.join(format!("past.db{ending}")), copy).unwrap();
    }
    path
}

#[test]
fn a_clean_up_finishes_a_restore() {
    // The second time the key file of the history that went is still there.
    for encrypted in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = half_restored(dir.path());
        add(&mut open(&dir.path().join("present.db")), "present", 1);
        if encrypted {
            lock::encrypt(&dir.path().join("present.db"), "now").unwrap();
            fs::rename(
                dir.path().join("present.db.key"),
                dir.path().join("clips.db.key"),
            )
            .unwrap();
        }
        let kept = dir.path().join("clips.db.kept-9999999999999");
        fs::rename(dir.path().join("present.db"), kept).unwrap();
        assert_eq!(lock::clean_up(&path).unwrap(), Found::Encrypted);
        lock::unlock(&path, "then").unwrap();
    }
}

// A copy that nobody could delete must not take the place of a history that a change of
// the encryption was about to give its name back.
#[test]
fn a_clean_up_prefers_the_history_to_a_copy_that_was_left() {
    let dir = tempfile::tempdir().unwrap();
    let path = half_restored(dir.path());
    add(&mut open(&path.with_extension("db.old")), "present", 1);
    assert_eq!(lock::clean_up(&path).unwrap(), Found::Plain);
    assert_eq!(previews(&open(&path)), ["present"]);
}

#[test]
fn a_backup_cannot_name_a_file_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = two_times(dir.path());
    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let names = ["clips.db.kept-1", "elsewhere/clips.db.kept-1", "notes.txt"];
    for name in names {
        fs::write(dir.path().join(name), "").unwrap();
    }
    let absolute = elsewhere.join("clips.db.kept-1");
    for (name, counts) in [
        (absolute.to_str().unwrap(), false),
        (names[1], false),
        ("../clips.db.kept-1", false),
        (names[2], false),
        (names[0], true),
    ] {
        let side = Connection::open(&to).unwrap();
        side.execute(
            "INSERT OR REPLACE INTO meta VALUES ('recovered', ?1)",
            [name],
        )
        .unwrap();
        drop(side);
        restore(&to, None, &path).unwrap();
        assert_eq!(to_rescue(&path).is_some(), counts, "{name}");
        if counts {
            continue;
        }
        // It leads no further when it is given up either.
        open(&path).forget_recovered().unwrap();
        assert_eq!(to_rescue(&path), None, "{name}");
    }
}

#[test]
fn a_history_can_be_restored_from_itself_and_from_what_was_set_aside() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    add(&mut open(&path), "mine", 1);
    let first = restore(&path, None, &path).unwrap().unwrap();
    assert_eq!(previews(&open(&path)), ["mine"]);
    let second = restore(&first, None, &path).unwrap().unwrap();
    assert_eq!(previews(&open(&path)), ["mine"]);
    assert!(first.exists() && second.exists());
}

#[test]
fn an_old_backup_with_a_damaged_index_can_still_be_rescued() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = (dir.path().join("clips.db"), dir.path().join("old.db"));
    let old = Connection::open(&to).unwrap();
    old.execute_batch(include_str!("fixtures/layout-1.sql"))
        .unwrap();
    old.execute_batch("DELETE FROM clip_text_data WHERE id = 10")
        .unwrap();
    drop(old);
    let clips = check_backup(&to, None).unwrap();
    restore(&to, None, &path).unwrap();
    let opened = Store::open(&path).unwrap();
    let mut store = opened.store;
    assert!(previews(&store).is_empty());
    let mut rescue = Rescue::open(&opened.recovered_from.unwrap(), &store).unwrap();
    while rescue.step(&mut store).unwrap() {}
    assert_eq!(clips, 3);
    let words = ["ısı ölçer", "budget.xlsx", "first words"];
    assert_eq!(previews(&store), words);
}

#[test]
fn a_foreign_key_file_beside_the_backup_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    for name in ["now.db", "past.db", "foreign.db"] {
        add(&mut open(&at(name)), name, 1);
        lock::encrypt(&at(name), "secret").unwrap();
    }
    fs::copy(at("foreign.db.key"), at("past.db.key")).unwrap();
    let before = fs::read(at("now.db")).unwrap();
    let refused = restore(
        &at("past.db"),
        Some(Unlock::Password("secret")),
        &at("now.db"),
    );
    assert!(
        matches!(refused, Err(Error::Lock(LockError::KeyDoesNotFit))),
        "{refused:?}"
    );
    assert_eq!(fs::read(at("now.db")).unwrap(), before);
    assert!(
        !files(dir.path())
            .iter()
            .any(|name| name.contains("restore"))
    );
}

#[test]
fn a_key_opens_a_backup_only_with_the_key_file_that_it_belongs_to() {
    let dir = tempfile::tempdir().unwrap();
    let (path, to) = two_times(dir.path());
    let key = lock::encrypt(&to, "then").unwrap();
    let foreign = dir.path().join("foreign.db");
    add(&mut open(&foreign), "foreign", 1);
    let foreign_key = lock::encrypt(&foreign, "then").unwrap();
    let key_file = dir.path().join("backup.db.key");
    let whole = fs::read_to_string(&key_file).unwrap();
    let password = whole.find("password").unwrap();
    let refused = |key| {
        let refused = restore(&to, Some(Unlock::Key(key)), &path).unwrap_err();
        assert_eq!(previews(&open(&path)), ["present"]);
        match refused {
            Error::Lock(why) => why,
            other => panic!("{other:?}"),
        }
    };
    assert!(matches!(refused(&foreign_key), LockError::WrongKey));
    // Both keep the line by which the key is recognised, and no password opens them.
    let cut_off = &whole[..password];
    let damaged = format!("{}00\n", whole.trim_end());
    for text in [cut_off, &damaged] {
        fs::write(&key_file, text).unwrap();
        assert!(matches!(refused(&key), LockError::KeyFileDamaged));
    }
    fs::remove_file(&key_file).unwrap();
    assert!(matches!(refused(&key), LockError::KeyFileMissing));

    fs::write(&key_file, damaged).unwrap();
    lock::change_password(&to, &key, "now").unwrap();
    restore(&to, Some(Unlock::Key(&key)), &path).unwrap();
    let conn = Connection::open(&path).unwrap();
    lock::unlock(&path, "now").unwrap().apply(&conn).unwrap();
    let clip: String = conn
        .query_row("SELECT preview FROM clips", [], |r| r.get(0))
        .unwrap();
    assert_eq!(clip, "past");
}
