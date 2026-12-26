use hoardling_core::{
    Added, Capture, ClipId, Error, Format, GroupId, HotkeyTarget, Incoming, Origin, Pin, Query,
    Skipped, Store, lock, merge,
};
use rusqlite::Connection;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

fn clip(formats: &[(&str, &[u8])], at: i64) -> Capture {
    let format = |(name, data): &(&str, &[u8])| Format {
        name: (*name).into(),
        data: data.to_vec(),
    };
    Capture {
        formats: formats.iter().map(format).collect(),
        source_app: Some("editor".into()),
        at,
        origin: Origin {
            window_title: Some("a window".into()),
            page_address: Some("https://a.example/".into()),
        },
    }
}

fn add(store: &mut Store, s: &str, at: i64) -> ClipId {
    match store.add(&clip(&[("text/plain", s.as_bytes())], at)) {
        Ok(Added::New(id)) => id,
        other => panic!("{other:?}"),
    }
}

fn open(path: &Path) -> Store {
    Store::open(path).unwrap().store
}

fn ours(dir: &Path) -> Store {
    fs::create_dir(dir.join("ours")).unwrap();
    open(&dir.join("ours/clips.db"))
}

// With something of everything that a clip can have.
fn theirs(dir: &Path) -> PathBuf {
    let path = dir.join("theirs.db");
    let mut store = open(&path);
    let ids = ["plain", "pinned", "with a key", "titled"]
        .map(|s| add(&mut store, s, 100 + s.len() as i64));
    store
        .add(&clip(
            &[("text/plain", b"rich"), ("text/html", b"<b>rich</b>")],
            300,
        ))
        .unwrap();
    store.add(&clip(&[("image/png", &[7; 9000])], 400)).unwrap();
    store.set_pin(&ids[1..2], Some(Pin::Top)).unwrap();
    store
        .set_hotkey(HotkeyTarget::Clip(ids[2]), Some("Ctrl+1"))
        .unwrap();
    let outer = store.add_group(None, "outer").unwrap();
    let inner = store.add_group(Some(outer), "inner").unwrap();
    store.set_group(&ids[3..], Some(inner)).unwrap();
    store.set_title(ids[3], Some("a title")).unwrap();
    store
        .set_buffer(2, &clip(&[("text/plain", b"in a buffer")], 0).formats)
        .unwrap();
    path
}

fn read(db: &merge::HoardlingDb) -> Vec<Result<Incoming, Skipped>> {
    let mut all = Vec::new();
    db.clips(|next| {
        all.push(next);
        true
    })
    .unwrap();
    assert_eq!(all.len() as u64, db.len());
    all
}

fn merge_all(store: &mut Store, path: &Path) -> (u64, u64) {
    let db = merge::open(path, None, store).unwrap();
    let outcome = store.import(|each| db.clips(each), |_| true).unwrap();
    assert!(outcome.skipped.is_empty());
    (outcome.added, outcome.merged)
}

// Name, content and date of every file.
fn listing(dir: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|file| file.unwrap().path())
        .filter(|path| path.is_file())
        .map(|path| {
            let changed = fs::metadata(&path).unwrap().modified().unwrap();
            (path.clone(), fs::read(&path).unwrap(), changed)
        })
        .collect();
    files.sort();
    files
}

#[test]
fn everything_about_a_clip_comes_across() {
    let dir = tempfile::tempdir().unwrap();
    let path = theirs(dir.path());
    let db = merge::open(&path, None, &ours(dir.path())).unwrap();
    let all: Vec<Incoming> = read(&db).into_iter().map(Result::unwrap).collect();
    let texts: Vec<&str> = all
        .iter()
        .map(|clip| clip.capture.text().unwrap_or("a picture"))
        .collect();
    let named = [
        "plain",
        "pinned",
        "with a key",
        "titled",
        "rich",
        "a picture",
        "in a buffer",
    ];
    assert_eq!(texts, named);
    let kept: Vec<bool> = all.iter().map(|clip| clip.keep).collect();
    assert_eq!(kept, [false, true, true, false, false, false, true]);
    assert_eq!(all[3].title.as_deref(), Some("a title"));
    assert_eq!(all[3].group, ["outer", "inner"]);
    assert_eq!(all[3].capture.at, 106);
    assert_eq!(
        all[4].capture,
        clip(
            &[("text/plain", b"rich"), ("text/html", b"<b>rich</b>")],
            300
        )
    );
    assert_eq!(all[5].capture.formats[0].data, [7; 9000]);
    let changed = fs::metadata(&path).unwrap().modified().unwrap();
    let changed = changed.duration_since(SystemTime::UNIX_EPOCH).unwrap();
    assert_eq!(all[6].capture.at as u128, changed.as_millis());

    let mut calls = 0;
    db.clips(|_| {
        calls += 1;
        calls < 2
    })
    .unwrap();
    assert_eq!(calls, 2);
}

#[test]
fn merging_twice_adds_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = theirs(dir.path());
    let mut store = ours(dir.path());
    add(&mut store, "plain", 50);
    assert_eq!(merge_all(&mut store, &path), (6, 1));
    let list = |store: &Store| (store.recent(100, None).unwrap(), store.groups().unwrap());
    let before = list(&store);
    assert_eq!(merge_all(&mut store, &path), (0, 7));
    assert_eq!(list(&store), before);
    let plain = store.recent(100, None).unwrap().pop().unwrap();
    assert_eq!((plain.preview.as_str(), plain.used_at), ("plain", 105));
}

#[test]
fn merging_our_own_open_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let store = ours(dir.path());
    let path = dir.path().join("ours/../ours/clips.db");
    let refused = merge::open(&path, None, &store);
    assert!(matches!(refused, Err(Error::StillOpen)));
}

#[test]
fn original_file_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = theirs(dir.path());
    // In use, with its newest clip only in the log.
    let mut their_store = open(&path);
    add(&mut their_store, "the newest", 900);
    let ours = ours(dir.path());
    let before = listing(dir.path());
    std::thread::sleep(Duration::from_millis(20));
    let db = merge::open(&path, None, &ours).unwrap();
    let all = read(&db);
    assert!(
        all.iter()
            .flatten()
            .any(|clip| clip.capture.text() == Some("the newest"))
    );
    drop(db);
    let changed: Vec<PathBuf> = listing(dir.path())
        .into_iter()
        .zip(before)
        .filter(|(now, before)| now != before)
        .map(|(now, _)| now.0)
        .collect();
    assert!(changed.is_empty(), "{changed:?}");
}

#[test]
fn a_history_of_an_older_layout_is_read() {
    let first = include_str!("fixtures/layout-1.sql");
    let second = concat!(
        include_str!("fixtures/layout-1.sql"),
        include_str!("fixtures/layout-2.sql")
    );
    for (layout, listed, sql) in [(1, "", first), (2, "WHERE deleted_at IS NULL", second)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("old.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(sql).unwrap();
        let number = |conn: &Connection, sql: &str| -> i64 {
            conn.query_row(sql, [], |r| r.get(0)).unwrap()
        };
        let clips = number(&old, &format!("SELECT count(*) FROM clips {listed}"));
        drop(old);
        let mut store = ours(dir.path());
        assert_eq!(merge_all(&mut store, &path), (clips as u64, 0));
        let version = number(&Connection::open(&path).unwrap(), "PRAGMA user_version");
        assert_eq!(version, layout);
    }
}

#[test]
fn apps_are_found_by_their_names_after_a_merge() {
    let dir = tempfile::tempdir().unwrap();
    let path = theirs(dir.path());
    let mut their_store = open(&path);
    for (app, name) in [
        ("org.a", "Letters"),
        ("org.b", "Pictures"),
        ("org.c", "Notes"),
    ] {
        let mut copy = clip(&[("text/plain", app.as_bytes())], 500);
        copy.source_app = Some(app.into());
        their_store.add(&copy).unwrap();
        their_store.set_app_name(app, name).unwrap();
    }
    their_store
        .set_app_name("org.c", &"n".repeat(70_000))
        .unwrap();
    drop(their_store);

    let mut store = ours(dir.path());
    // What this computer calls it stays.
    store.set_app_name("org.b", "Photos").unwrap();
    merge_all(&mut store, &path);
    let find = |input: &str| -> Vec<String> {
        let rows = store.search(&Query::parse(input, 0, 0).unwrap(), 10);
        rows.unwrap().into_iter().map(|r| r.preview).collect()
    };
    assert_eq!(find("app:letters"), ["org.a"]);
    assert_eq!(find("app:photos"), ["org.b"]);
    assert!(find("app:pictures").is_empty());
    assert!(find("app:nnn").is_empty());
    assert_eq!(find("app:org."), ["org.c", "org.b", "org.a"]);
}

#[test]
fn newer_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = theirs(dir.path());
    let store = ours(dir.path());
    let change = |sql: &str| {
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        merge::open(&path, None, &store).err().unwrap()
    };
    let newer = change("PRAGMA user_version = 99");
    assert!(matches!(newer, Error::NewerSchema { found: 99, .. }));
    let altered = change("PRAGMA user_version = 3; CREATE TABLE notes (body TEXT)");
    assert!(matches!(altered, Error::NotOurs));
}

#[test]
fn encrypted_file_asks_for_its_password() {
    let dir = tempfile::tempdir().unwrap();
    let path = theirs(dir.path());
    let store = ours(dir.path());
    lock::encrypt(&path, "secret").unwrap();
    let open = |password| merge::open(&path, password, &store);
    assert!(matches!(open(None), Err(Error::NeedsPassword)));
    let wrong = open(Some("wrong"));
    assert!(matches!(
        wrong,
        Err(Error::Lock(lock::LockError::WrongPassword))
    ));
    assert_eq!(read(&open(Some("secret")).unwrap()).len(), 7);
    fs::remove_file(dir.path().join("theirs.db.key")).unwrap();
    assert!(matches!(
        open(Some("secret")),
        Err(Error::Lock(lock::LockError::KeyFileMissing))
    ));
}

#[test]
fn what_would_not_fit_or_was_to_be_deleted_soon_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("theirs.db");
    let mut their_store = open(&path);
    let ids = ["for an hour", "for one paste", "stays", "far too long"]
        .map(|s| add(&mut their_store, s, 100));
    their_store.set_expires_at(&ids[..1], Some(500)).unwrap();
    their_store.set_wipe_after_paste(&ids[1..2], true).unwrap();
    let names: Vec<String> = (0..257).map(|i| format!("x/{i}")).collect();
    let many: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b""[..])).collect();
    their_store.add(&clip(&many, 100)).unwrap();
    drop(their_store);
    let mut store = ours(dir.path());
    store.set_max_clip_bytes(11);
    let db = merge::open(&path, None, &store).unwrap();
    let why: Vec<Option<&str>> = read(&db)
        .iter()
        .map(|next| next.as_ref().err().map(|skipped| skipped.why))
        .collect();
    let soon = Some("it was to be deleted soon");
    let large = Some("it is too large");
    assert_eq!(why, [soon, soon, None, large, Some("there are too many")]);
}

#[test]
fn a_clip_that_cannot_be_read_costs_no_other_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = theirs(dir.path());
    let mut their_store = open(&path);
    their_store
        .set_buffer(3, &clip(&[("text/plain", b"another")], 0).formats)
        .unwrap();
    drop(their_store);
    // Clips, a buffer and a group in which a letter is broken.
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "UPDATE clips SET preview = CAST(x'ff41' AS TEXT) WHERE preview = 'plain';
             UPDATE formats SET name = CAST(x'ff41' AS TEXT) WHERE name = 'image/png';
             UPDATE buffers SET name = CAST(x'ff41' AS TEXT) WHERE slot = 2;
             UPDATE clip_groups SET name = CAST(x'ff41' AS TEXT) WHERE name = 'inner';",
        )
        .unwrap();
    let mut store = ours(dir.path());
    let db = merge::open(&path, None, &store).unwrap();
    let all = read(&db);
    let left_out: Vec<(&str, &str)> = all
        .iter()
        .filter_map(|next| next.as_ref().err())
        .map(|skipped| (skipped.what.as_str(), skipped.why))
        .collect();
    let why = "it is damaged";
    assert_eq!(
        left_out,
        [("clip 1", why), ("clip 6", why), ("copy buffer 2", why)]
    );
    let titled = all.iter().flatten().find(|clip| clip.title.is_some());
    assert_eq!(titled.unwrap().group, ["outer", "\u{fffd}A"]);
    let done = store.import(|each| db.clips(each), |_| true).unwrap();
    assert_eq!((done.added, done.skipped), (5, vec![why; 3]));
}

#[test]
fn a_name_without_end_is_not_taken_over() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("theirs.db");
    let mut their_store = open(&path);
    let names = ["title", "window", "app", "group", "format", "fine"];
    let ids = names.map(|s| add(&mut their_store, s, 100));
    let group = their_store.add_group(None, "a group").unwrap();
    their_store.set_group(&ids[3..4], Some(group)).unwrap();
    drop(their_store);
    let endless = "hex(zeroblob(40000))";
    Connection::open(&path)
        .unwrap()
        .execute_batch(&format!(
            "UPDATE clips SET title = {endless} WHERE preview = 'title';
             UPDATE clips SET window_title = {endless} WHERE preview = 'window';
             UPDATE clips SET source_app = {endless} WHERE preview = 'app';
             UPDATE clip_groups SET name = {endless};
             UPDATE formats SET name = {endless} WHERE clip_id = {};",
            ids[4].0
        ))
        .unwrap();
    let store = ours(dir.path());
    let all = read(&merge::open(&path, None, &store).unwrap());
    for (next, name) in all.iter().zip(names) {
        let why = next.as_ref().err().map(|skipped| skipped.why);
        assert_eq!(why, (name != "fine").then_some("it is too large"), "{name}");
    }
}

#[test]
fn a_clip_in_too_many_groups_is_not_put_into_another_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("theirs.db");
    let mut their_store = open(&path);
    let ids = ["deep enough", "too deep"].map(|s| add(&mut their_store, s, 100));
    let mut groups: Vec<GroupId> = Vec::new();
    for level in 1..=65 {
        let name = format!("level {level}");
        let group = their_store.add_group(groups.last().copied(), &name);
        groups.push(group.unwrap());
    }
    their_store.set_group(&ids[..1], Some(groups[63])).unwrap();
    their_store.set_group(&ids[1..], Some(groups[64])).unwrap();
    drop(their_store);
    let store = ours(dir.path());
    let all = read(&merge::open(&path, None, &store).unwrap());
    let path = &all[0].as_ref().unwrap().group;
    assert_eq!((path.len(), path[0].as_str()), (64, "level 1"));
    let why = all[1].as_ref().unwrap_err().why;
    assert_eq!(why, "it is in too many groups inside each other");
}
