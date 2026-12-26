use hoardling_core::{
    Added, Capture, Checked, CleanUp, ClipId, Format, Limits, Origin, Pin, Query, Rescue, Store,
    count_clips, holds_only_ours,
};
use rusqlite::Connection;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn old_file(path: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; PRAGMA journal_mode = WAL;")
        .unwrap();
    conn.execute_batch(include_str!("fixtures/layout-1.sql"))
        .unwrap();
}

fn file_of_layout_2(path: &Path) -> Connection {
    old_file(path);
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(include_str!("fixtures/layout-2.sql"))
        .unwrap();
    conn
}

// Until its index is whole, a search reads every clip, and how long that takes is up
// to the machine.
fn open_without_hurry(path: &Path) -> Store {
    let mut store = Store::open(path).unwrap().store;
    store.set_search_budget(Duration::from_secs(600));
    store
}

fn text(s: &str) -> Capture {
    Capture {
        formats: vec![Format {
            name: "text/plain".into(),
            data: s.as_bytes().to_vec(),
        }],
        source_app: None,
        at: 1000,
        origin: Origin::default(),
    }
}

fn list(store: &Store) -> Vec<String> {
    let rows = store.recent(100, None).unwrap();
    rows.into_iter().map(|r| r.preview).collect()
}

fn find(store: &Store, input: &str) -> Vec<String> {
    let q = Query::parse(input, 1000, 0).unwrap();
    let found = store.search_report(&q, 100).unwrap();
    assert!(!found.cut_short, "{input}");
    found.rows.into_iter().map(|r| r.preview).collect()
}

#[test]
fn a_database_of_the_first_layout_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    old_file(&path);
    // Fails if a new SQLite words its own tables in another way.
    let ours = holds_only_ours(&mut Connection::open(&path).unwrap());
    assert!(ours.unwrap());
    // Only a new history can still have to get clips from this one.
    std::fs::write(dir.path().join("clips.db.damaged-1"), "").unwrap();
    let opened = Store::open(&path).unwrap();
    assert!(opened.recovered_from.is_none());
    let mut store = opened.store;

    assert_eq!(list(&store), ["ısı ölçer", "budget.xlsx", "first words"]);
    let [first, second, files] = [1, 2, 4].map(ClipId);
    assert!(store.row(second).unwrap().unwrap().keep);
    assert_eq!(store.formats(first).unwrap().len(), 2);
    assert!(store.original(first).unwrap().is_empty());
    for (input, expected) in [
        ("words", "first words"),
        ("fi*wo", "first words"),
        ("wo", "first words"),
        ("yearly", "budget.xlsx"),
        ("is:kept", "ısı ölçer"),
        ("app:NOTES", "first words"),
        ("ısı ö", "ısı ölçer"),
        ("ıs", "ısı ölçer"),
    ] {
        assert_eq!(find(&store, input), [expected], "{input}");
    }

    let Added::New(new) = store.add(&text("ısı new")).unwrap() else {
        panic!("not new")
    };
    assert!(new > files);
    assert_eq!(find(&store, "ısı "), ["ısı new", "ısı ölçer"]);
    store.delete(&[first, new]).unwrap();
    assert_eq!(list(&store), ["ısı ölçer", "budget.xlsx"]);
    assert!(find(&store, "words").is_empty());
    assert_eq!(store.undo_delete().unwrap(), Some(2));
    assert_eq!(find(&store, "words"), ["first words"]);

    let group = store.add_group(None, "one").unwrap();
    store.set_group(&[files], Some(group)).unwrap();
    store.set_pin(&[first], Some(Pin::Top)).unwrap();
    store.set_title(files, Some("this year")).unwrap();
    assert_eq!(find(&store, "in:one this"), ["budget.xlsx"]);
    let rule = Limits {
        max_clips: Some(0),
        max_age_days: None,
        ..Limits::default()
    };
    while store.expire(&rule, 2000).unwrap() {}

    drop(store);
    let store = Store::open(&path).unwrap().store;
    assert_eq!(list(&store), ["ısı ölçer", "budget.xlsx", "first words"]);
}

// Everything that decides how a file behaves: tables, indexes, and the settings
// of the search index.
fn layout(path: &Path) -> Vec<String> {
    let conn = Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT name || ': ' || sql FROM sqlite_master WHERE sql IS NOT NULL
             UNION ALL SELECT k || ' = ' || v FROM clip_text_config
             UNION ALL SELECT 'version = ' || user_version FROM pragma_user_version
             ORDER BY 1",
        )
        .unwrap();
    let lines = stmt.query_map([], |r| r.get::<_, String>(0)).unwrap();
    // The two files are written with different line breaks and indents.
    lines
        .map(|l| {
            let words: Vec<String> = l.unwrap().split_whitespace().map(String::from).collect();
            words.join(" ")
        })
        .collect()
}

// As in a backup from before and after an update.
#[test]
fn a_file_of_either_layout_is_ours_and_deleted_clips_do_not_count() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    old_file(&path);
    let look = || {
        let mut conn = Connection::open(&path).unwrap();
        (
            holds_only_ours(&mut conn).unwrap(),
            count_clips(&conn).unwrap(),
        )
    };
    assert_eq!(look(), (true, 3));
    let mut store = Store::open(&path).unwrap().store;
    store.delete(&[ClipId(1)]).unwrap();
    drop(store);
    assert_eq!(look(), (true, 2));
}

#[test]
fn a_database_of_the_second_layout_finds_everything_while_its_index_is_made_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let conn = file_of_layout_2(&path);
    // Not too long ago for an undo.
    conn.execute_batch(
        "UPDATE clips SET deleted_at = unixepoch() * 1000 WHERE deleted_at IS NOT NULL",
    )
    .unwrap();
    drop(conn);
    let mut store = open_without_hurry(&path);
    let everything_is_found = |store: &Store| {
        assert_eq!(list(store), ["first words", "ısı ölçer", "budget.xlsx"]);
        for (input, expected) in [
            ("words", "first words"),
            ("shopping", "first words"),
            ("yearly", "budget.xlsx"),
            ("ısı ö", "ısı ölçer"),
            ("isi", "ısı ölçer"),
        ] {
            assert_eq!(find(store, input), [expected], "{input}");
        }
        assert!(find(store, "taken").is_empty());
    };
    everything_is_found(&store);
    let mut steps = 0;
    while store.compact(200).unwrap() != CleanUp::Done {
        everything_is_found(&store);
        steps += 1;
        assert!(steps < 100, "it never ends");
    }
    assert!(steps > 1);
    everything_is_found(&store);
    assert_eq!(store.undo_delete().unwrap(), Some(1));
    assert_eq!(find(&store, "taken"), ["taken back"]);

    let conn = Connection::open(&path).unwrap();
    let places = |sql: &str| -> Vec<i64> {
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(|r| r.unwrap()).collect()
    };
    let indexed = places("SELECT id FROM clip_text_docsize ORDER BY id");
    assert_eq!(indexed, places("SELECT seq FROM clips ORDER BY seq"));
    assert!(places("SELECT value FROM meta").is_empty());
}

#[test]
fn a_database_of_the_second_layout_is_copied_before_its_index_is_made_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    drop(file_of_layout_2(&path));
    let clips = ["first words", "ısı ölçer", "budget.xlsx"];

    let opened = Store::open(&path).unwrap();
    let copy = opened.saved_before_update.unwrap();
    let mut store = opened.store;
    assert_eq!(list(&store), clips);
    let last_step = loop {
        // It does not take the index for damaged, or that would be given up.
        assert_eq!(store.check(&Arc::default()).unwrap(), Checked::Fine);
        match store.compact(200).unwrap() {
            CleanUp::More => {}
            last_step => break last_step,
        }
    };
    assert_eq!(last_step, CleanUp::Done);
    assert_eq!(list(&store), clips);

    // The index knows a clip by its place now, and in the copy still by its id.
    for (file, layout, known_by) in [(&path, 3, "seq"), (&copy, 2, "id")] {
        let conn = Connection::open(file).unwrap();
        let look = format!(
            "SELECT user_version, (SELECT group_concat(preview) FROM clips
                 WHERE {known_by} IN (SELECT rowid FROM clip_text WHERE clip_text MATCH 'words'))
             FROM pragma_user_version"
        );
        let found: (i64, String) = conn
            .query_row(&look, [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(found, (layout, "first words".into()));
    }
    let mut empty = Store::in_memory().unwrap();
    let mut rescue = Rescue::open(&copy, &empty).unwrap();
    while rescue.step(&mut empty).unwrap() {}
    assert_eq!(list(&empty), clips);
}

#[test]
fn an_index_that_was_given_up_stays_so() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let conn = file_of_layout_2(&path);
    let given_up = i64::MAX - 2;
    conn.execute(
        "INSERT INTO meta VALUES ('reindex', ?1), ('damaged', 1)",
        [given_up],
    )
    .unwrap();
    let mut store = Store::open(&path).unwrap().store;
    while store.compact(200).unwrap() != CleanUp::Damaged {}
    let state = "SELECT value FROM meta WHERE key = 'reindex'";
    let state: i64 = conn.query_row(state, [], |r| r.get(0)).unwrap();
    assert_eq!(state, given_up);
    assert_eq!(find(&store, "words"), ["first words"]);
}

// Goes on from a copy that is made after every step, as after a crash.
#[test]
fn a_new_index_that_is_interrupted_at_any_step_costs_no_clip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let conn = file_of_layout_2(&path);
    conn.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 10 UNION ALL SELECT i + 1 FROM n WHERE i < 400)
         INSERT INTO clips (id, seq, hash, kind, preview, created_at, used_at, size)
         SELECT i, i, CAST('hash ' || i AS BLOB), 0, 'clip ' || i || '.', i, i, 9 FROM n;
         INSERT INTO formats (clip_id, name, data)
         SELECT id, 'text/plain', CAST(preview || hex(zeroblob(1000)) AS BLOB) FROM clips WHERE id >= 10;
         INSERT INTO clip_text (rowid, text) SELECT id, preview FROM clips WHERE id >= 10;",
    )
    .unwrap();
    let count =
        |conn: &Connection, sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
    let formats = "SELECT sum(length(data) * clip_id) FROM formats";
    let before = count(&conn, formats);
    drop(conn);

    let mut store = open_without_hurry(&path);
    let mut steps = 0;
    loop {
        let copy = dir.path().join(format!("{steps}.db"));
        std::fs::copy(&path, &copy).unwrap();
        std::fs::copy(
            dir.path().join("clips.db-wal"),
            dir.path().join(format!("{steps}.db-wal")),
        )
        .unwrap();
        let mut again = Store::open(&copy).unwrap().store;
        while again.compact(200).unwrap() != CleanUp::Done {}
        assert_eq!(again.recent(1000, None).unwrap().len(), 394);
        for word in ["clip 10.", "clip 200.", "clip 400."] {
            assert_eq!(find(&again, word), find(&store, word), "step {steps}");
            assert_eq!(find(&again, word).len(), 1, "step {steps}: {word}");
        }
        let side = Connection::open(&copy).unwrap();
        assert_eq!(count(&side, formats), before);
        assert_eq!(count(&side, "SELECT count(*) FROM clip_text_docsize"), 395);
        if store.compact(200).unwrap() == CleanUp::Done {
            break;
        }
        steps += 1;
    }
    assert!(steps > 10, "{steps} steps");
}

#[test]
fn old_and_new_databases_end_up_with_one_layout() {
    let dir = tempfile::tempdir().unwrap();
    let [old, second, new] = ["1.db", "2.db", "3.db"].map(|name| dir.path().join(name));
    old_file(&old);
    file_of_layout_2(&second);
    for path in [&old, &second, &new] {
        drop(Store::open(path).unwrap());
    }
    let new = layout(&new);
    assert_eq!(layout(&old), new);
    assert_eq!(layout(&second), new);
    // The index is merged by `add` and `compact`, never within some commit.
    assert!(new.contains(&"automerge = 0".into()));
}

#[test]
fn a_file_from_before_the_index_of_long_texts_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    old_file(&path);
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("DROP INDEX formats_long").unwrap();
    drop(conn);
    assert_eq!(list(&Store::open(&path).unwrap().store).len(), 3);
}
