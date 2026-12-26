//! What goes in and out of a history as a whole: an import, an export, a backup,
//! and a backup that takes the place of the history.

use crate::archive::{Entry, MAX_GROUP_LEVELS, MAX_NAME_BYTES, Writer, check_entry};
use crate::lock::{self, DbKey, Found, LockError};
use crate::store::{
    self, ENDINGS, Error, Store, add_formats, format_set, index_clip, keep_leftovers, last_aside,
    move_history, recovered, rename, set_recovered, total_size, unindex, with_ending,
};
use crate::{
    Capture, ClipId, GroupId, Incoming, Skipped, count_clips, holds_only_ours, organise,
    read_only_address,
};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, ffi, params};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufWriter, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

/// Takes the clips of an import one by one, with an `Err` for each one that its
/// source had to leave out. Once it returns false, nothing more is taken.
pub type Clips<'a> = dyn FnMut(Result<Incoming, Skipped>) -> bool + 'a;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    pub added: u64,
    /// Clips that were there already. They were not added a second time.
    pub merged: u64,
    /// Why something was left out, once for each clip and also for each format of a
    /// clip that came without it.
    pub skipped: Vec<&'static str>,
    /// All of it is in, but now the drive has no room left. Tell the person to make
    /// some at once: until then nothing can be saved, and the history may not open at
    /// the next start.
    pub drive_full: bool,
}

/// Why nothing was imported. The history is as it was before.
#[derive(Debug)]
pub enum ImportError<E> {
    Cancelled,
    /// What the source of the clips returned.
    Read(E),
    Store(Error),
}

impl<E: fmt::Display> fmt::Display for ImportError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImportError::Cancelled => f.write_str("the import was cancelled"),
            ImportError::Read(e) => write!(f, "{e}"),
            ImportError::Store(e) => write!(f, "{e}"),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for ImportError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ImportError::Cancelled => None,
            ImportError::Read(e) => Some(e),
            ImportError::Store(e) => Some(e),
        }
    }
}

// Clips without a place in the list are numbered from here on, as they arrive.
const NO_PLACE_YET: i64 = 1 << 62;

impl Store {
    /// Takes over clips from somewhere else, all of them or, after an error, none.
    ///
    /// `read` hands them over one by one. It is called a second time if the search
    /// index turns out to be damaged, and then has to start from the beginning.
    /// `progress` gets the number of clips taken so far, before each clip, and cancels
    /// the import by returning false. After the last one it is called on and on with
    /// the same number, while the clips get their places in the list and in the search
    /// index. That can take longer than all before it.
    ///
    /// Each clip goes to where its own date belongs in the list. One that is there
    /// already keeps the later of its two dates, and its group, title, origin and
    /// formats. It gets a group or a title only if it has none, and is kept if either
    /// of the two was. A format that only the arriving one has, such as HTML beside
    /// the same text, is not taken over, and `skipped` does not tell. One that was
    /// deleted a short while ago comes back.
    ///
    /// Nobody else can write to the history until this returns: their calls fail
    /// after two seconds. Reading goes on as always.
    ///
    /// This does not count as a step for [`Store::undo_delete`].
    pub fn import<E>(
        &mut self,
        read: impl FnMut(&mut Clips<'_>) -> Result<(), E>,
        progress: impl FnMut(u64) -> bool,
    ) -> Result<Outcome, ImportError<E>> {
        let (read, progress) = (RefCell::new(read), RefCell::new(progress));
        let stopped = Cell::new(None);
        let mut done = self.write(|tx| {
            let mut goes_on = progress.borrow_mut();
            let mut intake = Intake {
                conn: tx,
                max_clip_bytes: self.max_clip_bytes,
                outcome: Outcome::default(),
                to_place: HashMap::new(),
            };
            let mut failed = None;
            let end = (read.borrow_mut())(&mut |clip| {
                if failed.is_none() {
                    failed = if goes_on(intake.taken()) {
                        intake.take(clip).err().map(ImportError::Store)
                    } else {
                        Some(ImportError::Cancelled)
                    };
                }
                failed.is_none()
            });
            let why = match failed.or(end.err().map(ImportError::Read)) {
                None if goes_on(intake.taken()) => {
                    if intake.place(&mut *goes_on)? {
                        return Ok(intake.outcome);
                    }
                    ImportError::Cancelled
                }
                None => ImportError::Cancelled,
                Some(ImportError::Store(e)) => return Err(e),
                Some(why) => why,
            };
            stopped.set(Some(why));
            // Any error undoes everything, and nobody gets to see this one.
            Err(io::Error::from(ErrorKind::Interrupted).into())
        });
        if done.is_ok() {
            self.merge_a_little();
        }
        // The log is as long as all that was imported. After a cancelled import it
        // still holds what the person did not want here.
        let emptied = self.empty_log();
        if let (Ok(outcome), Err(Error::Db(e))) = (&mut done, &emptied) {
            outcome.drive_full = e.sqlite_error_code() == Some(ErrorCode::DiskFull);
        }
        self.ignore(emptied);
        done.map_err(|e| stopped.take().unwrap_or(ImportError::Store(e)))
    }

    /// Writes clips to an export file, the oldest first, and returns how many. Not
    /// among them are those that are gone by now, and any with a title, group or
    /// format that such a file has no room for.
    pub fn export(&self, ids: &[ClipId], out: impl Write) -> Result<u64, Error> {
        let mut order = Vec::new();
        for id in ids {
            let seq: Option<i64> = self
                .conn
                .prepare_cached("SELECT seq FROM clips WHERE id = ?1 AND deleted_at IS NULL")?
                .query_row([id.0], |r| r.get(0))
                .optional()?;
            order.extend(seq.map(|seq| (seq, *id)));
        }
        order.sort_unstable();
        order.dedup();
        let groups = self.group_names()?;
        let mut file = Writer::new(BufWriter::new(out))?;
        let mut written = 0;
        for (_, id) in order {
            let Some(clip) = self.outgoing(id, &groups)? else {
                continue;
            };
            let entry = Entry {
                formats: clip.capture.formats,
                source_app: clip.capture.source_app,
                used_at: clip.capture.at,
                title: clip.title,
                group: clip.group,
                keep: clip.keep,
            };
            if check_entry(&entry).is_ok() {
                file.add(&entry)?;
                written += 1;
            }
        }
        file.finish()?;
        Ok(written)
    }

    // The name of every group and what it is in. A broken letter in one of them does
    // no harm, and one that is far too long is cut, but not to a length that passes.
    pub(crate) fn group_names(&self) -> Result<GroupNames, Error> {
        let mut all = self.conn.prepare(
            "SELECT id, parent, substr(CAST(name AS BLOB), 1, ?1) FROM clip_groups
             WHERE deleted_at IS NULL",
        )?;
        let groups = all.query_map([MAX_NAME_BYTES + 1], |r| {
            let name = String::from_utf8_lossy(r.get_ref(2)?.as_bytes()?).into_owned();
            let parent = r.get::<_, Option<i64>>(1)?.map(GroupId);
            Ok((GroupId(r.get(0)?), (parent, name)))
        })?;
        Ok(groups.collect::<Result<_, _>>()?)
    }

    // Pins and hotkeys belong to one history. What they say everywhere is that the
    // clip is not to be deleted. A path of more than `MAX_GROUP_LEVELS` names is not
    // the whole one.
    pub(crate) fn outgoing(
        &self,
        id: ClipId,
        groups: &GroupNames,
    ) -> Result<Option<Incoming>, Error> {
        let (Some(row), Some(details)) = (self.row(id)?, self.details(id)?) else {
            return Ok(None);
        };
        let mut path = Vec::new();
        let mut at = row.group;
        while let Some((parent, name)) = at.and_then(|id| groups.get(&id))
            && path.len() <= MAX_GROUP_LEVELS
        {
            path.push(name.clone());
            at = *parent;
        }
        path.reverse();
        Ok(Some(Incoming {
            capture: Capture {
                formats: format_set(&self.conn, id, false)?,
                source_app: row.source_app,
                at: row.used_at,
                origin: details.origin,
            },
            group: path,
            keep: row.keep || row.pin.is_some() || row.hotkey.is_some(),
            title: row.title,
            app_name: None,
        }))
    }

    /// Writes a complete copy of the history to `to`, which must be missing or an
    /// empty file. A new file gets the permissions of any other in its folder.
    /// Everybody can go on reading and writing meanwhile. The copy is encrypted
    /// with the same key as the history, and nobody can open it without a copy of
    /// the key file, which this does not write.
    ///
    /// What a person has deleted must not stay in a backup for months. So this is
    /// refused with [`Error::HoldsDeletedText`] for as long as
    /// [`Store::holds_deleted_text`] says yes. A backup of a history that
    /// [`Store::is_damaged`] can still hold pieces of deleted text, so tell the person.
    ///
    /// After an error `to` is as it was before. A full disk is `StorageFull` once
    /// the error is made an [`io::Error`]. Two backups in this program wait for each
    /// other, but two programs must not write to the same name at once.
    pub fn backup(&self, to: &Path) -> Result<(), Error> {
        // Two at once with one name would each clear away what the other has written.
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        if self.holds_deleted_text()? {
            return Err(Error::HoldsDeletedText);
        }
        let to = std::path::absolute(to)?;
        let name = to
            .to_str()
            .ok_or(io::Error::from(ErrorKind::InvalidInput))?;
        let was_there = match fs::metadata(&to) {
            Ok(file) if file.len() > 0 => {
                return Err(io::Error::from(ErrorKind::AlreadyExists).into());
            }
            Ok(_) => true,
            Err(_) => File::create_new(&to).map(|_| false)?,
        };
        let written = self.conn.execute("VACUUM INTO ?1", [name]);
        let done = written.map_err(Error::from).and_then(|_| flush(&to));
        if done.is_err() {
            // SQLite leaves this one behind when the disk is full.
            let _ = lock::remove(&with_ending(&to, "-journal"));
            let _ = if was_there {
                File::create(&to).map(drop)
            } else {
                lock::remove(&to)
            };
        }
        done
    }

    /// Whether `path` leads to the file of this history, or to one of those beside
    /// it. An import or a restore must not even open that one, see [`Store::open`].
    pub fn is_at(&self, path: &Path) -> bool {
        let Some(own) = self.conn.path().filter(|own| !own.is_empty()) else {
            return false;
        };
        let Ok(there) = identity(path) else {
            return false;
        };
        ENDINGS
            .iter()
            .any(|ending| identity(&with_ending(Path::new(own), ending)).is_ok_and(|f| f == there))
    }
}

pub(crate) type GroupNames = HashMap<GroupId, (Option<GroupId>, String)>;

#[cfg(unix)]
fn identity(path: &Path) -> io::Result<impl PartialEq + use<>> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).map(|file| (file.dev(), file.ino()))
}

// Not the same for a second hard link, but on Windows it does no harm to open and
// close the file.
#[cfg(not(unix))]
fn identity(path: &Path) -> io::Result<impl PartialEq + use<>> {
    fs::canonicalize(path)
}

fn flush(file: &Path) -> Result<(), Error> {
    match lock::settle(file) {
        // Many network drives have no way to do it.
        Err(e) if matches!(e.kind(), ErrorKind::Unsupported | ErrorKind::InvalidInput) => Ok(()),
        done => Ok(done?),
    }
}

struct Intake<'a> {
    conn: &'a Connection,
    max_clip_bytes: u64,
    outcome: Outcome,
    // The date of each clip that needs a new place in the list, and the number
    // that it has until then.
    to_place: HashMap<i64, (i64, i64)>,
}

impl Intake<'_> {
    fn taken(&self) -> u64 {
        self.outcome.added + self.outcome.merged
    }

    fn take(&mut self, clip: Result<Incoming, Skipped>) -> Result<(), Error> {
        let why = match clip {
            Err(skipped) => skipped.why,
            Ok(clip) if clip.capture.formats.is_empty() => "nothing is stored for it",
            Ok(clip) if total_size(&clip.capture.formats) > self.max_clip_bytes => {
                "it is too large"
            }
            Ok(clip) => {
                if self.put(&clip)? {
                    self.outcome.added += 1;
                } else {
                    self.outcome.merged += 1;
                }
                return Ok(());
            }
        };
        self.outcome.skipped.push(why);
        Ok(())
    }

    // Returns whether the list has one clip more now.
    fn put(&mut self, clip: &Incoming) -> rusqlite::Result<bool> {
        let (conn, c) = (self.conn, &clip.capture);
        let title = clip.title.as_deref().map(str::trim);
        let title = title.filter(|title| !title.is_empty());
        if let (Some(app), Some(name)) = (&c.source_app, &clip.app_name) {
            // What this computer calls it stays.
            conn.prepare_cached("INSERT OR IGNORE INTO apps (id, name) VALUES (?1, ?2)")?
                .execute([app, name])?;
        }
        let seq = NO_PLACE_YET + self.taken() as i64;
        let hash = c.hash();
        let found: Option<(i64, i64, i64, bool, bool, Option<i64>)> = conn
            .prepare_cached(
                "SELECT c.id, c.seq, c.used_at, c.deleted_at IS NOT NULL, c.title IS NOT NULL, g.id
                 FROM clips c LEFT JOIN clip_groups g ON g.id = c.group_id AND g.deleted_at IS NULL
                 WHERE c.hash = ?1",
            )?
            .query_row([&hash], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .optional()?;
        let group = match found {
            Some((.., Some(group))) => Some(group),
            _ => organise::group_at(conn, &clip.group)?.map(|group| group.0),
        };
        let Some((id, old, used_at, was_deleted, has_title, _)) = found else {
            conn.prepare_cached(
                "INSERT INTO clips (seq, hash, kind, preview, source_app, created_at, used_at, size,
                    keep, group_id, title, window_title, page_address)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            )?
            .execute(params![
                seq,
                hash,
                c.kind() as u8,
                c.preview(),
                c.source_app,
                c.at,
                total_size(&c.formats) as i64,
                clip.keep,
                group,
                title,
                c.origin.window_title,
                c.origin.page_address
            ])?;
            let id = conn.last_insert_rowid();
            add_formats(conn, id, &c.formats, false)?;
            self.to_place.insert(id, (c.at, seq));
            return Ok(true);
        };
        let at = c.at.max(used_at);
        let moves = was_deleted || at > used_at;
        if moves {
            unindex(conn, old)?;
        }
        conn.prepare_cached(
            "UPDATE clips SET used_at = ?2, created_at = MIN(created_at, ?3), keep = MAX(keep, ?4),
                group_id = ?5, title = COALESCE(title, ?6), deleted_at = NULL,
                seq = COALESCE(?7, seq)
             WHERE id = ?1",
        )?
        .execute(params![
            id,
            at,
            c.at,
            clip.keep,
            group,
            title,
            moves.then_some(seq)
        ])?;
        if moves {
            self.to_place.insert(id, (at, seq));
        } else if title.is_some() && !has_title && !self.to_place.contains_key(&id) {
            index_clip(conn, id)?;
        }
        Ok(was_deleted)
    }

    // Puts every clip that arrived above the first one that is not newer. All the
    // others stay in their order, whatever dates they have, and so do the deleted
    // ones: an undo gives them back to their old places. Only now can the clips that
    // arrived be searched, because the search index has each one under its place.
    // Returns false once `goes_on` does.
    fn place(&self, goes_on: &mut dyn FnMut(u64) -> bool) -> rusqlite::Result<bool> {
        if self.to_place.is_empty() {
            return Ok(true);
        }
        let mut arrived: Vec<_> = self.to_place.iter().collect();
        arrived.sort_unstable_by_key(|(_, order)| **order);
        // From the top of the list, each with the number it has if it was here.
        let mut order: Vec<(i64, Option<i64>)> = Vec::new();
        let mut all = self
            .conn
            .prepare("SELECT id, seq, used_at FROM clips ORDER BY seq DESC")?;
        let mut rows = all.query([])?;
        while let Some(row) = rows.next()? {
            let (id, seq, used_at) = (row.get(0)?, row.get(1)?, row.get(2)?);
            if self.to_place.contains_key(&id) {
                continue;
            }
            while let Some((new, _)) = arrived.pop_if(|(_, (at, _))| *at >= used_at) {
                order.push((*new, None));
            }
            order.push((id, Some(seq)));
        }
        order.extend(arrived.iter().rev().map(|(new, _)| (**new, None)));

        let on_top = order.iter().take_while(|(_, seq)| seq.is_none()).count();
        let highest = order.get(on_top).and_then(|(_, seq)| *seq).unwrap_or(0);
        let mut above = highest + on_top as i64 + 1;
        let mut moves = Vec::new();
        for (id, old) in order {
            above = old.map_or(above - 1, |old| old.min(above - 1));
            if old != Some(above) {
                moves.push((id, old, above));
            }
        }
        // Only for speed: `index_clip` takes out whatever is still at a new place, but
        // one by one between the new texts that takes a tenth longer.
        for old in moves.iter().rev().filter_map(|(_, old, _)| *old) {
            unindex(self.conn, old)?;
        }
        // From the bottom, so that every number is free by the time it is needed.
        let mut set = self
            .conn
            .prepare("UPDATE clips SET seq = ?2 WHERE id = ?1")?;
        for (id, _, seq) in moves.iter().rev() {
            if !goes_on(self.taken()) {
                return Ok(false);
            }
            set.execute([id, seq])?;
            index_clip(self.conn, *id)?;
        }
        Ok(true)
    }
}

/// Reads a backup through to its end, without changing anything, and returns how
/// many clips it holds. A log beside it is not read, because anybody can have put
/// that there. `key` is for a backup that is encrypted.
///
/// Damage in the search index does not count, because that can be made again. In a
/// backup of an older layout it can still make [`Store::open`] set the history aside
/// after a restore, when the layout is brought up to date. `recovered_from` names it
/// then, and a [`Rescue`](crate::Rescue) copies its clips.
pub fn check_backup(backup: &Path, key: Option<&DbKey>) -> Result<u64, Error> {
    let mut conn = Connection::open_with_flags(
        read_only_address(backup),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    if let Some(key) = key {
        key.apply(&conn)?;
    }
    vet(&mut conn)?;
    read_texts(&conn)?;
    count_clips(&conn)
}

// Whether a history from outside is one of ours, and whole. Damage inside the
// search index does not count, because that can be made again.
pub(crate) fn vet(conn: &mut Connection) -> Result<(), Error> {
    if !holds_only_ours(conn)? {
        return Err(Error::NotOurs);
    }
    let check = |of: &str| -> rusqlite::Result<Vec<String>> {
        // `quick_check` does not compare the other indexes with the clips, and the list
        // is read by one of them.
        let mut check = conn.prepare(&format!("PRAGMA integrity_check{of}"))?;
        check.query_map([], |r| r.get(0))?.collect()
    };
    let found = check("")?;
    if found != ["ok"] {
        let in_index = check("(clip_text)")?;
        if !found.iter().all(|what| in_index.contains(what)) {
            return Err(damage());
        }
    }
    Ok(())
}

fn damage() -> Error {
    let damage = ffi::Error::new(ffi::SQLITE_CORRUPT);
    rusqlite::Error::SqliteFailure(damage, None).into()
}

// One broken letter keeps a whole list from being shown, that of the clips or that
// of the groups. So does one text or number that has turned into raw bytes.
fn read_texts(conn: &Connection) -> Result<(), Error> {
    let lists: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name IN ('clips', 'clip_groups')")?
        .query_map([], |r| r.get(0))?
        .collect::<Result<_, _>>()?;
    for list in lists {
        let mut all = conn.prepare(&format!("SELECT * FROM {list}"))?;
        let columns = all.column_count();
        let hash = all.column_index("hash").ok();
        let mut rows = all.query([])?;
        while let Some(row) = rows.next()? {
            for column in 0..columns {
                let wrong = match row.get_ref(column)? {
                    ValueRef::Text(text) => std::str::from_utf8(text).is_err(),
                    ValueRef::Blob(_) => Some(column) != hash,
                    _ => false,
                };
                if wrong {
                    return Err(damage());
                }
            }
        }
    }
    Ok(())
}

const READY: &str = ".restore";
const READY_KEY: &str = ".restore.key";
const UNFINISHED: &str = ".restore-new";
const UNFINISHED_KEY: &str = ".restore-new.key";
// The one that counts comes first, before its key. The last two are what SQLite can
// leave beside the unfinished one.
const COPIES: [&str; 6] = [
    READY,
    READY_KEY,
    UNFINISHED,
    UNFINISHED_KEY,
    ".restore-new-wal",
    ".restore-new-shm",
];

/// What opens an encrypted backup.
pub enum Unlock<'a> {
    /// The one of the time when the backup was made.
    Password(&'a str),
    /// For a history that is opened with the login, Touch ID or Windows Hello. It has
    /// to come out of the key file of the backup, by [`login_blob`](lock::login_blob)
    /// or [`presence_blob`](lock::presence_blob) of the backup and
    /// [`unlock_with_login`](lock::unlock_with_login). Never take the key of the
    /// history that is open now. It can open an older backup as well, but that one's
    /// key file may only know a password that the person has forgotten, and then
    /// nothing opens the restored history at the next start.
    Key(&'a DbKey),
}

/// Puts a backup in the place of the history, which must be closed, also in another
/// program. The history that was there is renamed and never deleted. Returns its new
/// name, or None if there was none.
///
/// The backup is copied first, and checked like [`check_backup`] does. After an
/// error the history is still in its place, or [`Store::open`] puts one there. It can
/// also be that the old one has its new name already: look for a `<name>.kept-<ms>`
/// that was not there before, and tell the person. That goes for [`Error::StillOpen`]
/// too: a start that looked for a restore just before this one began can have made a
/// new, empty history meanwhile.
///
/// An encrypted backup needs its key file beside it. What opens the backup opens the
/// history from then on, so tell the person which password counts. A key file in
/// which the password is damaged is [`LockError::KeyFileDamaged`], also with a key.
/// [`change_password`](lock::change_password) mends it.
///
/// Whoever opens the history before this returns gets [`LockError::InUse`], and so
/// does this if another restore is running or the encryption is changing. An
/// encrypted history that is open already is not always noticed.
///
/// If the history was waiting for the rest of a damaged one, the restored one is
/// waiting for it as well, and [`Store::open`] still says `recovered_from`. Only if the
/// history is encrypted with another key than the backup can nobody tell here. So
/// keep the `recovered_from` of before, and if it is not named any more, open the
/// [`Rescue`](crate::Rescue) from it again.
pub fn restore(
    backup: &Path,
    unlock: Option<Unlock<'_>>,
    history: &Path,
) -> Result<Option<PathBuf>, Error> {
    // Until the end, because whoever opens the history would take the copies for left
    // over.
    let _alone = lock::alone(history)?;
    finish(history)?;
    // Before anything else opens the file, see `Store::open`.
    if is_open(history) {
        return Err(Error::StillOpen);
    }
    let present = lock::clean_up_alone(history)?;
    let beside = |ending| fs::metadata(with_ending(backup, ending)).is_ok_and(|f| f.len() > 0);
    if beside("-wal") || beside("-journal") {
        return Err(Error::NotClosed);
    }
    let unlock = match (lock::is_encrypted(backup)?, unlock) {
        (true, None) => return Err(Error::NeedsPassword),
        (true, unlock) => unlock,
        (false, _) if present != Found::Plain => return Err(Error::NotEncrypted),
        (false, _) => None,
    };
    fetch(backup, unlock, history)
        .and_then(|()| swap_in(history))
        .inspect_err(|_| {
            // Without a history the next `Store::open` has to use the copy.
            if history.exists() || !with_ending(history, READY).exists() {
                forget_copies(history);
            }
        })
}

// Moves the history out of the way and the copy that is ready in.
fn swap_in(history: &Path) -> Result<Option<PathBuf>, Error> {
    // Somebody can have looked for the copies just before the first one was there.
    if is_open(history) {
        return Err(Error::StillOpen);
    }
    let kept = match Store::set_aside(history) {
        Err(Error::Io(e)) if e.kind() == ErrorKind::NotFound => None,
        kept => Some(kept?),
    };
    if history.try_exists()? {
        return Err(Error::StillOpen);
    }
    finish(history).inspect_err(|_| {
        if let Some(kept) = &kept {
            let _ = lock::remove(&with_ending(history, ".key"));
            let _ = move_history(kept, history, &ENDINGS);
        }
    })?;
    // Without the history itself it is only what was left of an earlier one.
    Ok(kept.filter(|kept| kept.exists()))
}

fn is_open(history: &Path) -> bool {
    // SQLite deletes a log beside an empty file, and that log can hold the only clips.
    // Nobody has such a history open: its first page is written before its log.
    if fs::metadata(history).is_ok_and(|file| file.len() == 0)
        && with_ending(history, "-wal").exists()
    {
        return false;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let look = || {
        let conn = Connection::open_with_flags(history, flags)?;
        conn.busy_timeout(Duration::ZERO)?;
        // With a log in use, this mode locks out everybody who has the file open,
        // also if they do nothing at the moment.
        conn.execute_batch("PRAGMA locking_mode = EXCLUSIVE; SELECT count(*) FROM sqlite_schema")
    };
    look().is_err_and(|e| store::is_locked(&e))
}

// Brings a copy that is ready for `finish`.
fn fetch(backup: &Path, unlock: Option<Unlock<'_>>, history: &Path) -> Result<(), Error> {
    let [new, new_key] = [UNFINISHED, UNFINISHED_KEY].map(|ending| with_ending(history, ending));
    let key = match unlock {
        None => None,
        Some(unlock) => {
            match copy(&with_ending(backup, ".key"), &new_key) {
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    return Err(LockError::KeyFileMissing.into());
                }
                copied => copied?,
            }
            Some(match unlock {
                Unlock::Password(password) => lock::unlock(&new, password)?,
                Unlock::Key(key) => {
                    lock::check_key_file(&new)?;
                    lock::unlock_with_login(&new, key.bytes())?
                }
            })
        }
    };
    copy(backup, &new)?;
    check_backup(&new, key.as_ref())?;
    if let Some(damaged) = still_to_rescue(history, key.as_ref())? {
        note(&new, key.as_ref(), &damaged)?;
    }
    if key.is_some() {
        rename(&new_key, &with_ending(history, READY_KEY))?;
    }
    rename(&new, &with_ending(history, READY))?;
    lock::settle_folder(history);
    Ok(())
}

// The history whose clips `Store::open` would say are still to come into the present
// one.
fn still_to_rescue(history: &Path, key: Option<&DbKey>) -> Result<Option<PathBuf>, Error> {
    let there = match fs::metadata(history) {
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        file => file?.len() > 0,
    };
    let from = if there {
        let noted = || {
            let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
            let conn = Connection::open_with_flags(history, flags)?;
            if let Some(key) = key
                && lock::is_encrypted(history)?
            {
                key.apply(&conn)?;
            }
            Ok::<_, Error>(recovered(&conn)?)
        };
        let noted = match noted() {
            // Damage must not stop the restore that is there to mend it. Any other error
            // can pass, and without the note nobody would name the damaged history again.
            Err(Error::Db(e) | Error::Lock(LockError::Db(e))) if is_broken(&e) => None,
            Err(Error::Lock(LockError::Damaged | LockError::KeyDoesNotFit)) => None,
            noted => noted?,
        };
        noted.map(|name| history.with_file_name(name))
    } else {
        last_aside(history, |_| true)?
            .filter(|last| !last.on_request)
            .map(|last| last.path)
    };
    Ok(match from {
        Some(from) if from.try_exists()? => Some(from),
        _ => None,
    })
}

// Also without the table of the notes, or with a note of the wrong kind.
fn is_broken(e: &rusqlite::Error) -> bool {
    store::is_damage(e) || matches!(e.sqlite_error_code(), None | Some(ErrorCode::Unknown))
}

fn note(copy: &Path, key: Option<&DbKey>, damaged: &Path) -> Result<(), Error> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(copy, flags)?;
    if let Some(key) = key {
        key.apply(&conn)?;
    }
    // Without a file beside the copy, which would be left out when it is renamed.
    // After a crash in here the copy is not used.
    conn.pragma_update(None, "journal_mode", "MEMORY")?;
    set_recovered(&conn, Some(damaged))?;
    Ok(conn.close().map_err(|(_, e)| e)?)
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    let mut from = File::open(from)?;
    let mut to = lock::create(to)?;
    io::copy(&mut from, &mut to)?;
    to.sync_all()
}

// Finishes a restore that has already moved the history out of the way, and
// forgets one that has not. Has to come before anything else opens the history.
pub(crate) fn finish_restore(history: &Path) -> Result<(), LockError> {
    for ending in COPIES {
        if with_ending(history, ending).try_exists()? {
            // Or it is still running.
            let _alone = lock::alone(history)?;
            return Ok(finish(history)?);
        }
    }
    Ok(())
}

// Only while `lock::alone` holds.
pub(crate) fn finish(history: &Path) -> io::Result<()> {
    let [ready, key] = [READY, READY_KEY].map(|ending| with_ending(history, ending));
    if ready.try_exists()? && !history.try_exists()? {
        keep_leftovers(history)?;
        // A copy, because this can end before the history itself is in its place.
        if key.try_exists()? {
            copy(&key, &with_ending(history, ".key"))?;
        }
        rename(&ready, history)?;
        lock::settle_folder(history);
    }
    forget_copies(history);
    Ok(())
}

fn forget_copies(history: &Path) {
    for ending in COPIES {
        let _ = lock::remove(&with_ending(history, ending));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CleanUp, Format, Origin, Query};
    use std::thread;

    fn incoming(text: String, at: i64) -> Incoming {
        Incoming {
            capture: Capture {
                formats: vec![Format {
                    name: "text/plain".into(),
                    data: text.into_bytes(),
                }],
                source_app: None,
                at,
                origin: Origin::default(),
            },
            group: vec!["from a file".into()],
            keep: false,
            title: None,
            app_name: None,
        }
    }

    fn import(store: &mut Store, clips: &[Incoming]) -> Result<Outcome, ImportError<io::Error>> {
        let read = |each: &mut Clips<'_>| {
            clips.iter().all(|clip| each(Ok(clip.clone())));
            Ok(())
        };
        store.import(read, |_| true)
    }

    fn open(path: &Path) -> Store {
        Store::open(path).unwrap().store
    }

    fn list(store: &Store) -> Vec<String> {
        let rows = store.recent(1000, None).unwrap();
        rows.into_iter().map(|row| row.preview).collect()
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            // This one stays for ever, see `lock::alone`.
            .filter(|name| !name.ends_with(".lock"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_full_disk_during_an_import_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir.path().join("clips.db"));
        import(&mut store, &[incoming("here".into(), 1)]).unwrap();
        let clips: Vec<Incoming> = (0..200)
            .map(|i| incoming(format!("clip {i} {}", "x".repeat(5000)), i))
            .collect();
        store
            .conn
            .execute_batch("PRAGMA max_page_count = 100")
            .unwrap();
        let Err(ImportError::Store(full)) = import(&mut store, &clips) else {
            panic!("a megabyte fitted into 400 KB")
        };
        assert_eq!(io::Error::from(full).kind(), ErrorKind::StorageFull);
        assert_eq!(list(&store), ["here"]);
        store
            .conn
            .execute_batch("PRAGMA max_page_count = 100000")
            .unwrap();
        assert_eq!(import(&mut store, &clips).unwrap().added, 200);
    }

    #[test]
    fn a_damaged_search_index_does_not_stop_an_import() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = open(&path);
        import(&mut store, &[incoming("the first".into(), 1)]).unwrap();
        drop(store);
        let side = Connection::open(&path).unwrap();
        side.execute_batch("UPDATE clip_text_data SET block = zeroblob(50) WHERE id = 10")
            .unwrap();
        drop(side);

        let mut store = open(&path);
        let mut clips: Vec<Incoming> = (0..50).map(|i| incoming(format!("no {i}"), i)).collect();
        clips.push(incoming("the first".into(), 0));
        let mut reads = 0;
        let outcome = store.import(
            |each| {
                reads += 1;
                clips.iter().all(|clip| each(Ok(clip.clone())));
                Ok::<(), io::Error>(())
            },
            |_| true,
        );
        let outcome = outcome.unwrap();
        assert_eq!((outcome.added, outcome.merged, reads), (50, 1, 2));
        assert_eq!(list(&store).len(), 51);
        // Nobody can tell what is still in the old index.
        let to = dir.path().join("backup.db");
        assert!(matches!(store.backup(&to), Err(Error::HoldsDeletedText)));
        while store.compact(1000).unwrap() == CleanUp::More {}
        store.backup(&to).unwrap();
        assert_eq!(check_backup(&to, None).unwrap(), 51);
        for store in [store, open(&to)] {
            let query = Query::parse("no 17", 0, 0).unwrap();
            assert_eq!(store.search(&query, 10).unwrap().len(), 1);
        }
    }

    #[test]
    fn only_damage_outside_the_search_index_makes_a_backup_useless() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir.path().join("clips.db"));
        let clips: Vec<Incoming> = (0..500).map(|i| incoming(format!("no {i}"), i)).collect();
        import(&mut store, &clips).unwrap();
        for (table, damage, usable) in [
            ("leaf", "UPDATE clip_text_data SET block = zeroblob(50) WHERE id > 100", true),
            ("list", "UPDATE clip_text_data SET block = zeroblob(50) WHERE id = 10", true),
            // Two tables in the same pages.
            (
                "shared",
                "PRAGMA writable_schema = ON;
                 UPDATE sqlite_schema SET rootpage =
                    (SELECT rootpage FROM sqlite_schema WHERE name = 'formats') WHERE name = 'buffers'",
                false,
            ),
        ] {
            let to = dir.path().join(table);
            store.backup(&to).unwrap();
            let side = Connection::open(&to).unwrap();
            side.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_DEFENSIVE, false)
                .unwrap();
            side.execute_batch(damage).unwrap();
            drop(side);
            let checked = check_backup(&to, None);
            assert_eq!(checked.is_ok_and(|clips| clips == 500), usable, "{table}");
        }
    }

    #[test]
    fn a_backup_that_fails_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = open(&dir.path().join("clips.db"));
        let clips: Vec<Incoming> = (0..500).map(|i| incoming(format!("no {i}"), i)).collect();
        import(&mut store, &clips).unwrap();
        let empty = dir.path().join("empty.db");
        fs::write(&empty, "").unwrap();
        let before = files(dir.path());

        let mut looks = 0;
        let stop = move || {
            looks += 1;
            looks > 20
        };
        store.conn.progress_handler(100, Some(stop)).unwrap();
        for to in [&empty, &dir.path().join("new.db")] {
            assert!(matches!(store.backup(to), Err(Error::Db(_))));
            assert_eq!(files(dir.path()), before);
            assert_eq!(fs::metadata(&empty).unwrap().len(), 0);
        }
        store
            .conn
            .progress_handler(0, None::<fn() -> bool>)
            .unwrap();
        store.backup(&empty).unwrap();
    }

    // An open history that is encrypted, as far as there is one yet.
    fn open_encrypted(path: &Path, key: &DbKey) -> Store {
        let conn = Connection::open(path).unwrap();
        key.apply(&conn).unwrap();
        Store::setup(conn, None).unwrap().store
    }

    #[test]
    fn an_encrypted_history_is_backed_up_and_restored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        drop(open(&path));
        let key = lock::encrypt(&path, "secret").unwrap();
        let mut store = open_encrypted(&path, &key);
        import(&mut store, &[incoming("MARKERWORD".into(), 1)]).unwrap();
        let to = dir.path().join("backup.db");
        store.backup(&to).unwrap();
        fs::copy(with_ending(&path, ".key"), with_ending(&to, ".key")).unwrap();
        import(&mut store, &[incoming("later".into(), 2)]).unwrap();
        drop(store);
        for name in files(dir.path()) {
            let bytes = fs::read(dir.path().join(&name)).unwrap();
            assert!(!bytes.windows(10).any(|w| w == b"MARKERWORD"), "{name}");
        }
        assert_eq!(check_backup(&to, Some(&key)).unwrap(), 1);

        let unlock = Unlock::Password("secret");
        let kept = restore(&to, Some(unlock), &path).unwrap().unwrap();
        let key = lock::unlock(&path, "secret").unwrap();
        assert_eq!(list(&open_encrypted(&path, &key)), ["MARKERWORD"]);
        assert_eq!(list(&open_encrypted(&kept, &key)), ["later", "MARKERWORD"]);
    }

    #[cfg(feature = "ditto")]
    #[test]
    fn an_encrypted_history_in_use_is_read_with_its_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        drop(open(&path));
        let key = lock::encrypt(&path, "secret").unwrap();
        let mut store = open_encrypted(&path, &key);
        import(&mut store, &[incoming("copied".into(), 1)]).unwrap();
        store
            .add(&incoming("in the log".into(), 2).capture)
            .unwrap();
        assert!(fs::metadata(with_ending(&path, "-wal")).unwrap().len() > 0);
        let other = Store::in_memory().unwrap();
        let db = crate::merge::open(&path, Some("secret"), &other).unwrap();
        assert_eq!(db.len(), 2);
    }

    #[test]
    fn a_restore_does_not_end_the_rescue_of_an_encrypted_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        drop(open(&path));
        let key = lock::encrypt(&path, "secret").unwrap();
        let to = dir.path().join("backup.db");
        open_encrypted(&path, &key).backup(&to).unwrap();
        fs::copy(with_ending(&path, ".key"), with_ending(&to, ".key")).unwrap();
        let damaged = with_ending(&path, ".damaged-1");
        fs::write(&damaged, "").unwrap();
        set_recovered(&open_encrypted(&path, &key).conn, Some(&damaged)).unwrap();
        restore(&to, Some(Unlock::Key(&key)), &path).unwrap();
        let noted = recovered(&open_encrypted(&path, &key).conn).unwrap();
        assert_eq!(noted.as_deref(), Some("clips.db.damaged-1"));
    }

    // The history "present", and a copy of the history "past" that is ready to
    // take its place.
    fn ready(dir: &Path) -> PathBuf {
        let path = dir.join("clips.db");
        for (name, clip) in [("", "present"), (READY, "past")] {
            let mut store = open(&with_ending(&path, name));
            import(&mut store, &[incoming(clip.into(), 1)]).unwrap();
        }
        fs::write(with_ending(&path, READY_KEY), "past key").unwrap();
        fs::write(with_ending(&path, ".key"), "present key").unwrap();
        path
    }

    #[test]
    fn a_restore_that_ends_early_is_finished_or_forgotten() {
        let names = ["clips.db", "clips.db.key"];
        let key = |path: &Path| fs::read_to_string(with_ending(path, ".key")).unwrap();

        // The history was still in its place.
        let dir = tempfile::tempdir().unwrap();
        let path = ready(dir.path());
        assert_eq!(list(&open(&path)), ["present"]);
        assert_eq!(files(dir.path()), names);
        assert_eq!(key(&path), "present key");

        // It was not any more, with or without the new key file there.
        for half_done in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = ready(dir.path());
            let kept = Store::set_aside(&path).unwrap();
            if half_done {
                fs::write(with_ending(&path, ".key"), "past k").unwrap();
            }
            assert_eq!(list(&open(&path)), ["past"]);
            assert_eq!(key(&path), "past key");
            assert_eq!(list(&open(&kept)), ["present"]);
            assert_eq!(key(&kept), "present key");
            assert!(
                !files(dir.path())
                    .iter()
                    .any(|name| name.contains("restore"))
            );
        }

        // Nothing was ready yet, and there never was a history.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        fs::write(with_ending(&path, UNFINISHED), "half a history").unwrap();
        assert!(list(&open(&path)).is_empty());
        assert_eq!(files(dir.path()), names[..1]);
    }

    #[test]
    fn nobody_can_open_a_history_while_a_backup_takes_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = ready(dir.path());
        let to = dir.path().join("backup.db");
        let mut store = open(&to);
        import(&mut store, &[incoming("another".into(), 1)]).unwrap();
        drop(store);
        let restoring = lock::alone(&path).unwrap();
        for step in ["ready", "set aside"] {
            if step == "set aside" {
                Store::set_aside(&path).unwrap();
            }
            let before = files(dir.path());
            for refused in [
                Store::open(&path).map(drop),
                restore(&to, None, &path).map(drop),
                lock::clean_up(&path).map(drop).map_err(Error::from),
            ] {
                assert!(
                    matches!(&refused, Err(e @ Error::Lock(LockError::InUse)) if e.may_pass()),
                    "{step}: {refused:?}"
                );
            }
            assert_eq!(files(dir.path()), before, "{step}");
        }
        drop(restoring);
        assert_eq!(list(&open(&path)), ["past"]);
    }

    #[test]
    fn a_history_that_was_opened_during_the_copy_stays() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut present = open(&path);
        import(&mut present, &[incoming("present".into(), 1)]).unwrap();
        drop(open(&with_ending(&path, READY)));
        assert!(matches!(swap_in(&path), Err(Error::StillOpen)));
        assert_eq!(list(&present), ["present"]);
        assert!(!files(dir.path()).iter().any(|name| name.contains("kept")));
    }

    #[test]
    fn a_restore_loses_nothing_to_those_who_open_the_history_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        for (file, clip) in [("clips.db", "present"), ("backup.db", "past")] {
            import(
                &mut open(&dir.path().join(file)),
                &[incoming(clip.into(), 1)],
            )
            .unwrap();
        }
        let to = dir.path().join("backup.db");
        let is_told_to_wait = |e: &Error| match e {
            Error::StillOpen | Error::Lock(LockError::InUse) => true,
            Error::Db(e) => store::is_locked(e),
            _ => false,
        };
        let mut restored = 0;
        for round in 0..200 {
            let done = thread::scope(|s| {
                let others = [0, 1].map(|n| {
                    let (path, is_told_to_wait) = (&path, &is_told_to_wait);
                    s.spawn(move || {
                        for _ in 0..3 {
                            thread::sleep(Duration::from_micros((round * 37 + n * 613) % 4000));
                            match Store::open(path) {
                                Ok(opened) => assert_eq!(list(&opened.store).len(), 1),
                                Err(e) => assert!(is_told_to_wait(&e), "{e:?}"),
                            }
                        }
                    })
                });
                let done = restore(&to, None, &path);
                for other in others {
                    other.join().unwrap();
                }
                done
            });
            let now = list(&open(&path));
            match done {
                Ok(kept) => {
                    restored += 1;
                    assert_eq!(now, ["past"]);
                    let kept = kept.unwrap();
                    assert_eq!(list(&open(&kept)).len(), 1);
                    Store::delete_set_aside(&kept).unwrap();
                }
                Err(e) => assert!(is_told_to_wait(&e), "{e:?}"),
            }
        }
        assert!(restored > 0);
        assert_eq!(files(dir.path()), ["backup.db", "clips.db"]);
    }

    #[test]
    fn the_history_comes_back_if_the_backup_cannot_take_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let path = ready(dir.path());
        // No key file can be read from a folder.
        fs::remove_file(with_ending(&path, READY_KEY)).unwrap();
        fs::create_dir(with_ending(&path, READY_KEY)).unwrap();
        assert!(swap_in(&path).is_err());
        assert_eq!(list(&open(&path)), ["present"]);
        let key = fs::read_to_string(with_ending(&path, ".key")).unwrap();
        assert_eq!(key, "present key");
        assert!(!files(dir.path()).iter().any(|name| name.contains("kept")));
    }
}
