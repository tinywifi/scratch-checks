//! For a history from outside, such as a backup: whether only Hoardling has written it, how many
//! clips it holds, and how to open it without a trace.

use crate::Error;
use crate::limit::{LIMIT, within};
use crate::store::MIGRATIONS;
use rusqlite::Connection;
use std::path::Path;

/// Whether the history holds the tables and indexes that Hoardling makes, each
/// as Hoardling makes it, and nothing more. A trigger in a file from outside
/// would change later clips, and a condition in a table can take hours to check.
///
/// A history of an older layout is compared with that layout, and one of a newer
/// Hoardling is [`Error::NewerSchema`]. This says nothing about the clips
/// themselves or about damage.
///
/// No history of ours takes long, however many clips it holds. After 10 seconds
/// this gives up with the error code `OperationInterrupted`.
pub fn holds_only_ours(conn: &mut Connection) -> Result<bool, Error> {
    within(conn, LIMIT, compare)?
}

fn compare(conn: &Connection) -> Result<bool, Error> {
    let found: i64 = conn.query_row("PRAGMA main.user_version", [], |r| r.get(0))?;
    let supported = MIGRATIONS.len();
    if found > supported as i64 {
        let supported = supported as i64;
        return Err(Error::NewerSchema { found, supported });
    }
    if found < 1 {
        return Ok(false);
    }
    let empty = Connection::open_in_memory()?;
    for sql in &MIGRATIONS[..found as usize] {
        empty.execute_batch(sql)?;
    }
    let ours = entries(&empty, -1)?;
    // One more tells enough, and each can be as large as a file may be.
    Ok(entries(conn, ours.len() as i64 + 1)? == ours)
}

/// The number of clips in a history of any layout. Deleted ones that only wait
/// for an undo do not count.
pub fn count_clips(conn: &Connection) -> Result<u64, Error> {
    let waits: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('clips') WHERE name = 'deleted_at')",
        [],
        |r| r.get(0),
    )?;
    let which = if waits { "deleted_at IS NULL" } else { "1" };
    let sql = format!("SELECT count(*) FROM clips WHERE {which}");
    let clips: i64 = conn.query_row(&sql, [], |r| r.get(0))?;
    Ok(clips.max(0) as u64)
}

/// What SQLite opens a file from outside by, with the flags for reading only and
/// for addresses. It then takes over no log or journal that lies beside the file,
/// and makes no file there. If the file changes meanwhile, answers can be wrong.
///
/// Every byte is encoded, so nothing in the path can mean something in an address.
/// Without slashes SQLite sees no server in a path such as `\\server\share`, and
/// hands it to Windows as it is. Windows takes a long path only in the form that
/// `canonicalize` gives, and where a drive cannot tell that, the path stays.
pub fn read_only_address(path: &Path) -> String {
    #[cfg(windows)]
    let path = &path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let bytes = path.as_os_str().as_encoded_bytes();
    let encoded: String = bytes.iter().map(|b| format!("%{b:02X}")).collect();
    format!("file:{encoded}?mode=ro&immutable=1")
}

/// Kind, name, table and definition of everything in a database. The builds of
/// Hoardling did not all break the lines of a definition in the same places.
/// No more than `most`, or all if that is negative.
fn entries(conn: &Connection, most: i64) -> rusqlite::Result<Vec<[String; 4]>> {
    conn.prepare(
        "SELECT type, name, tbl_name, coalesce(sql, '') FROM main.sqlite_schema
         ORDER BY type, name, tbl_name, sql LIMIT ?1",
    )?
    .query_map([most], |r| {
        let sql: String = r.get(3)?;
        let words: Vec<&str> = sql.split_ascii_whitespace().collect();
        Ok([r.get(0)?, r.get(1)?, r.get(2)?, words.join(" ")])
    })?
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limit::tests::make_endless;
    use crate::{Capture, Format, Origin, Store, lock};
    use rusqlite::{ErrorCode, OpenFlags};
    use std::path::PathBuf;

    /// A history that has been in use, and is closed.
    fn used(dir: &Path) -> PathBuf {
        let path = dir.join("history.db");
        let mut store = Store::open(&path).unwrap().store;
        for text in ["first words", "second words"] {
            let formats = vec![Format {
                name: "text/plain".into(),
                data: text.into(),
            }];
            let capture = Capture {
                formats,
                source_app: None,
                at: 1000,
                origin: Origin::default(),
            };
            store.add(&capture).unwrap();
        }
        path
    }

    /// The same history with `sql` run on it.
    fn with(sql: &str) -> Connection {
        let dir = tempfile::tempdir().unwrap();
        let copy = Connection::open_in_memory().unwrap();
        let from = used(dir.path());
        let from = Connection::open(from).unwrap();
        copy.execute_batch(MIGRATIONS[0]).unwrap();
        for sql in &MIGRATIONS[1..] {
            copy.execute_batch(sql).unwrap();
        }
        let version = MIGRATIONS.len() as i64;
        copy.pragma_update(None, "user_version", version).unwrap();
        assert_eq!(entries(&copy, -1).unwrap(), entries(&from, -1).unwrap());
        copy.execute_batch(sql).unwrap();
        copy
    }

    #[test]
    fn a_history_of_ours_passes_also_as_a_copy_and_encrypted() {
        let dir = tempfile::tempdir().unwrap();
        let path = used(dir.path());
        let copy = dir.path().join("copy.db");
        let mut conn = Connection::open(&path).unwrap();
        assert!(holds_only_ours(&mut conn).unwrap());
        conn.execute("VACUUM INTO ?1", [copy.to_str().unwrap()])
            .unwrap();
        drop(conn);
        assert!(holds_only_ours(&mut Connection::open(&copy).unwrap()).unwrap());

        let key = lock::encrypt(&path, "password").unwrap();
        let mut conn = Connection::open(&path).unwrap();
        key.apply(&conn).unwrap();
        assert!(holds_only_ours(&mut conn).unwrap());
        conn.execute_batch("CREATE TRIGGER t AFTER DELETE ON clips BEGIN SELECT 1; END;")
            .unwrap();
        assert!(!holds_only_ours(&mut conn).unwrap());
        drop(conn);
        lock::decrypt(&path, &key).unwrap();
        assert!(!holds_only_ours(&mut Connection::open(&path).unwrap()).unwrap());
    }

    #[test]
    fn anything_else_in_the_file_is_noticed() {
        assert!(holds_only_ours(&mut with("")).unwrap());
        for sql in [
            "CREATE TRIGGER t AFTER INSERT ON formats BEGIN
                 UPDATE formats SET data = 'other' WHERE id = new.id;
             END;",
            "CREATE VIEW v AS SELECT * FROM clips;",
            "CREATE TABLE kept (data BLOB);",
            "CREATE INDEX i ON clips(preview);",
            "CREATE VIRTUAL TABLE more USING fts5(text);",
            "DROP INDEX clips_hash;",
            "DROP INDEX clips_hash; CREATE INDEX clips_hash ON clips(hash);",
            "DROP TABLE meta;
             CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL CHECK (value > 0))
             WITHOUT ROWID;",
            // Names that belong to SQLite itself hide nothing.
            "PRAGMA writable_schema = ON;
             INSERT INTO sqlite_schema VALUES ('trigger', 'sqlite_sequence', 'formats', 0,
                 'CREATE TRIGGER t AFTER INSERT ON formats BEGIN SELECT 1; END');",
            "PRAGMA writable_schema = ON;
             UPDATE sqlite_schema SET sql = replace(sql, 'INTEGER NOT NULL', 'INTEGER')
                 WHERE name = 'clips';",
            // SQLite takes this kind of space for a letter.
            "PRAGMA writable_schema = ON;
             UPDATE sqlite_schema SET sql = replace(sql, 'kind INTEGER', 'kind' || char(160) || 'INTEGER')
                 WHERE name = 'clips';",
        ] {
            assert!(!holds_only_ours(&mut with(sql)).unwrap(), "{sql}");
        }
    }

    #[test]
    fn an_endless_list_of_tables_is_given_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = used(dir.path());
        make_endless(&path);
        let mut conn = Connection::open(&path).unwrap();
        let given_up = holds_only_ours(&mut conn);
        assert!(
            matches!(&given_up, Err(Error::Db(e))
                if e.sqlite_error_code() == Some(ErrorCode::OperationInterrupted)),
            "{given_up:?}"
        );
    }

    fn open_by_address(path: &Path) -> rusqlite::Result<Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
        Connection::open_with_flags(read_only_address(path), flags)
    }

    #[test]
    fn a_file_in_any_folder_opens_by_its_address_and_no_log_beside_it_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let mut names = vec!["100% sure", "%41", "a#b&mode=rwc", "ä 日本", "a;b=c+d"];
        if cfg!(unix) {
            names.extend(["what?mode=memory", r"\\server\share"]);
        }
        for name in names {
            let folder = dir.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            let path = used(&folder);
            // The table is only in the log.
            let user = Connection::open(&path).unwrap();
            user.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); CREATE TABLE later (x)")
                .unwrap();
            let files = || std::fs::read_dir(&folder).unwrap().count();
            let before = files();
            // On Windows the second one begins with `\\?\`.
            for path in [&path, &path.canonicalize().unwrap()] {
                let mut conn = open_by_address(path).unwrap();
                assert!(holds_only_ours(&mut conn).unwrap(), "{name}");
                assert_eq!(count_clips(&conn).unwrap(), 2);
                conn.execute_batch("CREATE TABLE more (x)").unwrap_err();
            }
            assert_eq!(files(), before);
        }
        open_by_address(&dir.path().join("missing")).unwrap_err();
    }

    /// A used history with more than the 259 characters that Windows takes in a plain path.
    fn far_away(dir: &Path) -> PathBuf {
        let folder = dir.join("x".repeat(200)).join("y".repeat(100));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("history.db");
        std::fs::copy(used(dir), &path).unwrap();
        path
    }

    #[test]
    fn a_history_with_a_long_path_opens_by_its_address() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = open_by_address(&far_away(dir.path())).unwrap();
        assert!(holds_only_ours(&mut conn).unwrap());
        assert_eq!(count_clips(&conn).unwrap(), 2);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs the share of the drive with the temporary files, such as \\\\localhost\\C$"]
    fn a_file_on_a_network_drive_opens_by_its_address() {
        let dir = tempfile::tempdir().unwrap();
        for path in [far_away(dir.path()), dir.path().join("history.db")] {
            let shared = path.to_str().unwrap().replacen(':', "$", 1);
            let shared = PathBuf::from(format!(r"\\localhost\{shared}"));
            for path in [&shared, &shared.canonicalize().unwrap()] {
                let mut conn = open_by_address(path).unwrap();
                assert!(holds_only_ours(&mut conn).unwrap());
            }
        }
    }

    // Each can be as large as a file may be, and a small file can name the same one many times.
    #[test]
    fn the_first_entry_too_many_is_the_last_one_read() {
        let mut conn = with(
            "PRAGMA writable_schema = ON;
             INSERT INTO sqlite_schema VALUES ('view', 'v', 'v', 0, 'CREATE VIEW v AS SELECT 1'),
                 ('view', 'w', 'w', 0, x'FF');",
        );
        assert!(!holds_only_ours(&mut conn).unwrap());
    }

    // A backup of an older Hoardling can be restored, and the store then changes its layout.
    #[test]
    fn every_layout_is_compared_with_itself() {
        for version in 1..=MIGRATIONS.len() {
            let mut conn = Connection::open_in_memory().unwrap();
            for sql in &MIGRATIONS[..version] {
                conn.execute_batch(sql).unwrap();
            }
            let set =
                |conn: &Connection, n: i64| conn.pragma_update(None, "user_version", n).unwrap();
            set(&conn, version as i64);
            assert!(holds_only_ours(&mut conn).unwrap(), "{version}");
            for not_a_layout in [0, -1] {
                set(&conn, not_a_layout);
                assert!(!holds_only_ours(&mut conn).unwrap());
            }
            let newer = MIGRATIONS.len() as i64 + 1;
            set(&conn, newer);
            let refused = holds_only_ours(&mut conn);
            assert!(matches!(refused, Err(Error::NewerSchema { found, .. }) if found == newer));
        }
    }
}
