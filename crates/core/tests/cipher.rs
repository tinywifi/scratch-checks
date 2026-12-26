// Links the cipher that SQLite asks for.
use hoardling_core as _;
use rusqlite::{Connection, Result};
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

fn open(path: &Path, key: &str) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(&format!("PRAGMA key = \"x'{}'\"", key.repeat(32)))
        .unwrap();
    conn
}

fn text(conn: &Connection, sql: &str) -> Result<String> {
    conn.query_row(sql, [], |r| r.get(0))
}

// Without the flags in .cargo/config.toml, Linux and macOS would quietly use another one, and
// two first openings at the same moment could fail.
#[test]
fn our_flags_are_used() {
    let dir = tempfile::tempdir().unwrap();
    let conn = open(&dir.path().join("a.db"), "2a");
    assert_eq!(text(&conn, "PRAGMA cipher_provider").unwrap(), "rustcrypto");
    let options = "SELECT group_concat(compile_options, ' ') FROM pragma_compile_options";
    let options = text(&conn, options).unwrap();
    assert!(options.contains("EXTRA_INIT_MUTEXED=sqlcipher_extra_init"));
}

// Everything still opens if the numbers are always the same, but equal pages then look equal.
#[test]
fn every_page_has_its_own_start_value() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.db");
    open(&path, "2a")
        .execute_batch(
            "CREATE TABLE notes (text BLOB); INSERT INTO notes VALUES (zeroblob(200000))",
        )
        .unwrap();
    let file = std::fs::read(&path).unwrap();
    // The last 80 bytes of a page are its start value and its checksum.
    let starts: HashSet<&[u8]> = file.chunks(4096).map(|p| &p[4016..4032]).collect();
    assert!(starts.len() > 40);
    assert_eq!(starts.len(), file.len() / 4096);
}

#[test]
fn a_file_written_here_opens_only_with_its_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.db");
    let conn = open(&path, "2a");
    conn.execute_batch("CREATE TABLE notes (text TEXT); INSERT INTO notes VALUES ('kept')")
        .unwrap();
    drop(conn);

    let file = std::fs::read(&path).unwrap();
    for word in ["SQLite format 3", "CREATE TABLE", "kept"] {
        assert!(
            !file.windows(word.len()).any(|w| w == word.as_bytes()),
            "{word}"
        );
    }
    assert_eq!(
        text(&open(&path, "2a"), "SELECT text FROM notes").unwrap(),
        "kept"
    );
    assert!(text(&open(&path, "2b"), "SELECT text FROM notes").is_err());
}

// The fixture comes from SQLCipher 4.12 with OpenSSL.
#[test]
fn a_file_from_sqlcipher_opens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.db");
    std::fs::write(&path, include_bytes!("fixtures/sqlcipher4.bin")).unwrap();
    let conn = open(&path, "2a");
    assert_eq!(
        text(&conn, "SELECT text FROM notes").unwrap(),
        "written by SQLCipher 4.12"
    );
}

// SQLCipher has a log of its own, and it goes to standard error.
#[test]
fn a_wrong_key_prints_nothing() {
    let run = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_file_written_here_opens_only_with_its_key",
            "--nocapture",
        ])
        .output()
        .unwrap();
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stderr), "");
}
