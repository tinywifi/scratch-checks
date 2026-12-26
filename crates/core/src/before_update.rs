//! The copy of a history that is made before an update changes its layout.
use crate::lock::{create, settle_folder};
use crate::store::{
    ENDINGS, Error, Store, aside_name, free_name, is_plain, move_history, path_of, recovered,
    with_ending,
};
use rusqlite::Connection;
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::fs::{File, remove_file};
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};

// It also holds the clips that are deleted after the update, so it cannot stay
// for ever.
const KEPT_MS: u128 = 7 * 86_400_000;
const WHY: &str = "before-update";
// The name of a complete copy until the layout is changed. After a crash it counts like
// any other, because the history can have been damaged in the update.
const WHY_WAITING: &str = "before-unfinished-update";
// The name of one that is not complete.
const UNFINISHED: &str = ".before-update-new";
// SQLite stores nothing here. Without a write-ahead log these bytes carry its lock,
// and on Windows nobody else can then read them.
const LOCKED: Range<u64> = 1 << 30..(1 << 30) + 512;

/// A complete copy, and how many files it has.
pub(crate) struct Copied {
    pub(crate) path: PathBuf,
    files: usize,
}

/// Copies the history as it is, byte for byte, so an encrypted one stays that and
/// opens with the key file beside the copy. The caller holds the write lock, and
/// under that the file and its log belong together.
pub(crate) fn copy(conn: &Connection, history: &Path) -> io::Result<Copied> {
    let mut copy = Copied {
        path: with_ending(history, UNFINISHED),
        files: 0,
    };
    let _ = remove(&copy.path);
    // From updates that were cut short. The first of those can have damaged the
    // history, and nobody knows it yet. Then only the first copy is whole.
    let mut waiting = deletable(conn).unwrap_or_default();
    waiting.retain(|copy| aside_name(&copy.path).is_some_and(|(_, why, _)| why == WHY_WAITING));
    waiting.sort_by_key(|copy| copy.made.unwrap_or(u128::MAX));
    let mut waiting = waiting.into_iter();
    let first = waiting.next();
    for later in waiting {
        let _ = remove(&later.path);
    }
    let mut files = copy_files(history, &copy.path);
    if let Some(first) = first
        && files.as_ref().is_err_and(is_full)
    {
        let _ = remove(&copy.path);
        let _ = remove(&first.path);
        files = copy_files(history, &copy.path);
    }
    let copied = files.and_then(|files| {
        copy.files = files;
        copy.rename(free_name(history, WHY_WAITING))
    });
    if let Err(e) = copied {
        let _ = remove(&copy.path);
        return Err(e);
    }
    Ok(copy)
}

impl Copied {
    /// Gives the copy its last name, right before the change counts.
    pub(crate) fn keep(&mut self, history: &Path) -> io::Result<()> {
        self.rename(free_name(history, WHY))
    }

    // An error if it does not have all its files any more: a virus scanner may have
    // taken one away.
    fn rename(&mut self, to: PathBuf) -> io::Result<()> {
        // The history comes last, so a copy that has it has everything.
        let moved = move_history(&self.path, &to, &[".key", "-wal", ""])?;
        self.path = to;
        settle_folder(&self.path);
        if moved < self.files {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(())
    }
}

fn is_full(e: &io::Error) -> bool {
    use io::ErrorKind::{QuotaExceeded, StorageFull};
    matches!(e.kind(), StorageFull | QuotaExceeded)
}

fn copy_files(history: &Path, copy: &Path) -> io::Result<usize> {
    let mut files = 0;
    for ending in ["", "-wal", ".key"] {
        let from = match File::open(with_ending(history, ending)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && !ending.is_empty() => continue,
            file => file?,
        };
        let copied = create(&with_ending(copy, ending)).and_then(|mut to| {
            let gap = if ending.is_empty() { LOCKED } else { 0..0 };
            copy_without(&from, &mut to, gap)?;
            to.sync_all()
        });
        // As in `is_plain`: closing it would drop the locks of the store.
        #[cfg(unix)]
        std::mem::forget(from);
        copied?;
        files += 1;
    }
    Ok(files)
}

// Leaves out what lies in the gap. The files have to be new or at their start.
fn copy_without(mut from: &File, to: &mut File, gap: Range<u64>) -> io::Result<()> {
    if from.metadata()?.len() > gap.end {
        io::copy(&mut from.take(gap.start), to)?;
        from.seek(SeekFrom::Start(gap.end))?;
        to.seek(SeekFrom::Start(gap.end))?;
    }
    io::copy(&mut from, to)?;
    Ok(())
}

// What can lie beside a history or a copy. The last one is from a change of the password
// that a crash has ended, and it holds the key.
fn endings_beside() -> impl Iterator<Item = &'static str> {
    ENDINGS[1..].iter().copied().chain([".key-new"])
}

/// The history goes first, so a copy that is still there is a whole one.
pub(crate) fn remove(copy: &Path) -> io::Result<()> {
    for ending in [""].into_iter().chain(endings_beside()) {
        match remove_file(with_ending(copy, ending)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            removed => removed?,
        }
    }
    Ok(())
}

/// Whether a file that was put aside for this reason is a copy.
pub(crate) fn is_copy(why: &str) -> bool {
    [WHY, WHY_WAITING].contains(&why)
}

/// A history that was set aside, or copied before an update.
pub(crate) struct Aside {
    pub(crate) path: PathBuf,
    pub(crate) is_copy: bool,
    /// None if there is only what a crash has left of it, which nobody can use.
    pub(crate) made: Option<u128>,
}

/// All of this history that lie beside it.
pub(crate) fn asides(history: &Path) -> io::Result<Vec<Aside>> {
    let name = history.file_name().and_then(|name| name.to_str());
    let unfinished = with_ending(history, UNFINISHED);
    let folder = history.parent().filter(|f| !f.as_os_str().is_empty());
    let mut paths = BTreeSet::new();
    for file in std::fs::read_dir(folder.unwrap_or(Path::new(".")))? {
        if let Some(file) = file?.file_name().to_str() {
            let ending = endings_beside().find(|ending| file.ends_with(ending));
            let whole = &file[..file.len() - ending.map_or(0, str::len)];
            paths.insert(history.with_file_name(whole));
        }
    }
    let aside = |path: PathBuf| {
        let (is_copy, made) = if path == unfinished {
            (true, None)
        } else {
            let (_, why, ms) = aside_name(&path).filter(|(of, ..)| Some(*of) == name)?;
            // One that cannot be looked at now, as on a network drive, is there.
            let is_there = path.try_exists().unwrap_or(true);
            (is_copy(why), is_there.then_some(ms))
        };
        Some(Aside {
            path,
            is_copy,
            made,
        })
    };
    Ok(paths.into_iter().filter_map(aside).collect())
}

/// The copies that may be deleted. One stays as long as a history that was set
/// aside later lies beside it: what that one has lost may only be in the copy. So
/// does the one from which a [`Rescue`](crate::Rescue) has not copied everything.
pub(crate) fn deletable(conn: &Connection) -> Result<Vec<Aside>, Error> {
    let Some(history) = path_of(conn) else {
        return Ok(Vec::new());
    };
    let needed = recovered(conn)?.map(|name| history.with_file_name(name));
    let mut copies = asides(history)?;
    let others = copies.iter().filter(|aside| !aside.is_copy);
    let last = others.filter_map(|aside| aside.made).max();
    let free = |copy: &Aside| copy.made > last && Some(&copy.path) != needed.as_ref();
    copies.retain(|copy| copy.is_copy && (copy.made.is_none() || free(copy)));
    Ok(copies)
}

/// What [`Store::copies_before_update`] has found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyBeforeUpdate {
    /// [`Rescue`](crate::Rescue) and [`Store::delete_set_aside`] take it.
    pub path: PathBuf,
    /// In milliseconds since 1970, by the clock of that time. If that was behind, it
    /// is right after the time of the one before.
    pub made: i64,
    /// Without a key. Also true if nobody can tell now.
    pub is_readable: bool,
}

impl Store {
    /// The copies of this history from before an update that are there now, the last
    /// one first. For what a person has to know: after [`Store::forget_deleted`]
    /// that deleted clips are still in a copy, and beside a damaged history that a
    /// copy may have what it has lost.
    pub fn copies_before_update(&self) -> Result<Vec<CopyBeforeUpdate>, Error> {
        let Some(history) = path_of(&self.conn) else {
            return Ok(Vec::new());
        };
        let copies = asides(history)?.into_iter().filter(|aside| aside.is_copy);
        let copy = |aside: Aside| {
            Some(CopyBeforeUpdate {
                made: aside.made? as i64,
                is_readable: is_plain(&aside.path, false).unwrap_or(true),
                path: aside.path,
            })
        };
        let mut copies: Vec<_> = copies.filter_map(copy).collect();
        copies.sort_by_key(|copy| Reverse(copy.made));
        Ok(copies)
    }
}

/// Deletes what a crash has left of copies.
pub(crate) fn delete_leftovers(conn: &Connection) {
    // What cannot be deleted now is tried again at the next start.
    for copy in deletable(conn).unwrap_or_default() {
        if copy.made.is_none() {
            let _ = remove(&copy.path);
        }
    }
}

/// Deletes the copies that have had their time, and all but the last one. Only for a
/// history in which `check` has found nothing: with any damage a copy can be all that
/// is left.
pub(crate) fn delete_old(conn: &Connection, now: i64) {
    // Something else has deleted the file of this history, and what is still open here
    // is gone once it is closed.
    if path_of(conn).is_none_or(|history| !history.exists()) {
        return;
    }
    let mut copies = deletable(conn).unwrap_or_default();
    // One from the future has the time of a clock that was wrong.
    let is_old = |copy: &Aside| {
        copy.made
            .is_none_or(|made| (now as u128).abs_diff(made) > KEPT_MS)
    };
    let last = copies.iter().filter(|copy| !is_old(copy));
    let last = last.filter_map(|copy| copy.made).max();
    copies.retain(|copy| is_old(copy) || copy.made < last);
    for copy in copies {
        let _ = remove(&copy.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock;

    #[test]
    fn the_locked_bytes_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("from");
        std::fs::write(&from, "0123456789").unwrap();
        for (gap, copied) in [
            (0..0, "0123456789"),
            (3..5, "012\0\x0056789"),
            (8..12, "0123456789"),
            (10..12, "0123456789"),
        ] {
            let to = dir.path().join("to");
            let mut file = File::create(&to).unwrap();
            copy_without(&File::open(&from).unwrap(), &mut file, gap).unwrap();
            assert_eq!(std::fs::read_to_string(&to).unwrap(), copied);
        }
    }

    #[test]
    fn a_copy_stays_for_7_days() {
        const NOW: i64 = 1_800_000_000_000;
        const WEEK: i64 = 7 * 86_400_000;
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("clips.db");
        let conn = Store::open(&history).unwrap().store.conn;
        // The last two are from a clock that was ahead.
        for age in [0, WEEK, WEEK + 1, 30 * WEEK, -WEEK, -WEEK - 1] {
            let copy = with_ending(&history, &format!(".{WHY}-{}", NOW - age));
            std::fs::write(&copy, "").unwrap();
            delete_old(&conn, NOW);
            assert_eq!(copy.exists(), age.abs() <= WEEK, "{age}");
            let _ = remove(&copy);
        }
    }

    #[test]
    fn only_the_last_copy_stays() {
        const NOW: i64 = 1_800_000_000_000;
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("clips.db");
        let conn = Store::open(&history).unwrap().store.conn;
        let [first, second, too_late] = [NOW - 2, NOW - 1, 2 * NOW].map(|made| {
            let copy = with_ending(&history, &format!(".{WHY}-{made}"));
            std::fs::write(&copy, "").unwrap();
            copy
        });
        delete_old(&conn, NOW);
        assert_eq!(
            [first, second, too_late].map(|copy| copy.exists()),
            [false, true, false]
        );
    }

    #[test]
    fn a_readable_copy_goes_when_the_key_has_opened_the_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        drop(Store::open(&path).unwrap());
        let key = lock::encrypt(&path, "a password").unwrap();
        // It could not be deleted then, and its time is not over.
        let readable = free_name(&path, WHY);
        std::fs::write(&readable, "SQLite format 3\0 and clips").unwrap();
        assert_eq!(lock::plain_copy(&path), Some(readable));
        let conn = Connection::open(&path).unwrap();
        key.apply(&conn).unwrap();
        drop(Store::setup(conn, None).unwrap());
        assert_eq!(lock::plain_copy(&path), None);
        assert!(asides(&path).unwrap().is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn a_copy_that_cannot_be_looked_at_is_no_leftover() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("clips.db");
        let conn = Store::open(&history).unwrap().store.conn;
        // A link to itself.
        let copy = with_ending(&history, &format!(".{WHY}-{}", crate::store::now_ms()));
        std::os::unix::fs::symlink(&copy, &copy).unwrap();
        assert!(copy.try_exists().is_err());
        delete_leftovers(&conn);
        assert!(copy.symlink_metadata().is_ok());
    }

    // An encryption was cut short right after the key file, and later the history was
    // lost.
    #[test]
    fn a_new_history_with_the_key_of_a_lost_one_leaves_the_readable_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        drop(Store::open(&path).unwrap());
        let readable = free_name(&path, WHY);
        std::fs::copy(&path, &readable).unwrap();
        let other = tempfile::tempdir().unwrap();
        let other = other.path().join("clips.db");
        drop(Store::open(&other).unwrap());
        lock::encrypt(&other, "a password").unwrap();
        std::fs::copy(with_ending(&other, ".key"), with_ending(&path, ".key")).unwrap();
        std::fs::remove_file(&path).unwrap();

        assert_eq!(lock::clean_up(&path).unwrap(), lock::Found::KeyOnly);
        let key = lock::unlock(&path, "a password").unwrap();
        let conn = Connection::open(&path).unwrap();
        key.apply(&conn).unwrap();
        assert!(Store::setup(conn, None).unwrap().created);
        assert!(readable.exists());
    }

    #[test]
    fn the_copy_of_an_encrypted_history_is_encrypted_and_opens_with_its_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let old = Connection::open(&path).unwrap();
        old.execute_batch(include_str!("../tests/fixtures/layout-1.sql"))
            .unwrap();
        drop(old);
        let key = lock::encrypt(&path, "a password").unwrap();
        let open = |path: &Path, key: &lock::DbKey| {
            let conn = Connection::open(path).unwrap();
            key.apply(&conn).unwrap();
            conn
        };
        // Some of it is only in the log.
        let side = open(&path, &key);
        side.execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
             UPDATE clips SET preview = 'in the log' WHERE id = 1",
        )
        .unwrap();

        let opened = Store::setup(open(&path, &key), None).unwrap();
        let copy = opened.saved_before_update.unwrap();
        assert!(lock::is_encrypted(&copy).unwrap());
        for ending in ["", "-wal"] {
            let bytes = std::fs::read(with_ending(&copy, ending)).unwrap();
            assert!(!bytes.windows(5).any(|w| w == b"words"));
        }
        // Without anything that belongs to the history itself.
        drop((opened.store, side));
        std::fs::remove_file(with_ending(&path, ".key")).unwrap();
        let key = lock::unlock(&copy, "a password").unwrap();
        let (clips, version): (i64, i64) = open(&copy, &key)
            .query_row(
                "SELECT count(*), (SELECT user_version FROM pragma_user_version)
                 FROM clips WHERE id < 5",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((clips, version), (3, 1));
        let preview: String = open(&copy, &key)
            .query_row("SELECT preview FROM clips WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(preview, "in the log");
    }
}
