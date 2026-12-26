use hoardling_core::{
    Added, Capture, CleanUp, ClipId, Error, Format, HotkeyTarget, Incoming, Limits, Origin, Pin,
    Query, Rescue, Store,
};
use rusqlite::Connection;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn clip(formats: &[(&str, &[u8])], at: i64) -> Capture {
    Capture {
        formats: formats
            .iter()
            .map(|(name, data)| Format {
                name: (*name).into(),
                data: data.to_vec(),
            })
            .collect(),
        source_app: Some("editor".into()),
        at,
        origin: Origin::default(),
    }
}

fn text(s: &str, at: i64) -> Capture {
    clip(&[("text/plain", s.as_bytes())], at)
}

fn add(store: &mut Store, c: &Capture) -> ClipId {
    match store.add(c).unwrap() {
        Added::New(id) | Added::Moved(id) | Added::Restored(id) => id,
        Added::TooLarge => panic!("too large"),
    }
}

fn open(path: &Path) -> Store {
    Store::open(path).unwrap().store
}

// The folder has to outlive the paths: the history to copy from and a new one.
fn two_histories() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = (dir.path().join("old.db"), dir.path().join("new.db"));
    (dir, old, new)
}

// Returns how many clips were copied and how many could not be read.
fn rescue_all(old: &Path, store: &mut Store) -> (u64, u64) {
    let mut rescue = Rescue::open(old, store).unwrap();
    let mut steps = 0;
    while rescue.step(store).unwrap() {
        steps += 1;
        assert!(steps < 100_000, "this never ends");
    }
    (rescue.copied, rescue.unreadable)
}

// What a person sees of each clip, newest first.
fn clips(store: &Store) -> Vec<String> {
    let rows = store.recent(1_000_000, None).unwrap();
    rows.iter()
        .map(|r| {
            let formats = store.formats(r.id).unwrap();
            format!(
                "{:?} {} {:?} {} {} {formats:?}",
                r.kind, r.preview, r.source_app, r.used_at, r.size
            )
        })
        .collect()
}

fn previews(store: &Store) -> Vec<String> {
    let rows = store.recent(1000, None).unwrap();
    rows.into_iter().map(|r| r.preview).collect()
}

fn column(path: &Path, sql: &str) -> Vec<String> {
    let side = Connection::open(path).unwrap();
    let mut stmt = side.prepare(sql).unwrap();
    let values = stmt.query_map([], |r| r.get(0)).unwrap();
    values.collect::<Result<_, _>>().unwrap()
}

fn sql(path: &Path, statements: &str) {
    let side = Connection::open(path).unwrap();
    side.execute_batch(statements).unwrap();
}

#[test]
fn every_clip_comes_back_with_its_formats_times_and_place() {
    let (dir, old, new) = two_histories();
    let kept = dir.path().join("kept");
    let mut store = open(&old);
    let first = add(&mut store, &text("the first words", 10));
    add(
        &mut store,
        &clip(
            &[("text/plain", b"both"), ("text/html", b"<b>both</b>")],
            20,
        ),
    );
    add(&mut store, &clip(&[("image/png", &[7; 100_000])], 30));
    add(
        &mut store,
        &clip(&[("text/uri-list", b"file:///a/notes.txt")], 40),
    );
    add(&mut store, &text("copied again since", 50));
    store.touch(first, 60).unwrap();
    let before = clips(&store);
    drop(store);
    sql(
        &old,
        "UPDATE clips SET keep = 1 WHERE preview IN ('both', 'copied again since')",
    );
    // The last clip is only in the log.
    let mut store = open(&old);
    add(&mut store, &text("in the log", 70));
    fs::write(&kept, fs::read(&old).unwrap()).unwrap();
    let log = fs::read(dir.path().join("old.db-wal")).unwrap();
    fs::write(dir.path().join("kept-wal"), log).unwrap();
    let files = || ["kept", "kept-wal"].map(|f| fs::read(dir.path().join(f)).unwrap());
    let unchanged = files();

    let mut store = open(&new);
    add(&mut store, &text("fresh", 100));
    add(&mut store, &text("copied again since", 110));
    assert_eq!(rescue_all(&kept, &mut store), (6, 0));

    let after = clips(&store);
    assert!(after[0].contains("copied again since") && after[0].contains(" 110 "));
    assert!(after[1].contains("fresh"));
    assert!(after[2].contains("in the log"));
    let rest: Vec<_> = before
        .into_iter()
        .filter(|c| !c.contains("copied again since"))
        .collect();
    assert_eq!(after[3..], rest);
    for word in ["first words", "both", "notes.txt", "in the log"] {
        let found = store
            .search(&Query::parse(word, 0, 0).unwrap(), 10)
            .unwrap();
        assert_eq!(found.len(), 1, "{word}");
    }
    add(&mut store, &text("the newest", 120));
    assert_eq!(previews(&store)[0], "the newest");
    drop(store);
    let times = "SELECT preview || ' ' || created_at || ' ' || keep FROM clips ORDER BY preview";
    assert_eq!(
        column(&new, times),
        [
            "Image 30 0",
            "both 20 1",
            "copied again since 50 1",
            "fresh 100 0",
            "in the log 70 0",
            "notes.txt 40 0",
            "the first words 10 0",
            "the newest 120 0",
        ]
    );
    assert!(files() == unchanged);
}

const ORGANISED: &str =
    "SELECT c.preview || ': ' || COALESCE(p.name || '/', '') || COALESCE(g.name, '')
        || ' ' || COALESCE(c.title, '') || ' ' || COALESCE(c.pin || '.' || c.pin_order, '')
        || ' ' || COALESCE(c.expires_at, '') || COALESCE(c.hotkey, '')
     FROM clips c LEFT JOIN clip_groups g ON g.id = c.group_id
     LEFT JOIN clip_groups p ON p.id = g.parent ORDER BY c.preview";

// Without that, what a rescued clip says is still in the file after it was deleted.
#[test]
fn a_rescued_clip_is_in_the_index_at_its_place_alone() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    for i in 0..5 {
        add(&mut store, &text(&format!("old {i}"), i));
    }
    drop(store);
    let mut store = open(&new);
    add(&mut store, &text("new one", 100));
    assert_eq!(rescue_all(&old, &mut store), (5, 0));
    let list = column(&new, "SELECT CAST(seq AS TEXT) FROM clips ORDER BY seq");
    assert_eq!(list.len(), 6);
    let indexed = "SELECT CAST(id AS TEXT) FROM clip_text_docsize ORDER BY id";
    assert_eq!(column(&new, indexed), list);
}

#[test]
fn apps_are_found_by_their_names_after_a_rescue() {
    let (dir, old, new) = two_histories();
    let mut store = open(&old);
    for (i, app) in ["org.a", "org.b", "org.c"].iter().enumerate() {
        let mut copy = text(app, i as i64);
        copy.source_app = Some((*app).into());
        add(&mut store, &copy);
    }
    store.set_app_name("org.a", "Letters").unwrap();
    store.set_app_name("org.b", "Pictures").unwrap();
    drop(store);
    let find = |store: &Store, input: &str| -> Vec<String> {
        let q = Query::parse(input, 0, 0).unwrap();
        let rows = store.search(&q, 10).unwrap();
        rows.into_iter().map(|r| r.preview).collect()
    };

    let mut store = open(&new);
    // The name that was seen last is the one that counts.
    store.set_app_name("org.b", "Photos").unwrap();
    assert_eq!(rescue_all(&old, &mut store), (3, 0));
    assert_eq!(find(&store, "app:letters"), ["org.a"]);
    assert_eq!(find(&store, "app:photos"), ["org.b"]);
    assert!(find(&store, "app:pictures").is_empty());

    // The clips come without the names if those cannot be read.
    damage_pages(&old, "apps", "leaf", &[0]);
    let mut store = open(&dir.path().join("third.db"));
    assert_eq!(rescue_all(&old, &mut store), (3, 0));
    assert!(find(&store, "app:letters").is_empty());
    assert_eq!(find(&store, "app:org."), ["org.c", "org.b", "org.a"]);
}

#[test]
fn a_history_of_an_older_layout_comes_back() {
    let first = include_str!("fixtures/layout-1.sql");
    let second = concat!(
        include_str!("fixtures/layout-1.sql"),
        include_str!("fixtures/layout-2.sql")
    );
    for (layout, listed) in [(first, ""), (second, "WHERE deleted_at IS NULL")] {
        let (_dir, old, new) = two_histories();
        sql(&old, layout);
        let previews_before = format!("SELECT preview FROM clips {listed} ORDER BY seq DESC");
        let before = column(&old, &previews_before);
        assert!(!before.is_empty());

        let mut store = open(&new);
        // The hashes in these files are made up, so no clip counts as whole.
        assert_eq!(rescue_all(&old, &mut store), (0, before.len() as u64));
        assert_eq!(previews(&store), before);
    }
}

#[test]
fn groups_titles_and_pins_come_back() {
    let (_dir, old, new) = two_histories();
    for (path, names) in [(&old, ["a", "b", "c", "d", "e"].as_slice()), (&new, &["d"])] {
        let mut store = open(path);
        for (i, name) in names.iter().enumerate() {
            add(&mut store, &text(name, i as i64));
        }
        drop(store);
    }
    sql(
        &old,
        "INSERT INTO clip_groups (id, parent, name, deleted_at)
            VALUES (5, NULL, 'work', NULL), (6, 5, 'mail', NULL), (7, NULL, 'gone', 9);
         UPDATE clips SET group_id = 6, title = 'greeting', pin = 1, pin_order = 3,
            hotkey = 'F5' WHERE preview = 'a';
         UPDATE clips SET group_id = 5, expires_at = 77 WHERE preview = 'b';
         UPDATE clips SET group_id = 7 WHERE preview = 'c';
         UPDATE clips SET group_id = 5, title = 'old', pin = 0, pin_order = 1 WHERE preview = 'd';
         UPDATE clips SET deleted_at = 8 WHERE preview = 'e';",
    );
    sql(
        &new,
        "INSERT INTO clip_groups (id, name) VALUES (1, 'other'), (2, 'work');
         UPDATE clips SET title = 'new' WHERE preview = 'd'",
    );
    let mut store = open(&new);
    assert_eq!(rescue_all(&old, &mut store), (4, 0));
    drop(store);
    assert_eq!(
        column(&new, ORGANISED),
        [
            "a: work/mail greeting 1.3 F5",
            "b: work   77",
            "c:    ",
            "d: work new 0.1 "
        ]
    );
    let groups = "SELECT name FROM clip_groups ORDER BY id";
    assert_eq!(column(&new, groups), ["other", "work", "mail"]);
}

// Overwrites pages of a table or an index with zeros: the first, the one in the
// middle or the last for 0, 50 and 100. No store may be open.
fn damage_pages(path: &Path, table: &str, kind: &str, percents: &[usize]) {
    let pages = column(
        path,
        &format!(
            "SELECT CAST(pageno AS TEXT) FROM dbstat
             WHERE name = '{table}' AND pagetype = '{kind}' ORDER BY path"
        ),
    );
    let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
    for percent in percents {
        let page: u64 = pages[(pages.len() - 1) * percent / 100].parse().unwrap();
        file.seek(SeekFrom::Start((page - 1) * 4096)).unwrap();
        file.write_all(&[0; 4096]).unwrap();
    }
}

#[test]
fn what_damage_has_cost_is_counted_and_the_rest_comes_back() {
    const CLIPS: u64 = 500;
    let (dir, whole, _) = two_histories();
    let mut store = open(&whole);
    for i in 0..CLIPS as i64 {
        let words = format!("clip {i} {}", "words ".repeat(20));
        let html = format!("<i>{i}</i>");
        add(
            &mut store,
            &clip(
                &[
                    ("text/plain", words.as_bytes()),
                    ("text/html", html.as_bytes()),
                ],
                i,
            ),
        );
    }
    let before = clips(&store);
    drop(store);

    // The most that may be lost: what one page holds, and all that is below it.
    for (table, kind, most) in [
        ("clips", "leaf", 60),
        ("formats", "leaf", 40),
        ("formats_clip", "leaf", 0),
        ("clips_seq", "leaf", 0),
        ("clips_hash", "leaf", 0),
        ("clip_text_data", "leaf", 0),
        // The only page above the leaves.
        ("clips", "internal", CLIPS),
        ("formats", "internal", CLIPS),
        ("formats_clip", "internal", 0),
    ] {
        for percent in [0, 50, 100] {
            let what = format!("{table} {kind} {percent}");
            let old = dir.path().join("damaged.db");
            fs::copy(&whole, &old).unwrap();
            damage_pages(&old, table, kind, &[percent]);
            let new = tempfile::tempdir().unwrap();
            let mut store = open(&new.path().join("clips.db"));
            let (copied, unreadable) = rescue_all(&old, &mut store);
            assert!(unreadable <= most, "{what}: {unreadable}");
            assert_eq!(unreadable == 0, most == 0, "{what}: {unreadable}");
            let after = clips(&store);
            let whole: Vec<_> = before.iter().filter(|c| after.contains(c)).collect();
            assert_eq!(whole.len() as u64, copied, "{what}");
            // Nothing is missing that is not counted.
            assert_eq!(copied + unreadable, CLIPS, "{what}");
        }
    }
}

#[test]
fn a_clip_that_is_read_in_part_comes_back_in_part() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    let picture = [7; 50_000];
    add(&mut store, &text("before", 1));
    add(
        &mut store,
        &clip(&[("text/plain", b"a caption"), ("text/html", &picture)], 2),
    );
    add(&mut store, &clip(&[("image/png", &picture)], 3));
    add(&mut store, &clip(&[("image/png", &[9; 50_000])], 4));
    add(&mut store, &text("after", 5));
    drop(store);
    // SQLite does not notice the last of them, since no other page follows it.
    damage_pages(&old, "formats", "overflow", &[0, 50, 100]);

    let mut store = open(&new);
    assert_eq!(rescue_all(&old, &mut store), (2, 3));
    assert_eq!(previews(&store), ["after", "Image", "a caption", "before"]);
    let part = &store.recent(4, None).unwrap()[2];
    assert_eq!((part.used_at, part.size), (2, 9));
}

// SQLite does not notice every damaged byte. A wrong value must not end up in the
// new history, where a list or a timer could then not be read.
#[test]
fn a_value_of_the_wrong_kind_is_left_out_and_the_clip_comes_back() {
    let damaged = [
        "source_app = x'ff00'",
        "source_app = CAST(x'ff00' AS TEXT)",
        "created_at = 'then'",
        "used_at = 'then'",
        "keep = 'yes'",
        "pin = 'top', keep = 0",
        "pin_order = x'01'",
        "expires_at = 'soon'",
        "wipe_after_paste = 'no'",
        "template = 'no'",
        "title = x'ff'",
        "window_title = x'ff'",
        "page_address = x'ff'",
        "received_from = x'ff'",
        "group_id = 'work'",
        "hotkey = x'ff'",
        "hash = 'none'",
        "size = 'large'",
    ];
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    add(&mut store, &text("whole", 1));
    for (i, change) in damaged.iter().enumerate() {
        add(&mut store, &text(change, i as i64 + 2));
    }
    drop(store);
    for (i, change) in damaged.iter().enumerate() {
        let change = format!("UPDATE clips SET {change} WHERE id = {}", i + 2);
        sql(&old, &format!("PRAGMA foreign_keys = OFF; {change}"));
    }

    let mut store = open(&new);
    assert_eq!(rescue_all(&old, &mut store), (1, damaged.len() as u64));
    let mut expected = damaged.to_vec();
    expected.reverse();
    expected.push("whole");
    assert_eq!(previews(&store), expected);
    assert_eq!(store.next_expiry().unwrap(), None);
    for row in store.recent(100, None).unwrap() {
        assert!(store.details(row.id).unwrap().is_some());
    }
    assert!(!store.is_damaged().unwrap());

    // The limits spare what could have been protected, and a clip is not old
    // because its time is lost.
    let rule = Limits {
        max_age_days: Some(1),
        ..Limits::default()
    };
    while store.expire(&rule, 86_400_000 + 100).unwrap() {}
    assert_eq!(
        previews(&store),
        [
            "hotkey = x'ff'",
            "group_id = 'work'",
            "pin = 'top', keep = 0",
            "keep = 'yes'",
            "used_at = 'then'",
        ]
    );
}

#[test]
fn a_clip_whose_place_or_time_of_deletion_is_damaged_comes_back() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    for (i, name) in ["a", "b", "c"].iter().enumerate() {
        add(&mut store, &text(name, i as i64));
    }
    drop(store);
    sql(
        &old,
        "UPDATE clips SET deleted_at = 'then' WHERE id = 2;
         UPDATE clips SET seq = 'last' WHERE id = 3;",
    );
    let mut store = open(&new);
    assert_eq!(rescue_all(&old, &mut store), (3, 0));
    assert_eq!(previews(&store), ["b", "a", "c"]);
}

#[test]
fn starting_again_copies_only_the_rest() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    for i in 0..500 {
        add(&mut store, &text(&format!("clip {i}"), i));
    }
    let before = clips(&store);
    drop(store);
    let mut store = open(&new);
    let mut rescue = Rescue::open(&old, &store).unwrap();
    while rescue.copied < 100 {
        assert!(rescue.step(&mut store).unwrap());
    }
    let some = rescue.copied as usize;
    drop(rescue);
    // The ones used last come first.
    assert_eq!(clips(&store), before[..some]);
    drop(store);
    let mut store = open(&new);
    assert_eq!(rescue_all(&old, &mut store), (500, 0));
    assert_eq!(clips(&store), before);
}

// Copies at least the first clips of a history and stops before the last ones.
fn begin_to_rescue(old: &Path, store: &mut Store, clips: u64) {
    let mut rescue = Rescue::open(old, store).unwrap();
    while rescue.copied < clips {
        assert!(rescue.step(store).unwrap());
    }
}

// Copies 300 clips and does something else when 100 of them are there.
fn rescue_around(new: &Path, old: &Path, between: impl FnOnce(&mut Store)) -> Store {
    let mut store = open(old);
    for i in 0..300 {
        add(&mut store, &text(&format!("w{i}w"), i * 10));
    }
    drop(store);
    let mut store = open(new);
    let mut rescue = Rescue::open(old, &store).unwrap();
    while rescue.copied < 100 {
        assert!(rescue.step(&mut store).unwrap());
    }
    between(&mut store);
    while rescue.step(&mut store).unwrap() {}
    assert_eq!((rescue.copied, rescue.unreadable), (300, 0));
    store
}

fn import_one(store: &mut Store, s: &str, at: i64) {
    let one = Incoming {
        capture: text(s, at),
        group: Vec::new(),
        keep: false,
        title: None,
        app_name: None,
    };
    let read = |each: &mut hoardling_core::Clips<'_>| {
        each(Ok(one.clone()));
        Ok::<_, ()>(())
    };
    assert_eq!(store.import(read, |_| true).unwrap().added, 1);
}

#[test]
fn an_import_during_a_rescue_costs_no_clip() {
    let (_dir, old, new) = two_histories();
    let store = rescue_around(&new, &old, |store| import_one(store, "an old one", 5));
    assert_eq!(previews(&store).len(), 301);
}

#[test]
fn an_import_during_a_rescue_leaves_the_undo() {
    let (_dir, old, new) = two_histories();
    let mut store = rescue_around(&new, &old, |store| {
        let lowest = store.recent(1000, None).unwrap().last().unwrap().id;
        store.delete(&[lowest]).unwrap();
        import_one(store, "between them", 2500);
    });
    assert_eq!(store.undo_delete().unwrap(), Some(1));
    store.end_undo().unwrap();
    while store.purge_deleted(i64::MAX / 2).unwrap() {}
    while store.compact(200).unwrap() == CleanUp::More {}
    store.set_search_budget(Duration::from_secs(60));
    for i in 0..300 {
        let word = format!("w{i}w");
        let found = store.search(&Query::parse(&word, 0, 0).unwrap(), 10);
        assert_eq!(found.unwrap().len(), 1, "{word}");
    }
}

#[test]
fn going_on_with_a_copy_leaves_what_a_person_has_changed_since() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    let ids: Vec<ClipId> = (0..500)
        .map(|i| add(&mut store, &text(&format!("clip {i}"), i)))
        .collect();
    let group = store.add_group(None, "work").unwrap();
    let last = ids[499];
    store.set_group(&[last], Some(group)).unwrap();
    store.set_keep(&[last], true).unwrap();
    store.set_pin(&[last], Some(Pin::Top)).unwrap();
    store.set_title(last, Some("a title")).unwrap();
    store.set_expires_at(&ids[494..499], Some(1000)).unwrap();
    drop(store);
    // This one is not copied whole, and is not to be counted twice.
    sql(&old, "UPDATE clips SET title = x'ff' WHERE id = 494");

    let mut store = open(&new);
    begin_to_rescue(&old, &mut store, 10);
    let rows = store.recent(6, None).unwrap();
    let [last, sooner, later, never, gone, _] = [0, 1, 2, 3, 4, 5].map(|i| rows[i].id);
    store.set_group(&[last], None).unwrap();
    store.set_keep(&[last], false).unwrap();
    store.set_pin(&[last], None).unwrap();
    store.set_title(last, None).unwrap();
    store.set_expires_at(&[sooner], Some(900)).unwrap();
    store.set_expires_at(&[later], Some(5000)).unwrap();
    store.set_expires_at(&[never], None).unwrap();
    store.delete_now(&[gone]).unwrap();
    drop(store);

    let mut store = open(&new);
    assert_eq!(rescue_all(&old, &mut store), (499, 1));
    let row = store.row(last).unwrap().unwrap();
    assert!(row.group.is_none() && !row.keep && row.pin.is_none() && row.title.is_none());
    let time = |id| store.details(id).unwrap().unwrap().expires_at;
    let times = [sooner, later, never].map(time);
    assert_eq!(times, [Some(900), Some(5000), None]);
    let there = previews(&store);
    assert_eq!(there.len(), 499);
    assert!(!there.contains(&"clip 495".into()));
}

#[test]
fn going_on_with_a_copy_counts_a_clip_that_was_hidden_before() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    for i in 0..500 {
        add(&mut store, &text(&format!("clip {i}"), i));
    }
    drop(store);
    sql(&old, "UPDATE clips SET deleted_at = 1 WHERE id = 500");
    let mut store = open(&new);
    begin_to_rescue(&old, &mut store, 1);
    sql(&old, "UPDATE clips SET deleted_at = NULL WHERE id = 500");
    assert_eq!(rescue_all(&old, &mut store), (499, 1));
    // The whole copy begins again after its end, and then finds that one.
    assert_eq!(rescue_all(&old, &mut store), (500, 0));
}

#[test]
fn how_far_a_copy_has_come_counts_only_for_its_own_history() {
    let (dir, old, new) = two_histories();
    let other = dir.path().join("other.db");
    for (path, name) in [(&old, "old"), (&other, "other")] {
        let mut store = open(path);
        for i in 0..500 {
            add(&mut store, &text(&format!("{name} {i}"), i));
        }
    }
    let mut store = open(&new);
    begin_to_rescue(&old, &mut store, 1);
    assert_eq!(rescue_all(&other, &mut store), (500, 0));
    assert_eq!(rescue_all(&old, &mut store), (500, 0));
    assert_eq!(previews(&store).len(), 1000);
}

#[test]
fn a_copy_that_was_cut_short_is_told_at_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let told = || Store::open(&path).unwrap().recovered_from;
    let mut store = open(&path);
    for i in 0..300 {
        add(&mut store, &text(&format!("clip {i}"), i));
    }
    drop(store);
    let first = Store::set_aside(&path).unwrap();
    let mut store = open(&path);
    let mut rescue = Rescue::open(&first, &store).unwrap();
    while rescue.copied == 0 {
        assert!(rescue.step(&mut store).unwrap());
    }
    drop((rescue, store));
    assert_eq!(told(), Some(first.clone()));

    // This one gets set aside as well, before the rest is copied.
    let second = Store::set_aside(&path).unwrap();
    let mut store = open(&path);
    let (copied, _) = rescue_all(&second, &mut store);
    assert!((1..300).contains(&copied), "{copied}");
    drop(store);
    assert_eq!(told(), Some(first.clone()));
    assert_eq!(rescue_all(&first, &mut open(&path)), (300, 0));
    assert_eq!(told(), None);
}

#[test]
fn a_person_can_do_without_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    drop(open(&path));
    let kept = Store::set_aside(&path).unwrap();
    let store = open(&path);
    Rescue::open(&kept, &store).unwrap();
    store.forget_recovered().unwrap();
    drop(store);
    assert_eq!(Store::open(&path).unwrap().recovered_from, None);
    assert!(kept.exists());
}

#[test]
fn the_rest_of_an_older_history_is_not_forgotten_with_a_newer_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    add(&mut open(&path), &text("only in the first", 1));
    let first = Store::set_aside(&path).unwrap();
    drop(Rescue::open(&first, &open(&path)).unwrap());
    let second = Store::set_aside(&path).unwrap();
    let store = open(&path);
    drop(Rescue::open(&second, &store).unwrap());
    store.forget_recovered().unwrap();
    drop(store);
    assert_eq!(Store::open(&path).unwrap().recovered_from, Some(first));
}

#[test]
fn an_open_history_names_the_one_that_waits_behind_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    add(&mut open(&path), &text("only in the first", 1));
    let first = Store::set_aside(&path).unwrap();
    drop(Rescue::open(&first, &open(&path)).unwrap());
    let second = Store::set_aside(&path).unwrap();
    let mut store = open(&path);
    let waits = |store: &Store| {
        let kept = store.recovered_from().unwrap();
        kept.map(|kept| kept.file_name().unwrap().to_owned())
    };
    let name = |kept: &Path| Some(kept.file_name().unwrap().to_owned());
    assert_eq!(waits(&store), None);
    drop(Rescue::open(&second, &store).unwrap());
    assert_eq!(waits(&store), name(&second));
    rescue_all(&second, &mut store);
    assert_eq!(waits(&store), name(&first));
    rescue_all(&first, &mut store);
    assert_eq!(waits(&store), None);
}

// Its room on the disk would only be free after the program has ended.
#[cfg(target_os = "linux")]
#[test]
fn a_deleted_history_takes_up_no_space() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    drop(open(&path));
    // The next start of the program finds the history there.
    drop(open(&path));
    let kept = Store::set_aside(&path).unwrap();
    rescue_all(&kept, &mut open(&path));
    Store::delete_set_aside(&kept).unwrap();
    let name = kept.to_str().unwrap();
    let held = fs::read_dir("/proc/self/fd").unwrap().filter_map(|file| {
        let file = file.unwrap().path();
        let to = fs::read_link(&file).ok()?;
        let is_it = to.to_string_lossy().starts_with(name);
        is_it.then(|| fs::metadata(&file).unwrap().len())
    });
    assert_eq!(held.sum::<u64>(), 0, "bytes that stay on the disk");
}

// Some programs make their backups that way.
#[test]
fn a_copy_that_shares_its_file_with_a_deleted_history_stays_whole() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    add(&mut open(&path), &text("still there", 1));
    let kept = Store::set_aside(&path).unwrap();
    let backup = dir.path().join("backup.db");
    fs::hard_link(&kept, &backup).unwrap();
    Store::delete_set_aside(&kept).unwrap();
    assert!(!kept.exists());
    assert_eq!(previews(&open(&backup)), ["still there"]);
}

#[test]
fn a_locked_history_only_delays_the_copy() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    add(&mut store, &text("one", 1));
    drop(store);
    let mut store = open(&new);
    let mut rescue = Rescue::open(&old, &store).unwrap();
    let other = Connection::open(&new).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let started = std::time::Instant::now();
    for _ in 0..5 {
        assert!(rescue.step(&mut store).unwrap());
    }
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!((rescue.copied, rescue.unreadable), (0, 0));
    other.execute_batch("COMMIT").unwrap();
    while rescue.step(&mut store).unwrap() {}
    assert_eq!((rescue.copied, rescue.unreadable), (1, 0));
    assert_eq!(previews(&store), ["one"]);
}

fn set_hotkey(store: &mut Store, name: &str, keys: &str) {
    let rows = store.recent(100, None).unwrap();
    let id = rows.iter().find(|r| r.preview == name).unwrap().id;
    let target = HotkeyTarget::Clip(id);
    store.set_hotkey(target, Some(keys)).unwrap();
}

#[test]
fn a_clip_whose_hotkey_is_taken_is_kept_instead() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    for (i, name) in [
        "free",
        "taken",
        "by a group",
        "deleted",
        "known",
        "both",
        "own",
    ]
    .iter()
    .enumerate()
    {
        add(&mut store, &text(name, i as i64));
        set_hotkey(&mut store, name, &format!("F{i}"));
    }
    drop(store);

    let mut store = open(&new);
    for (i, name) in ["one", "two", "three", "four", "known", "both", "own"]
        .iter()
        .enumerate()
    {
        add(&mut store, &text(name, i as i64));
    }
    set_hotkey(&mut store, "one", "F1");
    let group = store.add_group(None, "group").unwrap();
    store
        .set_hotkey(HotkeyTarget::Group(group), Some("F2"))
        .unwrap();
    set_hotkey(&mut store, "two", "F3");
    let two = store.recent(7, None).unwrap()[5].id;
    assert_eq!(store.delete(&[two]).unwrap(), 1);
    set_hotkey(&mut store, "three", "F5");
    set_hotkey(&mut store, "four", "F6");
    set_hotkey(&mut store, "own", "F9");
    assert_eq!(rescue_all(&old, &mut store), (7, 0));

    // The limit takes every clip that nothing protects.
    let rule = Limits {
        max_clips: Some(0),
        max_age_days: None,
        ..Limits::default()
    };
    while store.expire(&rule, 0).unwrap() {}
    drop(store);
    let all = "SELECT preview || ' ' || COALESCE(hotkey, '-') || ' ' || keep FROM clips
               WHERE deleted_at IS NULL ORDER BY preview";
    assert_eq!(
        column(&new, all),
        [
            "both - 1",
            "by a group - 1",
            "deleted F3 0",
            "four F6 0",
            "free F0 0",
            "known F4 0",
            "one F1 0",
            "own F9 0",
            "taken - 1",
            "three F5 0",
        ]
    );
}

#[test]
fn a_clip_whose_group_cannot_be_read_is_kept_instead() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    let id = add(&mut store, &text("in a group", 1));
    let group = store.add_group(None, "work").unwrap();
    store.set_group(&[id], Some(group)).unwrap();
    drop(store);
    damage_pages(&old, "clip_groups", "leaf", &[0]);
    let mut store = open(&new);
    assert_eq!(rescue_all(&old, &mut store), (0, 1));
    let row = &store.recent(1, None).unwrap()[0];
    assert!(row.group.is_none() && row.keep);
}

#[test]
fn a_clip_that_is_there_already_follows_the_rules_for_two_that_become_one() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    add(&mut store, &text("own", 0));
    let ids: Vec<ClipId> = ["plain", "pinned"]
        .iter()
        .map(|name| match store.add_received(&text(name, 1), "laptop") {
            Ok(Added::New(id)) => id,
            other => panic!("{other:?}"),
        })
        .collect();
    store.set_expires_at(&ids, Some(50)).unwrap();
    store.set_wipe_after_paste(&ids, true).unwrap();
    drop(store);

    let mut store = open(&new);
    let [plain, pinned] = ["plain", "pinned"].map(|name| add(&mut store, &text(name, 2)));
    // This one arrived here, and was copied on this computer before.
    let own = store.add_received(&text("own", 3), "laptop").unwrap();
    store.set_pin(&[pinned], Some(Pin::Top)).unwrap();
    assert_eq!(rescue_all(&old, &mut store), (3, 0));
    let marks = |id| {
        let details = store.details(id).unwrap().unwrap();
        assert_eq!(details.received_from, None);
        (details.expires_at, details.wipe_after_paste)
    };
    assert_eq!(marks(plain), (Some(50), true));
    assert_eq!(marks(pinned), (None, false));
    let Added::New(own) = own else {
        panic!("{own:?}")
    };
    assert_eq!(marks(own), (None, false));
}

#[test]
fn a_clip_that_is_there_already_becomes_a_template() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    let id = add(&mut store, &text("Dear {name}", 1));
    store.set_template(id, true).unwrap();
    drop(store);
    let mut store = open(&new);
    let id = add(&mut store, &text("Dear {name}", 2));
    assert_eq!(rescue_all(&old, &mut store), (1, 0));
    assert!(store.details(id).unwrap().unwrap().template);
}

#[test]
fn a_clip_that_waits_for_an_undo_comes_back_with_its_twin() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    let id = add(&mut store, &text("wanted", 1));
    store.set_pin(&[id], Some(Pin::Top)).unwrap();
    drop(store);
    let mut store = open(&new);
    let id = add(&mut store, &text("wanted", 2));
    let group = store.add_group(None, "gone").unwrap();
    store.set_group(&[id], Some(group)).unwrap();
    store.remove_group(group, true).unwrap();
    assert_eq!(rescue_all(&old, &mut store), (1, 0));
    store.end_undo().unwrap();
    while store.purge_deleted(0).unwrap() {}
    let row = &store.pinned().unwrap()[0];
    assert_eq!((row.preview.as_str(), row.group), ("wanted", None));
}

#[test]
fn a_clip_that_is_there_with_less_does_not_count_as_copied() {
    let (_dir, old, new) = two_histories();
    let formatted = |name: &'static str| {
        clip(
            &[("text/plain", name.as_bytes()), ("text/html", b"<b>x</b>")],
            1,
        )
    };
    let mut store = open(&old);
    add(&mut store, &formatted("same"));
    add(&mut store, &formatted("without html"));
    store
        .add_cleaned(&text("without  original", 1), "without original")
        .unwrap();
    drop(store);
    let mut store = open(&new);
    add(&mut store, &formatted("same"));
    add(&mut store, &text("without html", 2));
    add(&mut store, &text("without original", 2));
    assert_eq!(rescue_all(&old, &mut store), (1, 2));
}

#[test]
fn a_time_that_is_over_does_not_expire_a_new_copy() {
    let (_dir, old, new) = two_histories();
    for (expires_at, expected) in [(49, None), (50, None), (51, Some(51))] {
        let name = format!("until {expires_at}");
        let mut store = open(&old);
        let id = add(&mut store, &text(&name, 1));
        store.set_expires_at(&[id], Some(expires_at)).unwrap();
        drop(store);
        let mut store = open(&new);
        let id = add(&mut store, &text(&name, 50));
        rescue_all(&old, &mut store);
        let details = store.details(id).unwrap().unwrap();
        assert_eq!(details.expires_at, expected, "{name}");
    }
}

#[test]
fn only_a_plain_history_can_be_copied_from() {
    let (_dir, old, new) = two_histories();
    let store = open(&new);
    assert!(Rescue::open(&old, &store).is_err());
    assert!(!old.exists());
    fs::write(&old, [1; 8192]).unwrap();
    let encrypted = Rescue::open(&old, &store);
    assert!(matches!(encrypted, Err(Error::NotPlain)));
}

#[test]
fn the_original_of_a_changed_clip_comes_back() {
    let (_dir, old, new) = two_histories();
    let mut store = open(&old);
    let Added::New(id) = store
        .add_cleaned(&text("as copied", 1), "as changed")
        .unwrap()
    else {
        panic!("not new")
    };
    store.set_title(id, Some("mine")).unwrap();
    let work = store.group_at(&["work".into(), "mail".into()]).unwrap();
    store.set_group(&[id], work).unwrap();
    store.set_pin(&[id], Some(Pin::Top)).unwrap();
    let gone = add(&mut store, &text("deleted", 2));
    store.delete(&[gone]).unwrap();
    drop(store);
    let mut store = open(&new);
    assert_eq!(rescue_all(&old, &mut store), (1, 0));
    assert_eq!(previews(&store), ["as changed"]);
    let row = store.pinned().unwrap()[0].clone();
    let by_title = Query::parse("mine", 0, 0).unwrap();
    let found = store.search(&by_title, 10).unwrap();
    assert_eq!(found, std::slice::from_ref(&row));
    let id = store.restore_original(row.id).unwrap();
    assert_eq!(store.formats(id).unwrap()[0].data, b"as copied");
    assert_eq!(previews(&store), ["as copied"]);
}

#[test]
fn only_the_files_of_a_history_set_aside_are_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str| dir.path().join(name);
    let path = file("clips.db");
    drop(open(&path));
    fs::write(file("clips.db.key"), "key").unwrap();
    let kept = Store::set_aside(&path).unwrap();
    let kept = kept.file_name().unwrap().to_str().unwrap().to_owned();
    let damaged = "clips.db.damaged-12".to_string();
    for aside in [&kept, &damaged] {
        for ending in ["", "-wal", "-shm", "-journal", ".key", ".key-new"] {
            fs::write(file(&format!("{aside}{ending}")), "x").unwrap();
        }
    }
    let neighbours = [
        "clips.db",
        "clips.db-wal",
        "clips.db.key",
        "clips.db.damaged-1",
        "clips.db.damaged-1-wal",
        "clips.db.damaged-123",
        "clips.db.damaged-12.txt",
        "clips.db.damaged-12-wal.old",
        "clips.db.damaged-+12",
        "clips.db.damaged-",
        "clips.db.left-12",
        "clips.db.left-12-wal",
        "clips.db.lost-12",
        ".kept-12",
        "kept-12",
        "notes.txt",
    ];
    for name in neighbours {
        fs::write(file(name), "x").unwrap();
    }
    let names = || {
        let mut names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    };

    for aside in [kept, damaged] {
        Store::delete_set_aside(&file(&aside)).unwrap();
        // Nothing is left of it, which is what was asked for.
        Store::delete_set_aside(&file(&aside)).unwrap();
    }
    let mut left: Vec<String> = neighbours.map(String::from).into();
    left.sort();
    assert_eq!(names(), left);

    for name in neighbours {
        let accepted = ["clips.db.damaged-1", "clips.db.damaged-123"].contains(&name);
        if !accepted {
            let refused = Store::delete_set_aside(&file(name));
            assert!(matches!(refused, Err(Error::NotSetAside)), "{name}");
        }
    }
    for path in [dir.path().join(".."), PathBuf::from("/"), PathBuf::new()] {
        let refused = Store::delete_set_aside(&path);
        assert!(matches!(refused, Err(Error::NotSetAside)), "{path:?}");
    }
    assert_eq!(names(), left);
}

#[test]
fn deleting_a_history_set_aside_ends_with_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("clips.db.kept-1");
    fs::write(&kept, "SQLite format 3\0").unwrap();
    // This one cannot be deleted like a file.
    fs::create_dir(dir.path().join("clips.db.kept-1-wal")).unwrap();
    assert!(Store::delete_set_aside(&kept).is_err());
    assert!(kept.exists());
}

#[test]
fn an_encrypted_history_can_be_deleted_in_two_tries() {
    let dir = tempfile::tempdir().unwrap();
    let file = |ending: &str| dir.path().join(format!("clips.db.kept-1{ending}"));
    fs::write(file(""), [7; 100]).unwrap();
    fs::write(file(".key"), "key").unwrap();
    fs::create_dir(file("-journal")).unwrap();
    assert!(Store::delete_set_aside(&file("")).is_err());
    fs::remove_dir(file("-journal")).unwrap();
    fs::create_dir(file("-shm")).unwrap();
    assert!(Store::delete_set_aside(&file("")).is_err());
    fs::remove_dir(file("-shm")).unwrap();
    Store::delete_set_aside(&file("")).unwrap();
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn the_key_of_a_history_goes_after_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("clips.db.kept-1");
    fs::write(&kept, [7; 100]).unwrap();
    // This key cannot be deleted like a file.
    fs::create_dir(dir.path().join("clips.db.kept-1.key")).unwrap();
    assert!(Store::delete_set_aside(&kept).is_err());
    assert!(!kept.exists());
}

#[test]
fn only_a_history_is_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let refused = |path: &Path| {
        let result = Store::delete_set_aside(path);
        assert!(matches!(result, Err(Error::NotSetAside)), "{result:?}");
    };
    let report = dir.path().join("Report.kept-2024");
    fs::write(&report, "my report").unwrap();
    refused(&report);
    assert!(report.exists());

    let folder = dir.path().join("x.kept-1");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("-wal"), "mine").unwrap();
    refused(&folder);
    refused(&folder.join(""));
    assert!(folder.join("-wal").exists());

    // Only the link would go, and the history with every clip would stay.
    #[cfg(unix)]
    {
        let real = dir.path().join("elsewhere.db");
        drop(open(&real));
        let link = dir.path().join("clips.db.kept-3");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        refused(&link);
        assert!(link.exists());
    }
}
