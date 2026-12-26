//! Ends the look at a database from outside that takes too long, and waits for a file that somebody
//! else holds for a moment.

use rusqlite::Connection;
use std::io;
use std::thread;
use std::time::{Duration, Instant};

/// A file of a few pages can keep SQLite busy for years, since its pages may point to one another.
pub(crate) const LIMIT: Duration = Duration::from_secs(10);

const STEPS_PER_LOOK: i32 = 1000;

pub(crate) const TRIES: u32 = 5;
const PAUSE: Duration = Duration::from_millis(200);

/// Whatever is running when the time is up ends with `ErrorCode::OperationInterrupted`.
pub(crate) fn within<T>(
    conn: &mut Connection,
    limit: Duration,
    work: impl FnOnce(&Connection) -> T,
) -> rusqlite::Result<T> {
    let end = Instant::now() + limit;
    conn.progress_handler(STEPS_PER_LOOK, Some(move || Instant::now() >= end))?;
    let done = work(conn);
    conn.progress_handler(0, None::<fn() -> bool>)?;
    Ok(done)
}

// For a file that somebody may be writing: nothing means it moved, and on Windows
// an error can be a lock held for a moment.
pub(crate) fn retry<T>(mut attempt: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let mut last = io::Error::new(
        io::ErrorKind::ResourceBusy,
        "another program is saving clips there right now, close it and try again",
    );
    for tries in 0..TRIES {
        if tries > 0 {
            thread::sleep(PAUSE);
        }
        match attempt() {
            Ok(Some(done)) => return Ok(done),
            Ok(None) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(e),
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    const PAGE: usize = 4096;

    /// Makes the list of tables of a closed database endless. It stays valid: its pages name the
    /// same pages again and again, down to one that holds an index which was there already.
    pub(crate) fn make_endless(db: &Path) {
        let conn = Connection::open(db).unwrap();
        conn.execute_batch("PRAGMA journal_mode = DELETE; CREATE TABLE last (x UNIQUE); VACUUM;")
            .unwrap();
        drop(conn);
        let mut file = fs::read(db).unwrap();
        // Pages of 4096 bytes, and the whole list on the first one.
        assert_eq!((&file[16..18], file[100]), (&[16, 0][..], 13));
        let pages = file.len() / PAGE;

        // The first page moves back by the header of the file, which only it has.
        let entries = usize::from(u16::from_be_bytes([file[103], file[104]]));
        let mut whole = file[..PAGE].to_vec();
        whole.copy_within(100..108 + 2 * entries, 0);
        // The entry for the index of `last` is the newest one.
        let mut one = whole.clone();
        one[3..5].copy_from_slice(&1u16.to_be_bytes());
        one.copy_within(8 + 2 * (entries - 1)..8 + 2 * entries, 8);
        file.extend(whole);
        file.extend(one);
        let page = |n: usize| (n as u32).to_be_bytes();
        for level in 0..5 {
            let below = page(pages + 2 + level);
            file.extend(points_to(&vec![below; 400], below, 0));
        }
        let first = points_to(&[page(pages + 1)], page(pages + 7), 100);
        file[100..PAGE].copy_from_slice(&first[100..]);
        let count = page(file.len() / PAGE);
        file[28..32].copy_from_slice(&count);
        fs::write(db, file).unwrap();
    }

    /// A page of a table that holds only the numbers of others.
    fn points_to(left: &[[u8; 4]], right: [u8; 4], header: usize) -> Vec<u8> {
        let mut page = vec![0; PAGE];
        let start = PAGE - 5 * left.len();
        for (n, below) in left.iter().enumerate() {
            let at = start + 5 * n;
            page[at..at + 4].copy_from_slice(below);
            page[at + 4] = 1;
            let pointer = header + 12 + 2 * n;
            page[pointer..pointer + 2].copy_from_slice(&(at as u16).to_be_bytes());
        }
        page[header] = 5;
        page[header + 3..header + 5].copy_from_slice(&(left.len() as u16).to_be_bytes());
        page[header + 5..header + 7].copy_from_slice(&(start as u16).to_be_bytes());
        page[header + 8..header + 12].copy_from_slice(&right);
        page
    }

    #[test]
    fn waits_out_a_lock_but_not_a_missing_file() {
        let mut tries = 0;
        let done = retry(|| {
            tries += 1;
            match tries {
                1 => Err(io::Error::other("locked")),
                _ => Ok(Some(tries)),
            }
        });
        assert_eq!(done.unwrap(), 2);

        let mut tries = 0;
        let gone = retry(|| {
            tries += 1;
            Err::<Option<()>, _>(io::ErrorKind::NotFound.into())
        });
        assert!(gone.is_err());
        assert_eq!(tries, 1);
    }

    #[test]
    fn a_look_that_takes_too_long_is_ended_and_the_next_one_is_not() {
        let mut conn = Connection::open_in_memory().unwrap();
        let count = |conn: &Connection, to: u64| {
            let sql = "WITH RECURSIVE n(i) AS (VALUES (1) UNION ALL SELECT i + 1 FROM n
                       WHERE i < ?1) SELECT count(*) FROM n";
            conn.query_row(sql, [to as i64], |r| r.get::<_, i64>(0))
        };
        let limit = Duration::from_millis(50);
        let ended = within(&mut conn, limit, |conn| count(conn, 100_000_000)).unwrap();
        let code = ended.unwrap_err().sqlite_error_code();
        assert_eq!(code, Some(rusqlite::ErrorCode::OperationInterrupted));
        std::thread::sleep(limit);
        assert_eq!(count(&conn, 100_000).unwrap(), 100_000);
    }
}
