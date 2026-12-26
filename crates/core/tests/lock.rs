use hoardling_core::lock::{
    DbKey, Found, LockError, change_password, clean_up, decrypt, encrypt, hold_lock, is_encrypted,
    login_blob, plain_copy, presence_blob, set_login_blob, set_presence_blob, unlock,
    unlock_with_login,
};
use rusqlite::{Connection, ErrorCode};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

const PASSWORD: &str = "correct horse";
const MARKER: &str = "PLAINTEXTMARKER";
const CLIPS: i64 = 400;

// The parts of the store's file that a copy could lose: the log, the search index, a number for
// the next clip that is higher than any clip, the version and the vacuum setting.
fn fill(conn: &Connection) {
    conn.execute_batch(&format!(
        "PRAGMA auto_vacuum = INCREMENTAL;
         PRAGMA journal_mode = WAL;
         CREATE TABLE clips (id INTEGER PRIMARY KEY AUTOINCREMENT, app TEXT, data BLOB);
         CREATE INDEX clips_app ON clips(app);
         CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
         CREATE VIRTUAL TABLE clip_text USING fts5(
             text, content='', contentless_delete=1, tokenize='trigram'
         );
         INSERT INTO meta VALUES ('scrub', 3);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {CLIPS})
         INSERT INTO clips SELECT i, 'code.exe', '{MARKER} number ' || i || ' ' || hex(randomblob(500)) FROM n;
         INSERT INTO clip_text (rowid, text) SELECT id, data FROM clips;
         INSERT INTO clips VALUES (9000, 'gone.exe', x'89504E47');
         DELETE FROM clips WHERE id = 9000;
         PRAGMA user_version = 7;"
    ))
    .unwrap();
}

fn plain(folder: &Path) -> PathBuf {
    let db = folder.join("h.db");
    fill(&Connection::open(&db).unwrap());
    db
}

fn encrypted(folder: &Path) -> (PathBuf, DbKey) {
    let db = plain(folder);
    let key = encrypt(&db, PASSWORD).unwrap();
    (db, key)
}

fn open(db: &Path, key: Option<&DbKey>) -> Connection {
    let conn = Connection::open(db).unwrap();
    if let Some(key) = key {
        key.apply(&conn).unwrap();
    }
    conn
}

fn number(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap()
}

fn assert_whole(db: &Path, key: Option<&DbKey>) {
    assert_eq!(is_encrypted(db).unwrap(), key.is_some());
    let conn = open(db, key);
    assert_eq!(
        number(&conn, "SELECT count(*) FROM clips WHERE app = 'code.exe'"),
        CLIPS
    );
    let found = "SELECT count(*) FROM clip_text WHERE clip_text MATCH 'plaintextmarker'";
    assert_eq!(number(&conn, found), CLIPS);
    assert_eq!(
        number(&conn, "SELECT value FROM meta WHERE key = 'scrub'"),
        3
    );
    assert_eq!(number(&conn, "PRAGMA user_version"), 7);
    assert_eq!(number(&conn, "PRAGMA auto_vacuum"), 2);
    assert_eq!(
        number(
            &conn,
            "SELECT seq FROM sqlite_sequence WHERE name = 'clips'"
        ),
        9000
    );
}

// Without the lock file, which is always there.
fn files(folder: &Path) -> Vec<String> {
    let names = fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<String> = names.filter(|n| !n.ends_with(".lock")).collect();
    names.sort();
    names
}

fn holds(path: &Path, word: &str) -> bool {
    fs::read(path)
        .unwrap()
        .windows(word.len())
        .any(|w| w == word.as_bytes())
}

#[test]
fn wrong_password_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    assert!(unlock(&db, PASSWORD).unwrap().bytes() == key.bytes());
    for wrong in ["", "Correct horse", "correct horse "] {
        assert!(
            matches!(unlock(&db, wrong), Err(LockError::WrongPassword)),
            "{wrong}"
        );
    }
    assert_whole(&db, Some(&key));
}

// A Mac can hand over é as e and an accent, where Windows has one character.
#[test]
fn accents_may_be_typed_either_way() {
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    encrypt(&db, "caf\u{e9}").unwrap();
    assert!(unlock(&db, "cafe\u{301}").is_ok());
    assert!(matches!(unlock(&db, "cafe"), Err(LockError::WrongPassword)));
}

#[test]
fn damaged_file_is_not_a_wrong_password() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = encrypted(dir.path());
    let mut bytes = fs::read(&db).unwrap();
    // Every page but the first, which the schema is read from.
    for page in bytes.chunks_mut(4096).skip(1) {
        page[1000] ^= 1;
    }
    fs::write(&db, bytes).unwrap();

    let key = unlock(&db, PASSWORD).unwrap();
    let conn = open(&db, Some(&key));
    let read = conn.query_row("SELECT sum(length(data)) FROM clips", [], |r| {
        r.get::<_, i64>(0)
    });
    assert_eq!(
        read.unwrap_err().sqlite_error_code(),
        Some(ErrorCode::DatabaseCorrupt)
    );

    fs::write(dir.path().join("h.db.key"), "hoardling-key 1\nrubbish\n").unwrap();
    assert!(matches!(
        unlock(&db, PASSWORD),
        Err(LockError::KeyFileDamaged)
    ));
    fs::write(dir.path().join("h.db.key"), [0xff; 100_000]).unwrap();
    assert!(matches!(
        unlock(&db, PASSWORD),
        Err(LockError::KeyFileDamaged)
    ));
}

#[test]
fn missing_key_file_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = encrypted(dir.path());
    fs::remove_file(dir.path().join("h.db.key")).unwrap();
    assert!(is_encrypted(&db).unwrap());
    assert!(matches!(
        unlock(&db, PASSWORD),
        Err(LockError::KeyFileMissing)
    ));
    assert!(matches!(login_blob(&db), Err(LockError::KeyFileMissing)));
}

#[test]
fn weakened_key_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = encrypted(dir.path());
    let path = dir.path().join("h.db.key");
    let good = fs::read_to_string(&path).unwrap();
    let ours = "password 65536 3 1 ";
    assert!(good.contains(ours));
    // With a checksum that fits, as somebody would write it who wants to do harm.
    let change = |settings: &str| {
        let line = good.lines().find_map(|l| l.strip_prefix(ours)).unwrap();
        let rest = line.rsplit_once(' ').unwrap().0;
        let changed = format!("{settings}{rest}");
        let sum = blake3::hash(changed.strip_prefix("password ").unwrap().as_bytes()).to_hex();
        good.replace(
            &format!("{ours}{line}"),
            &format!("{changed} {}", &sum[..16]),
        )
    };
    assert_eq!(change(ours), good);
    for (settings, damaged) in [
        ("password 1024 3 1 ", true),
        ("password 65536 1 1 ", true),
        ("password 65536 3 0 ", true),
        // Would need a terabyte, days, or more threads than any computer has.
        ("password 1073741824 3 1 ", true),
        ("password 65536 4000000000 1 ", true),
        ("password 65536 3 16777215 ", true),
        ("password 99999999999 3 1 ", true),
        ("password -1 3 1 ", true),
        // Within the limits, but not what the key was wrapped with.
        ("password 65536 4 1 ", false),
    ] {
        fs::write(&path, change(settings)).unwrap();
        match unlock(&db, PASSWORD) {
            Err(LockError::KeyFileDamaged) if damaged => {}
            Err(LockError::WrongPassword) if !damaged => {}
            other => panic!("{settings}: {:?}", other.err()),
        }
    }
}

// Whoever hears that the password is wrong tries others for ever, and never looks for a copy of
// the key file.
#[test]
fn a_damaged_key_file_is_not_a_wrong_password() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = encrypted(dir.path());
    let path = dir.path().join("h.db.key");
    let good = fs::read_to_string(&path).unwrap();
    let line = good.lines().find(|l| l.starts_with("password ")).unwrap();
    let words: Vec<&str> = line.split(' ').collect();
    assert_eq!(words.len(), 9);
    // The passes, the salt, the nonce, the key, its tag and the checksum.
    for at in [2, 4, 5, 6, 7, 8] {
        let mut words = words.clone();
        let digit = if words[at].starts_with('4') { "5" } else { "4" };
        let word = format!("{digit}{}", &words[at][1..]);
        words[at] = &word;
        fs::write(&path, good.replace(line, &words.join(" "))).unwrap();
        let refused = unlock(&db, PASSWORD);
        assert!(matches!(refused, Err(LockError::KeyFileDamaged)), "{at}");
        let noticed = hoardling_core::lock::check_key_file(&db);
        assert!(matches!(noticed, Err(LockError::KeyFileDamaged)), "{at}");
    }
    fs::write(&path, good.replace(line, "")).unwrap();
    assert!(hoardling_core::lock::check_key_file(&db).is_err());
    fs::write(&path, good).unwrap();
    hoardling_core::lock::check_key_file(&db).unwrap();
}

// The same salt for everybody would let one table of passwords open every history.
#[test]
fn the_same_password_is_stored_differently_each_time() {
    let words = [(); 2].map(|()| {
        let dir = tempfile::tempdir().unwrap();
        encrypted(dir.path());
        let file = fs::read_to_string(dir.path().join("h.db.key")).unwrap();
        let line = file.lines().find(|l| l.starts_with("password ")).unwrap();
        line.split(' ').map(Into::into).collect::<Vec<String>>()
    });
    for (at, name) in [(4, "salt"), (5, "nonce"), (6, "key"), (7, "tag")] {
        assert_ne!(words[0][at], words[1][at], "{name}");
    }
}

// The store sets damaged files aside, and this one is fine.
#[test]
fn a_key_that_does_not_fit_is_not_damage() {
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (_, key) = encrypted(dir.path());
    let refused = |db: &Path| key.apply(&Connection::open(db).unwrap());
    let db = plain(other.path());
    assert!(matches!(refused(&db), Err(LockError::KeyDoesNotFit)));
    let its_key = encrypt(&db, PASSWORD).unwrap();
    assert!(matches!(refused(&db), Err(LockError::KeyDoesNotFit)));
    assert_whole(&db, Some(&its_key));
}

#[test]
fn file_holds_no_plain_text() {
    let dir = tempfile::tempdir().unwrap();
    let words = [
        MARKER,
        "code.exe",
        "CREATE TABLE",
        "clip_text",
        "SQLite format",
    ];
    // The control: the same search finds everything in a plain history.
    let db = plain(dir.path());
    assert!(words.iter().all(|w| holds(&db, w)));

    let key = encrypt(&db, PASSWORD).unwrap();
    let conn = open(&db, Some(&key));
    conn.execute_batch(
        "PRAGMA journal_mode = WAL; INSERT INTO clips SELECT NULL, app, data FROM clips",
    )
    .unwrap();
    // Still open, so the log is there and holds the new clips.
    let mut names = files(dir.path());
    assert_eq!(names, ["h.db", "h.db-shm", "h.db-wal", "h.db.key"]);
    assert!(fs::metadata(dir.path().join("h.db-wal")).unwrap().len() > 100_000);
    for name in names.drain(..) {
        for word in words {
            assert!(!holds(&dir.path().join(&name), word), "{word} in {name}");
        }
    }
}

#[test]
fn turning_it_off_restores_a_plain_file() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    assert_whole(&db, Some(&key));
    assert_eq!(files(dir.path()), ["h.db", "h.db.key"]);
    assert_eq!(plain_copy(&db), None);

    decrypt(&db, &key).unwrap();
    assert_whole(&db, None);
    assert_eq!(files(dir.path()), ["h.db"]);
}

#[cfg(unix)]
#[test]
fn nobody_else_may_open_the_files() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    let mode = |name: &str| {
        let file = fs::metadata(dir.path().join(name)).unwrap();
        file.permissions().mode() & 0o777
    };
    let key = encrypt(&db, PASSWORD).unwrap();
    for name in ["h.db", "h.db.key", "h.db.lock"] {
        assert_eq!(mode(name), 0o600, "{name}");
    }
    decrypt(&db, &key).unwrap();
    assert_eq!(mode("h.db"), 0o600);
}

#[cfg(unix)]
#[test]
fn a_link_is_not_followed() {
    use std::os::unix::fs::symlink;
    let (dir, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let theirs = plain(other.path());
    let before = fs::read(&theirs).unwrap();
    let (db, key) = encrypted(dir.path());
    let link = |name: &str| symlink(&theirs, dir.path().join(name)).unwrap();

    link("h.db.old");
    link("h.db.new");
    assert_eq!(clean_up(&db).unwrap(), Found::Encrypted);
    assert_eq!(files(dir.path()), ["h.db", "h.db.key"]);
    link("h.db.new");
    link("h.db.key-new");
    decrypt(&db, &key).unwrap();
    assert_whole(&db, None);

    // A history behind a link would stay readable there.
    fs::remove_file(&db).unwrap();
    link("h.db.old");
    assert_eq!(clean_up(&db).unwrap(), Found::Plain);
    assert!(!db.exists());
    link("h.db");
    let refused = encrypt(&db, PASSWORD);
    assert!(matches!(refused, Err(LockError::OnlyALink)));
    assert_eq!(files(dir.path()), ["h.db"]);
    assert!(fs::read(&theirs).unwrap() == before);
}

#[test]
fn old_log_is_not_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    // A log that a crash left behind, with a clip that is not in the database yet.
    let writer = open(&db, None);
    writer
        .execute("INSERT INTO meta VALUES ('late', 1)", [])
        .unwrap();
    let crashed = dir.path().join("crashed");
    fs::create_dir(&crashed).unwrap();
    for name in ["h.db", "h.db-wal"] {
        fs::copy(dir.path().join(name), crashed.join(name)).unwrap();
    }
    fs::write(crashed.join("h.db-journal"), MARKER).unwrap();
    drop(writer);

    let db = crashed.join("h.db");
    let key = encrypt(&db, PASSWORD).unwrap();
    assert_eq!(files(&crashed), ["h.db", "h.db.key"]);
    assert_whole(&db, Some(&key));
    assert_eq!(
        number(
            &open(&db, Some(&key)),
            "SELECT value FROM meta WHERE key = 'late'"
        ),
        1
    );
}

#[test]
fn a_history_in_use_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    let other = open(&db, None);
    number(&other, "SELECT count(*) FROM clips");
    assert!(matches!(encrypt(&db, PASSWORD), Err(LockError::Busy)));
    drop(other);
    assert_whole(&db, None);
    assert_eq!(files(dir.path()), ["h.db"]);
}

// Otherwise the second key file would replace the only one that opens the history.
#[test]
fn encrypting_twice_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    assert!(encrypt(&db, "another").is_err());
    assert!(unlock(&db, PASSWORD).unwrap().bytes() == key.bytes());
    assert_whole(&db, Some(&key));

    assert!(encrypt(&dir.path().join("none.db"), PASSWORD).is_err());
    assert_eq!(files(dir.path()), ["h.db", "h.db.key"]);
}

#[test]
fn password_change_leaves_the_database_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    set_login_blob(&db, Some(b"from the login")).unwrap();
    let before = fs::read(&db).unwrap();
    change_password(&db, &key, "another").unwrap();
    assert!(fs::read(&db).unwrap() == before);
    assert!(matches!(
        unlock(&db, PASSWORD),
        Err(LockError::WrongPassword)
    ));
    assert!(unlock(&db, "another").unwrap().bytes() == key.bytes());
    assert_eq!(login_blob(&db).unwrap().unwrap(), b"from the login");
    assert_eq!(files(dir.path()), ["h.db", "h.db.key"]);
}

#[test]
fn both_ways_unlock() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    assert_eq!(login_blob(&db).unwrap(), None);
    set_login_blob(&db, Some(&[0, 255, 16])).unwrap();
    assert_eq!(login_blob(&db).unwrap().unwrap(), [0, 255, 16]);
    assert!(unlock(&db, PASSWORD).is_ok());
    assert_whole(&db, Some(&unlock_with_login(&db, key.bytes()).unwrap()));
    // What the login kept from an earlier encryption, or something that is no key at all.
    for other in [&[7; 32][..], &[7; 5], &[]] {
        assert!(matches!(
            unlock_with_login(&db, other),
            Err(LockError::WrongKey)
        ));
    }

    set_login_blob(&db, None).unwrap();
    assert_eq!(login_blob(&db).unwrap(), None);
    assert!(unlock(&db, PASSWORD).is_ok());
}

#[test]
fn the_line_for_the_person_stands_beside_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    // A key file from before there was this line.
    assert_eq!(presence_blob(&db).unwrap(), None);
    set_presence_blob(&db, None).unwrap();

    set_login_blob(&db, Some(b"from the login")).unwrap();
    set_presence_blob(&db, Some(&[0, 255, 16])).unwrap();
    assert_eq!(presence_blob(&db).unwrap().unwrap(), [0, 255, 16]);
    set_presence_blob(&db, Some(b"from the person")).unwrap();
    assert_eq!(presence_blob(&db).unwrap().unwrap(), b"from the person");
    assert_eq!(login_blob(&db).unwrap().unwrap(), b"from the login");
    assert_whole(&db, Some(&unlock_with_login(&db, key.bytes()).unwrap()));

    change_password(&db, &key, "another").unwrap();
    assert_eq!(presence_blob(&db).unwrap().unwrap(), b"from the person");

    set_presence_blob(&db, None).unwrap();
    assert_eq!(presence_blob(&db).unwrap(), None);
    assert_eq!(login_blob(&db).unwrap().unwrap(), b"from the login");
    assert!(unlock(&db, "another").is_ok());

    set_presence_blob(&db, Some(b"from the person")).unwrap();
    decrypt(&db, &key).unwrap();
    assert!(matches!(presence_blob(&db), Err(LockError::KeyFileMissing)));
    encrypt(&db, PASSWORD).unwrap();
    assert_eq!(presence_blob(&db).unwrap(), None);
}

#[test]
fn a_damaged_line_for_the_login_or_the_person_leaves_the_password_working() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = encrypted(dir.path());
    let file = dir.path().join("h.db.key");
    let whole = fs::read(&file).unwrap();
    // The last one is an "a" with one bit changed, which is no text any more.
    for value in [&b"0g"[..], b"012", "\u{e4}".as_bytes(), b"\xe1"] {
        let lines = [&whole, &b"login "[..], value, b"\npresence ", value, b"\n"].concat();
        fs::write(&file, lines).unwrap();
        for blob in [login_blob(&db), presence_blob(&db)] {
            assert!(matches!(blob, Err(LockError::KeyFileDamaged)), "{value:x?}");
        }
        assert!(unlock(&db, PASSWORD).is_ok(), "{value:x?}");
    }
    set_login_blob(&db, None).unwrap();
    set_presence_blob(&db, None).unwrap();
    assert_eq!(fs::read(&file).unwrap(), whole);
}

// Otherwise the file would be too long to be read again, with the password in it.
#[test]
fn the_longest_lines_fit_into_the_key_file() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = encrypted(dir.path());
    set_login_blob(&db, Some(&[1; 16 * 1024])).unwrap();
    set_presence_blob(&db, Some(&[2; 8 * 1024])).unwrap();
    assert!(unlock(&db, PASSWORD).is_ok());
    for refused in [&[2; 8 * 1024 + 1][..], &[]] {
        assert!(set_presence_blob(&db, Some(refused)).is_err());
    }
    assert_eq!(presence_blob(&db).unwrap().unwrap(), [2; 8 * 1024]);
}

#[test]
fn backup_stays_encrypted() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    let backup = dir.path().join("b.db");
    let conn = open(&db, Some(&key));
    conn.execute("VACUUM INTO ?1", [backup.to_str().unwrap()])
        .unwrap();
    assert!(!holds(&backup, MARKER));
    // It opens with a copy of the key file.
    fs::copy(dir.path().join("h.db.key"), dir.path().join("b.db.key")).unwrap();
    assert_whole(&backup, Some(&unlock(&backup, PASSWORD).unwrap()));
}

#[test]
fn clean_up_leaves_other_histories_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    assert_eq!(clean_up(&db).unwrap(), Found::Encrypted);
    assert_whole(&db, Some(&key));

    // A key file beside a plain history may belong to an encrypted one that is on its way.
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    fs::write(dir.path().join("h.db.key"), "somebody's").unwrap();
    assert_eq!(clean_up(&db).unwrap(), Found::Plain);
    assert_eq!(files(dir.path()), ["h.db", "h.db.key"]);

    for none in ["none.db", "no folder/none.db"] {
        let found = clean_up(&dir.path().join(none)).unwrap();
        assert_eq!(found, Found::Plain, "{none}");
    }
}

// Otherwise the store would start a new one that anybody can read.
#[test]
fn a_lost_history_still_needs_its_key() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = encrypted(dir.path());
    for damaged in [&[0; 8192][..], &[7; 15], &[]] {
        fs::write(&db, damaged).unwrap();
        assert_eq!(clean_up(&db).unwrap(), Found::KeyOnly);
    }
    fs::remove_file(&db).unwrap();
    assert_eq!(clean_up(&db).unwrap(), Found::KeyOnly);

    let key = unlock(&db, PASSWORD).unwrap();
    fill(&open(&db, Some(&key)));
    assert_eq!(clean_up(&db).unwrap(), Found::Encrypted);
    assert_whole(&db, Some(&key));

    // Without a key file there never was a password.
    fs::remove_file(dir.path().join("h.db.key")).unwrap();
    fs::write(&db, [0; 8192]).unwrap();
    assert_eq!(clean_up(&db).unwrap(), Found::Plain);
}

#[test]
fn only_one_works_on_a_history() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    let other = File::open(dir.path().join("h.db.lock")).unwrap();
    other.try_lock().unwrap();
    let before = fs::read(dir.path().join("h.db.key")).unwrap();
    let refused = [
        clean_up(&db).map(|_| ()),
        encrypt(&db, PASSWORD).map(|_| ()),
        decrypt(&db, &key),
        change_password(&db, &key, "another"),
        set_login_blob(&db, Some(b"from the login")),
        set_presence_blob(&db, Some(b"from the person")),
    ];
    for result in refused {
        assert!(matches!(result, Err(LockError::InUse)), "{result:?}");
    }
    assert!(fs::read(dir.path().join("h.db.key")).unwrap() == before);
    assert_whole(&db, Some(&key));

    drop(other);
    change_password(&db, &key, "another").unwrap();
    decrypt(&db, &key).unwrap();
    assert!(dir.path().join("h.db.lock").exists());
}

// A program that another thread is starting has a copy of every open file for a moment.
#[test]
fn a_lock_ends_although_the_file_is_still_open_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lock");
    let file = File::create(&path).unwrap();
    let copy = file.try_clone().unwrap();
    let lock = hold_lock(file).unwrap();
    let other = File::open(&path).unwrap();
    assert!(other.try_lock().is_err());
    drop(lock);
    other.try_lock().unwrap();
    drop(copy);
}

// Somebody moves the encrypted history away without its key file, and starts again.
#[test]
fn a_key_file_of_another_history_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let (db, _) = encrypted(dir.path());
    let moved = dir.path().join("moved.db");
    fs::rename(&db, &moved).unwrap();

    // The first try fails, because the new history is in use.
    let other = open(&plain(dir.path()), None);
    number(&other, "SELECT count(*) FROM clips");
    assert!(encrypt(&db, "another").is_err());
    drop(other);
    let key = encrypt(&db, "another").unwrap();
    assert_whole(&db, Some(&key));

    let mut kept = files(dir.path());
    kept.retain(|name| name.starts_with("h.db.key.old-"));
    assert_eq!(kept.len(), 1);
    fs::rename(dir.path().join(&kept[0]), dir.path().join("moved.db.key")).unwrap();
    assert_whole(&moved, Some(&unlock(&moved, PASSWORD).unwrap()));
}

// An empty file and one full of zeros, as a power cut can leave it, are not encrypted. Otherwise
// the store would ask for a password that does not exist.
#[test]
fn a_file_without_a_beginning_is_not_encrypted() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("h.db");
    assert!(!is_encrypted(&db).unwrap());
    for bytes in [&[][..], &[1; 15], &[0; 4096], b"SQLite format 3\0 and more"] {
        fs::write(&db, bytes).unwrap();
        assert!(!is_encrypted(&db).unwrap());
    }
}

#[test]
fn errors_hold_no_key_and_no_password() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    let hex: String = key.bytes().iter().map(|b| format!("{b:02x}")).collect();
    // The history is gone, so every way in fails.
    fs::write(&db, [1; 8192]).unwrap();
    let errors = [
        key.apply(&Connection::open(&db).unwrap()).unwrap_err(),
        decrypt(&db, &key).unwrap_err(),
        encrypt(&db, PASSWORD).err().unwrap(),
    ];
    for e in errors {
        let text = format!("{e} {e:?}").to_lowercase();
        assert!(!text.contains(&hex) && !text.contains(PASSWORD), "{e}");
    }
}

#[test]
fn a_readable_copy_from_before_an_update_goes_too() {
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    let copy = |made: &str| {
        dir.path()
            .join(format!("h.db.before-update-000000000000{made}"))
    };
    let place_readable = || {
        let other = tempfile::tempdir().unwrap();
        fs::copy(plain(other.path()), copy("1")).unwrap();
        fs::write(copy("1-wal"), "the last clips").unwrap();
    };
    place_readable();
    encrypt(&db, PASSWORD).unwrap();
    assert_eq!(files(dir.path()), ["h.db", "h.db.key"]);

    // One that could not be deleted then, beside one from after the encryption. It
    // goes once the key has opened the history, see `before_update`.
    place_readable();
    fs::copy(&db, copy("2")).unwrap();
    fs::copy(dir.path().join("h.db.key"), copy("2.key")).unwrap();
    assert_eq!(plain_copy(&db), Some(copy("1")));
}

// A second name of a file shows what is left on the drive when the first is deleted.
#[test]
fn a_readable_copy_is_overwritten_with_its_log() {
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    let copy = dir.path().join("h.db.before-update-0000000000001");
    let log = dir.path().join("h.db.before-update-0000000000001-wal");
    fs::copy(&db, &copy).unwrap();
    fs::write(&log, format!("the log with {MARKER}")).unwrap();
    let left = [(&copy, "left"), (&log, "left-log")].map(|(file, name)| {
        let left = dir.path().join(name);
        fs::hard_link(file, &left).unwrap();
        left
    });
    let holds_text = |file: &PathBuf| {
        let bytes = fs::read(file).unwrap();
        bytes.windows(MARKER.len()).any(|w| w == MARKER.as_bytes())
    };
    assert!(left.iter().all(holds_text));
    encrypt(&db, PASSWORD).unwrap();
    assert!(!copy.exists() && !log.exists());
    assert!(!left.iter().any(holds_text));
}

// The log cannot be deleted, because a folder has its name.
#[test]
fn a_readable_copy_that_is_stuck_does_not_keep_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    let copy = |made: &str| {
        dir.path()
            .join(format!("h.db.before-update-000000000000{made}"))
    };
    for made in ["1", "2"] {
        fs::copy(&db, copy(made)).unwrap();
    }
    fs::create_dir(copy("1-wal")).unwrap();
    encrypt(&db, PASSWORD).unwrap();
    assert!(!copy("2").exists());
}

#[test]
fn a_readable_copy_stays_beside_a_history_that_was_set_aside_later() {
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    let copy = dir.path().join("h.db.before-update-0000000000001");
    fs::copy(&db, &copy).unwrap();
    fs::copy(&db, dir.path().join("h.db.damaged-2")).unwrap();
    encrypt(&db, PASSWORD).unwrap();
    assert_eq!(plain_copy(&db), Some(copy));
}

#[test]
fn a_readable_history_that_was_set_aside_is_told() {
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    let aside = dir.path().join("h.db.damaged-2");
    fs::copy(&db, &aside).unwrap();
    assert_eq!(plain_copy(&db), None);
    encrypt(&db, PASSWORD).unwrap();
    assert_eq!(plain_copy(&db), Some(aside.clone()));

    // One that was encrypted already is not readable.
    fs::copy(&db, &aside).unwrap();
    assert_eq!(plain_copy(&db), None);
}

#[test]
fn a_readable_copy_stays_while_clips_are_copied_back_from_it() {
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    let copy = dir.path().join("h.db.before-update-0000000000001");
    fs::copy(&db, &copy).unwrap();
    let note = "INSERT INTO meta VALUES ('recovered', 'h.db.before-update-0000000000001')";
    open(&db, None).execute_batch(note).unwrap();
    encrypt(&db, PASSWORD).unwrap();
    assert_eq!(plain_copy(&db), Some(copy));
}

#[test]
fn encrypting_deletes_what_a_crash_has_left_of_a_copy_but_none_that_it_cannot_read() {
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    let copy = |made: &str| {
        dir.path()
            .join(format!("h.db.before-update-000000000000{made}"))
    };
    let unfinished =
        ["new", "new-wal"].map(|end| dir.path().join(format!("h.db.before-update-{end}")));
    for left in unfinished.into_iter().chain([copy("1-wal")]) {
        fs::write(left, "SQLite format 3\0 and clips").unwrap();
    }
    fs::create_dir(copy("2")).unwrap();
    fs::write(copy("2-wal"), "may be encrypted").unwrap();
    encrypt(&db, PASSWORD).unwrap();
    let left = [
        "h.db",
        "h.db.before-update-0000000000002",
        "h.db.before-update-0000000000002-wal",
        "h.db.key",
    ];
    assert_eq!(files(dir.path()), left);
    assert_eq!(plain_copy(&db), Some(copy("2")));
}

#[test]
fn a_history_with_a_damaged_beginning_keeps_its_copy() {
    let dir = tempfile::tempdir().unwrap();
    let db = plain(dir.path());
    let copy = dir.path().join("h.db.before-update-0000000000001");
    fs::copy(&db, &copy).unwrap();
    let mut bytes = fs::read(&db).unwrap();
    bytes[0] ^= 1;
    fs::write(&db, bytes).unwrap();
    // It looks like an encrypted one, only without a key file.
    assert_eq!(clean_up(&db).unwrap(), Found::Encrypted);
    assert!(copy.exists());
    assert_eq!(plain_copy(&db), None);

    // One can be left from an encryption that was cut short, or from another history.
    let other = tempfile::tempdir().unwrap();
    encrypted(other.path());
    fs::copy(other.path().join("h.db.key"), dir.path().join("h.db.key")).unwrap();
    assert_eq!(clean_up(&db).unwrap(), Found::Encrypted);
    assert_eq!(plain_copy(&db), Some(copy));
}

// The key of the copy opens the history of today as well.
#[test]
fn a_new_password_counts_for_the_copies_too() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    set_login_blob(&db, Some(b"from the login")).unwrap();
    let copy = dir.path().join("h.db.before-update-0000000000001");
    let key_of = |db: &Path| dir.path().join(format!("{}.key", db.display()));
    fs::copy(&db, &copy).unwrap();
    fs::copy(key_of(&db), key_of(&copy)).unwrap();
    let other = tempfile::tempdir().unwrap();
    let of_another = dir.path().join("h.db.before-update-0000000000002");
    encrypted(other.path());
    fs::copy(other.path().join("h.db"), &of_another).unwrap();
    fs::copy(other.path().join("h.db.key"), key_of(&of_another)).unwrap();

    // Refused as a whole if one of them cannot be read or written.
    for in_the_way in ["1.key-new", "3.key"] {
        let in_the_way = dir
            .path()
            .join(format!("h.db.before-update-000000000000{in_the_way}"));
        fs::create_dir(&in_the_way).unwrap();
        assert!(change_password(&db, &key, "a new one").is_err());
        assert!(set_login_blob(&db, None).is_err());
        assert!(unlock(&db, PASSWORD).is_ok() && login_blob(&db).unwrap().is_some());
        fs::remove_dir(&in_the_way).unwrap();
    }

    // The copy comes first, so the login that was refused has gone there already.
    set_login_blob(&db, Some(b"from the login")).unwrap();
    change_password(&db, &key, "a new one").unwrap();
    for file in [&db, &copy] {
        assert!(matches!(
            unlock(file, PASSWORD),
            Err(LockError::WrongPassword)
        ));
        assert_whole(file, Some(&unlock(file, "a new one").unwrap()));
        assert!(login_blob(file).unwrap().is_some());
    }
    set_login_blob(&db, None).unwrap();
    assert_eq!(login_blob(&copy).unwrap(), None);
    assert!(unlock(&of_another, PASSWORD).is_ok());
}

#[test]
fn a_damaged_password_does_not_go_to_the_copies_with_another_change() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    let copy = dir.path().join("h.db.before-update-0000000000001");
    let key_of = |db: &Path| dir.path().join(format!("{}.key", db.display()));
    fs::copy(&db, &copy).unwrap();
    fs::copy(key_of(&db), key_of(&copy)).unwrap();
    let text = fs::read_to_string(key_of(&db)).unwrap();
    let damaged = text.replacen("password 65536", "password 65537", 1);
    fs::write(key_of(&db), damaged).unwrap();
    assert!(unlock(&db, PASSWORD).is_err());

    set_login_blob(&db, Some(b"from the login")).unwrap();
    assert!(login_blob(&copy).unwrap().is_some());
    set_login_blob(&db, None).unwrap();
    assert_eq!(login_blob(&copy).unwrap(), None);
    // Its key opens the history as well.
    assert!(unlock(&copy, PASSWORD).unwrap().bytes() == key.bytes());
}

#[test]
fn a_new_password_that_is_cut_short_leaves_one_that_opens() {
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    let file = |name: &str| dir.path().join(name);
    // In the order in which they get the new password.
    let all = ["h.db.before-update-0000000000001", "h.db.kept-2", "h.db"];
    for copy in &all[..2] {
        fs::copy(&db, file(copy)).unwrap();
        fs::copy(file("h.db.key"), file(&format!("{copy}.key"))).unwrap();
    }
    let opens = |name: &str, password: &str| {
        unlock(&file(name), password).is_ok_and(|its| its.bytes() == key.bytes())
    };
    for (written, stopped) in all.iter().enumerate() {
        let next = format!("password {written}");
        // A folder in the place of the new key file stops it where a crash could.
        let in_the_way = file(&format!("{stopped}.key-new"));
        fs::create_dir(&in_the_way).unwrap();
        assert!(change_password(&db, &key, &next).is_err());
        assert!(opens("h.db", PASSWORD) && !opens("h.db", &next));
        assert!(all[..written].iter().all(|name| opens(name, &next)));
        fs::remove_dir(&in_the_way).unwrap();
        fs::write(&in_the_way, "hoardling-key 1\npassw").unwrap();
    }
    change_password(&db, &key, "the last one").unwrap();
    for name in all {
        assert!(opens(name, "the last one") && !opens(name, PASSWORD));
        assert!(!file(&format!("{name}.key-new")).exists());
    }
}

#[test]
#[cfg(target_os = "linux")]
fn asking_for_a_readable_copy_keeps_the_locks_of_the_history() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let (db, key) = encrypted(dir.path());
    let store = open(&db, Some(&key));
    store
        .execute_batch("PRAGMA journal_mode = WAL; UPDATE clips SET data = x'00' WHERE id = 1")
        .unwrap();
    let inode = format!(":{} ", fs::metadata(&db).unwrap().ino());
    // Under load a line can be missing from one reading of it.
    let locked = || (0..20).any(|_| fs::read_to_string("/proc/locks").unwrap().contains(&inode));
    assert!(locked());
    assert_eq!(plain_copy(&db), None);
    assert!(locked());
}
