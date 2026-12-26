use crate::before_update;
use crate::expire::Picked;
use crate::limit::retry;
use crate::lock::{LockError, delete_readable_copies};
use crate::search::{HEAD_BYTES, StopAt, one_i, read_head, searched_texts};
use crate::seen::one_space;
use crate::{Capture, ClipId, Format, GroupId, HotkeyTarget, Kind, Origin, Pin, QueryError};
use rusqlite::config::DbConfig;
use rusqlite::{
    Connection, ErrorCode, MAIN_DB, OpenFlags, OptionalExtension, ToSql, Transaction,
    TransactionBehavior, ffi, params,
};
use std::cell::Cell;
use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// How much of a clip's text can be found, by the index and by the scans in
// search.rs alike. The formats_long index in the schema repeats the number.
pub(crate) const INDEXED_TEXT_BYTES: usize = 256 * 1024;
const INDEXED_FORMATS: [&str; 2] = ["text/plain", "text/uri-list"];
const DEFAULT_MAX_CLIP_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const WAL_LIMIT_BYTES: i64 = 4 * 1024 * 1024;
// Set while deleted text can be in the search index, to the number of clips that
// were deleted since the last clean-up of the index was done.
const SCRUB_KEY: &str = "scrub";
// Set while something that was replaced or deleted can be on free pages or in the
// log. Counts up, so that a clean-up sees what has come since it began.
const REPLACED_KEY: &str = "replaced";
// How many texts were taken out of the search index since the last merge of all
// of it began, mostly of clips that moved. Their marks slow every search down.
const MARKS_KEY: &str = "marks";
// Where a search index that is made again is on its way back. It is out of use
// while it is being emptied. While it is being filled it is used, and this is
// the lowest `seq` that is back in it, or INDEX_FILLED once all are.
const REINDEX_KEY: &str = "reindex";
// Found damaged, or hardly any of the clips in it are left.
const INDEX_DAMAGED: i64 = i64::MAX;
// Damaged again before the clean-up was done. One rebuild has to do, or the
// clean-up might never end, so it is emptied and then out of use for good.
const INDEX_DAMAGED_AGAIN: i64 = i64::MAX - 1;
const INDEX_GIVEN_UP: i64 = i64::MAX - 2;
// No clip has this `seq`. A rescued one can have any other below zero.
const INDEX_FILLED: i64 = i64::MIN;
// The value of SCRUB_KEY for which the whole index was last rewritten.
const REWRITTEN_KEY: &str = "rewritten";
// Set when the index was filled again without clips that could not be read.
const GAPS_KEY: &str = "gaps";
// Set for good when damage keeps `compact` from doing all of its work, or a clip
// from being saved, changed or removed.
const DAMAGED_KEY: &str = "damaged";
// The file name of the history that `Rescue` still has to copy from.
const RECOVERED_KEY: &str = "recovered";
const FREE_PAGES_PER_DELETE: u32 = 256;
const LARGE_CLIP_BYTES: i64 = 1024 * 1024;
// How long a step that goes clip by clip holds the write lock before it stops.
pub(crate) const STEP_TIME: Duration = Duration::from_millis(5);
// Whichever commit takes the log past its limit copies it into the database, and
// waits for the drive. `copy_log` does that on another connection, so for `add`
// the limit only keeps the log from growing without end: 16 MB. It is lower
// during a step in the background.
const LOG_PAGES: u32 = 4096;
const LOG_PAGES_IN_STEPS: u32 = 256;
const LOCK_POLL: Duration = Duration::from_millis(2);
const LOCK_POLLS: i32 = 1000;
// Index pages one step of `compact` writes. A step can go over, because FTS5
// only stops between two trigrams.
const MERGE_PAGES: i32 = 8;
// FTS5's own default. With less, every clip is written again more often.
const FEWEST_TO_MERGE: i32 = 4;
const EMPTIED_PER_STEP: u32 = 64;
// FTS5 counts only the pages that a merge writes and not those it reads, so
// with hardly any clips left in it one merge could go through the whole index.
// With more clips deleted than this for each one left, it is made again.
const DELETED_PER_CLIP: i64 = 16;
// Text that is read for one step of filling the index again. A step makes one
// segment, and the larger they are, and the more are merged at once, the less often
// a clip is written again. With smaller numbers it took twice as long.
const REFILL_BYTES: usize = 128 * 1024;
const REFILL_MERGE_PAGES: i32 = 64;
// FTS5 would merge 16 of them within one commit.
const REFILL_FEWEST_TO_MERGE: i32 = 12;
// With this many marks, and at least one for so many clips, all of the index is
// merged when the app is idle.
const MARKS_TO_MERGE: i64 = 500;
const CLIPS_PER_MARK: i64 = 20;
const MERGE_PAGES_PER_ADD: i32 = 32;
// `compact` does most of it then, so an `add` need not take as long.
const MERGE_PAGES_PER_ADD_IN_CLEAN_UP: i32 = 16;
// In an FTS5 data table the rowids from here on hold the marks of deleted rows.
// This is part of its file format: segment ids from 1 << 16 up, shifted by 37.
const FIRST_TOMBSTONE_ROWID: i64 = 1 << 53;

// One entry per schema version. Databases made with version 1 are in use, so an
// entry is never edited; changes go in a new one.
//
// Since version 3 the rowid of a clip in clip_text is its `seq`, so that the index
// gives its hits in the order of the list. Whatever changes a `seq` has to call
// `unindex` for the old one and `index_clip` afterwards, in the same transaction.
pub(crate) const MIGRATIONS: &[&str] = &[
    "CREATE TABLE clips (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        seq INTEGER NOT NULL,
        hash BLOB NOT NULL,
        kind INTEGER NOT NULL,
        preview TEXT NOT NULL,
        source_app TEXT,
        created_at INTEGER NOT NULL,
        used_at INTEGER NOT NULL,
        size INTEGER NOT NULL,
        keep INTEGER NOT NULL DEFAULT 0
    );
    CREATE UNIQUE INDEX clips_hash ON clips(hash);
    CREATE UNIQUE INDEX clips_seq ON clips(seq);
    CREATE TABLE formats (
        id INTEGER PRIMARY KEY,
        clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
        name TEXT NOT NULL,
        data BLOB NOT NULL
    );
    CREATE UNIQUE INDEX formats_clip ON formats(clip_id, name);
    CREATE INDEX formats_long ON formats(clip_id)
        WHERE length(data) > 262144 AND name IN ('text/plain', 'text/uri-list');
    CREATE TABLE meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL) WITHOUT ROWID;
    CREATE VIRTUAL TABLE clip_text USING fts5(
        text, content='', contentless_delete=1, tokenize='trigram'
    );",
    "CREATE TABLE clip_groups (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        parent INTEGER REFERENCES clip_groups(id),
        name TEXT NOT NULL,
        hotkey TEXT,
        deleted_at INTEGER
    );
    CREATE INDEX clip_groups_parent ON clip_groups(parent, name);
    ALTER TABLE clips ADD COLUMN deleted_at INTEGER;
    ALTER TABLE clips ADD COLUMN group_id INTEGER REFERENCES clip_groups(id) ON DELETE SET NULL;
    ALTER TABLE clips ADD COLUMN pin INTEGER;
    ALTER TABLE clips ADD COLUMN pin_order INTEGER;
    ALTER TABLE clips ADD COLUMN expires_at INTEGER;
    ALTER TABLE clips ADD COLUMN wipe_after_paste INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE clips ADD COLUMN template INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE clips ADD COLUMN hotkey TEXT;
    ALTER TABLE clips ADD COLUMN title TEXT;
    ALTER TABLE clips ADD COLUMN window_title TEXT;
    ALTER TABLE clips ADD COLUMN page_address TEXT;
    ALTER TABLE clips ADD COLUMN received_from TEXT;
    DROP INDEX clips_seq;
    CREATE UNIQUE INDEX clips_seq ON clips(seq) WHERE deleted_at IS NULL;
    CREATE INDEX clips_kept ON clips(seq)
        WHERE deleted_at IS NULL AND (keep = 1 OR pin IS NOT NULL);
    CREATE INDEX clips_deleted ON clips(deleted_at) WHERE deleted_at IS NOT NULL;
    CREATE INDEX clips_deleted_seq ON clips(seq) WHERE deleted_at IS NOT NULL;
    CREATE INDEX clips_group ON clips(group_id, deleted_at) WHERE group_id IS NOT NULL;
    CREATE INDEX clips_expires ON clips(expires_at) WHERE expires_at IS NOT NULL;
    CREATE UNIQUE INDEX clips_hotkey ON clips(hotkey) WHERE hotkey IS NOT NULL;
    CREATE INDEX clips_pin ON clips(pin, pin_order) WHERE pin IS NOT NULL;
    ALTER TABLE formats ADD COLUMN original INTEGER NOT NULL DEFAULT 0;
    DROP INDEX formats_clip;
    CREATE UNIQUE INDEX formats_clip ON formats(clip_id, original, name);
    DROP INDEX IF EXISTS formats_long;
    CREATE INDEX formats_long ON formats(clip_id)
        WHERE length(data) > 262144 AND original = 0 AND name IN ('text/plain', 'text/uri-list');
    CREATE TABLE buffers (
        id INTEGER PRIMARY KEY,
        slot INTEGER NOT NULL,
        name TEXT NOT NULL,
        data BLOB NOT NULL
    );
    CREATE UNIQUE INDEX buffers_slot ON buffers(slot, name);
    INSERT INTO clip_text (clip_text, rank) VALUES ('automerge', 0);",
    // The clips stay as they are. The numbers are INDEX_DAMAGED, with which
    // `compact` makes the index again in small steps, and INDEX_GIVEN_UP.
    "CREATE INDEX clips_used ON clips(used_at, seq) WHERE deleted_at IS NULL;
    CREATE TABLE apps (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL
    ) WITHOUT ROWID;
    INSERT INTO meta (key, value)
        SELECT 'reindex', 9223372036854775807 WHERE EXISTS (SELECT 1 FROM clips)
        ON CONFLICT (key) DO UPDATE SET value = excluded.value
        WHERE value < 9223372036854775805;
    INSERT INTO meta (key, value)
        SELECT 'scrub', 1 WHERE EXISTS (SELECT 1 FROM clips)
        ON CONFLICT (key) DO UPDATE SET value = value + 1;",
];

const PLAIN_START: &[u8] = b"SQLite format 3\0";
// The milliseconds since 1970 have so many digits since the year 2001. In a name an
// earlier time gets zeros in front.
const TIME_DIGITS: usize = 13;
// The files of one history, in the order in which they are renamed.
pub(crate) const ENDINGS: [&str; 5] = ["", "-wal", "-shm", ".key", "-journal"];

#[derive(Debug)]
pub enum Error {
    Db(rusqlite::Error),
    Io(std::io::Error),
    Query(QueryError),
    NewerSchema {
        found: i64,
        supported: i64,
    },
    /// The clip or group is gone, or never was.
    Missing,
    EmptyName,
    /// A group would have ended up inside itself.
    GroupLoop,
    HotkeyTaken(HotkeyTarget),
    /// The new content is over the size limit for a clip.
    TooLarge,
    NoSuchBuffer(u8),
    /// A clip cannot be edited down to nothing.
    EmptyText,
    /// The file does not start like a plain SQLite file. Nothing was changed.
    NotPlain,
    /// No history that was set aside has a name like that. Nothing was deleted.
    NotSetAside,
    /// The other history is encrypted, and no password was given.
    NeedsPassword,
    Lock(LockError),
    /// The file holds something that Hoardling does not put into a history.
    NotOurs,
    /// The history is encrypted and the backup is not.
    NotEncrypted,
    /// The history that was meant to be closed is still open, or the one to read
    /// from is the open one itself.
    StillOpen,
    /// The newest clips of a history are still in a log beside its file.
    NotClosed,
    /// A backup would hold deleted clips, see [`Store::holds_deleted_text`].
    HoldsDeletedText,
    /// An update has to change the layout of the file, and the copy that is made
    /// before that failed, for example on a full disk. Nothing was changed, so an
    /// older Hoardling still opens the history, and this one tries again.
    NotCopied(std::io::Error),
}

impl Error {
    /// Whether a later try can work, because another program had the file locked or open for
    /// itself. A disk that fails looks the same for a while.
    pub fn may_pass(&self) -> bool {
        use ErrorCode::{CannotOpen, DatabaseBusy, ReadOnly, SystemIoFailure};
        match self {
            // `open` looks at the file itself before SQLite does. While a restore or a
            // change of the encryption is running, it does nothing.
            Error::Io(_) | Error::Lock(LockError::InUse | LockError::Io(_)) => true,
            Error::Db(e) => matches!(
                e.sqlite_error_code(),
                Some(CannotOpen | DatabaseBusy | ReadOnly | SystemIoFailure)
            ),
            _ => false,
        }
    }

    /// Whether another program is writing to the file. Unlike the rest of `may_pass` that never
    /// lasts for long.
    pub fn is_locked(&self) -> bool {
        matches!(self, Error::Db(e) if is_locked(e))
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Db(e) => write!(f, "database error: {e}"),
            Error::Io(e) => write!(f, "file error: {e}"),
            Error::Query(e) => write!(f, "{e}"),
            Error::NewerSchema { found, supported } => write!(
                f,
                "the history was written by a newer Hoardling (schema {found}, this one reads {supported})"
            ),
            Error::Missing => write!(f, "that clip or group is not there any more"),
            Error::EmptyName => write!(f, "a group needs a name"),
            Error::GroupLoop => write!(f, "a group cannot be moved into itself"),
            Error::HotkeyTaken(_) => write!(f, "another clip or group has that hotkey"),
            Error::TooLarge => write!(f, "the clip would be too large"),
            Error::NoSuchBuffer(slot) => write!(f, "there is no copy buffer {slot}"),
            Error::EmptyText => write!(f, "a clip needs some text"),
            Error::NotPlain => f.write_str(
                "the history is encrypted or was changed by something else, and was left alone",
            ),
            Error::NotSetAside => write!(f, "that is not a history that was set aside"),
            Error::NeedsPassword => write!(f, "that history needs its password"),
            Error::Lock(e) => write!(f, "{e}"),
            Error::NotOurs => write!(f, "the file holds something that is not from Hoardling"),
            Error::NotEncrypted => write!(f, "the history is encrypted and the backup is not"),
            Error::StillOpen => write!(f, "that history is still open"),
            Error::NotClosed => write!(f, "the newest clips are still in a log beside that file"),
            Error::HoldsDeletedText => {
                write!(
                    f,
                    "deleted clips have not been cleared out of the history yet"
                )
            }
            Error::NotCopied(e) => write!(
                f,
                "the history was not updated, because the copy that is made before that failed: {e}"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Db(e) => Some(e),
            Error::Io(e) | Error::NotCopied(e) => Some(e),
            Error::Query(e) => Some(e),
            Error::Lock(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Db(e)
    }
}

impl From<QueryError> for Error {
    fn from(e: QueryError) -> Self {
        Error::Query(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<LockError> for Error {
    fn from(e: LockError) -> Self {
        Error::Lock(e)
    }
}

/// A full disk is `StorageFull`, whoever has noticed it.
impl From<Error> for std::io::Error {
    fn from(e: Error) -> Self {
        match e {
            Error::Io(e) => e,
            Error::Db(e) if e.sqlite_error_code() == Some(ErrorCode::DiskFull) => {
                Self::new(ErrorKind::StorageFull, e)
            }
            e => Self::other(e),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: ClipId,
    pub seq: i64,
    pub kind: Kind,
    pub preview: String,
    pub source_app: Option<String>,
    pub used_at: i64,
    pub size: u64,
    pub keep: bool,
    pub group: Option<GroupId>,
    pub pin: Option<Pin>,
    pub title: Option<String>,
    pub hotkey: Option<String>,
    /// Placeholders in the text are filled in when pasting.
    pub template: bool,
}

/// What the preview shows about a clip and the list does not need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Details {
    pub created_at: i64,
    pub origin: Origin,
    pub expires_at: Option<i64>,
    pub wipe_after_paste: bool,
    /// Placeholders in the text are filled in when pasting.
    pub template: bool,
    /// The text was cleaned, and `restore_original` can undo that.
    pub has_original: bool,
    /// Which computer sent the clip, as given to `add_received`. None if it was
    /// copied on this one.
    pub received_from: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Added {
    New(ClipId),
    Moved(ClipId),
    /// The clip was deleted and is there again.
    Restored(ClipId),
    TooLarge,
}

/// What one step of [`Store::compact`] came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanUp {
    /// Nothing is left to clean up.
    Done,
    /// The step did its part. Pause, then do the next.
    More,
    /// Another connection held a lock, so nothing was done. Try again later.
    Locked,
    /// All is done that can be done, but this file will never be in order again.
    /// See [`Store::is_damaged`].
    Damaged,
}

pub struct Opened {
    pub store: Store,
    pub recovered_from: Option<PathBuf>,
    /// There was no history, or only a damaged one, so this one is new and empty.
    pub created: bool,
    /// The copy from before an update that has just changed the layout of the
    /// history. [`Rescue`](crate::Rescue) and [`Store::delete_set_aside`] take it.
    /// It goes after 7 days or after the next such update, once [`Store::check`] has
    /// found no damage, and at once with [`Store::forget_deleted`], but not while a
    /// history that was set aside later lies beside it or a `Rescue` from it is not
    /// done. Warn the person if a `Rescue` from it ends with an `unreadable` that is
    /// not 0, because the copy goes all the same.
    pub saved_before_update: Option<PathBuf>,
}

pub struct Store {
    pub(crate) conn: Connection,
    pub(crate) max_clip_bytes: u64,
    pub(crate) search_budget: Duration,
    pub(crate) stop_at: StopAt,
    // The last delete that `end_undo` gave up.
    pub(crate) undo_ended: i64,
    pub(crate) picked: Option<Picked>,
    pub(crate) cleared: bool,
}

pub(crate) const ROW_COLUMNS: &str = "c.id, c.seq, c.kind, c.preview, c.source_app, c.used_at, c.size, c.keep, c.group_id, c.pin, c.title, c.hotkey, c.template";
pub(crate) const ROW_WIDTH: usize = 13;
pub(crate) const TITLE_COLUMN: usize = 10;

pub(crate) fn row_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        id: ClipId(r.get(0)?),
        seq: r.get(1)?,
        kind: kind_from(r.get(2)?),
        preview: r.get(3)?,
        source_app: r.get(4)?,
        used_at: r.get(5)?,
        size: r.get::<_, i64>(6)?.max(0) as u64,
        keep: r.get(7)?,
        group: r.get::<_, Option<i64>>(8)?.map(GroupId),
        pin: r.get::<_, Option<i64>>(9)?.map(Pin::from_number),
        title: r.get(TITLE_COLUMN)?,
        hotkey: r.get(11)?,
        template: r.get(12)?,
    })
}

pub(crate) fn format_from(r: &rusqlite::Row<'_>) -> rusqlite::Result<Format> {
    Ok(Format {
        name: r.get(0)?,
        data: r.get(1)?,
    })
}

pub(crate) fn kind_from(n: i64) -> Kind {
    match n {
        0 => Kind::Text,
        1 => Kind::Image,
        2 => Kind::Files,
        _ => Kind::Other,
    }
}

impl Store {
    /// Opens the history at `path`, or starts one if the file is missing or empty.
    ///
    /// A damaged history is set aside and a new one is started. If the file is
    /// missing or empty and a log or a key file is still there, those are renamed
    /// to `<name>.left-<ms>` with their ending and never used. A file that does
    /// not start like a plain SQLite file is not touched, and neither is anything
    /// beside it: that is [`Error::NotPlain`], and [`Store::set_aside`] is there
    /// for a person who wants to start with an empty history.
    ///
    /// `recovered_from` is a history that was set aside and may still hold clips
    /// that are not in this one: a damaged one, or any that a
    /// [`Rescue`](crate::Rescue) has begun to copy. If the history itself was gone,
    /// it is the last copy from before an update. It is the same at every start
    /// until a `Rescue` from it has come to its end, its files are deleted, or
    /// [`Store::forget_recovered`] was called. So go on with the `Rescue` then.
    ///
    /// Only the last one is named. It knows itself of an older one that was not
    /// copied to the end, and that one is named after it. If the last one cannot
    /// be read or its files are gone, there can be older `<name>.damaged-<ms>` and
    /// `<name>.kept-<ms>` files with clips in them that nobody names.
    ///
    /// A [`restore`](crate::restore) that was interrupted is finished or undone first.
    /// While one is running, here or in another program, this is
    /// [`LockError::InUse`] and nothing was done. [`clean_up`](crate::lock::clean_up)
    /// says the same then. So a start has to try again after a moment, for as long as
    /// a restore can take.
    ///
    /// While a store is open, this process must never read or copy the file by
    /// any other way than the store, not even to back it up. On macOS and Linux
    /// that drops the locks on it when it closes the file. Another program can
    /// then delete the log, and with it the clips that are only in there.
    pub fn open(path: &Path) -> Result<Opened, Error> {
        crate::transfer::finish_restore(path)?;
        if !is_plain(path, true)? {
            return Err(Error::NotPlain);
        }
        keep_leftovers(path)?;
        // For when the last start ended before it had made a new history, or when
        // something else has removed the history and only a copy is left of it.
        let left = last_aside(path, |_| true)?.filter(|last| !last.on_request);
        let left = left.map(|last| last.path);
        let mut opened = match Self::open_file(path, left.as_deref()) {
            Err(Error::Db(e)) if is_damage(&e) => {
                // It may have been replaced since the first look.
                if !is_plain(path, true)? {
                    return Err(Error::NotPlain);
                }
                let kept = set_aside(path, "damaged")?;
                Self::open_file(path, Some(&kept))?
            }
            opened => opened?,
        };
        opened.recovered_from = opened.store.recovered_beside(path)?;
        Ok(opened)
    }

    /// What [`Store::open`] would say in `recovered_from` now.
    pub fn recovered_from(&self) -> Result<Option<PathBuf>, Error> {
        self.recovered_beside(Path::new(self.conn.path().unwrap_or_default()))
    }

    fn recovered_beside(&self, path: &Path) -> Result<Option<PathBuf>, Error> {
        // Damage to the notes is for `is_damaged` to say.
        let noted = self.past(|_| true, recovered(&self.conn))?.flatten();
        let kept = noted.map(|name| path.with_file_name(name));
        Ok(kept.filter(|kept| kept.exists()))
    }

    /// Ends what [`Store::open`] says in `recovered_from`, for when the person
    /// does not want the rest of that history, or [`Rescue`](crate::Rescue)
    /// cannot open it. If it was itself waiting for the rest of an older one, the
    /// next start names that one, unless this one cannot be read.
    ///
    /// The files of a history that was set aside stay. A copy from before an update
    /// goes from then on like any other, see [`Opened::saved_before_update`]. So ask
    /// [`Store::copies_before_update`] first, and tell the person that a copy exists.
    pub fn forget_recovered(&self) -> Result<(), Error> {
        let next = || {
            let kept = Path::new(self.conn.path()?).with_file_name(recovered(&self.conn).ok()??);
            let old = Connection::open_with_flags(kept, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
            recovered(&old).ok()?
        };
        let next = next();
        self.write(|tx| Ok(set_recovered(tx, next.as_deref().map(Path::new))?))
    }

    /// Renames the history at `path`, together with its log and its key file, so
    /// that the next [`Store::open`] starts an empty one. Returns the new name.
    /// It also works when the history itself is gone and only those two are left.
    /// No store may be open on it. Only for when the person asked for it.
    /// [`Rescue`](crate::Rescue) then copies its clips into the new one. Open that
    /// at once if the person wants it, because [`Store::open`] knows of it only
    /// from there on.
    ///
    /// Call this only after [`clean_up`](crate::lock::clean_up) has succeeded.
    /// After a crash the only copy of the history can still have its other name,
    /// and the next `clean_up` would delete that copy if it found a new history.
    pub fn set_aside(path: &Path) -> Result<PathBuf, Error> {
        set_aside(path, "kept")
    }

    /// Deletes the files of a history that was set aside, for a person who has no
    /// more use for it: they hold every clip, also those that were deleted there.
    /// `kept` is what [`Store::set_aside`] returned, or `recovered_from`. Refused
    /// with [`Error::NotSetAside`] are any other name, a link, because the history
    /// itself would stay, and a file that neither starts like a plain SQLite file
    /// nor has a key file. No [`Rescue`](crate::Rescue) may be open on it.
    ///
    /// As long as this one is there, no earlier copy from before an update goes. From
    /// then on it goes like any other, see [`Opened::saved_before_update`]. So ask
    /// [`Store::copies_before_update`] first, and tell the person that a copy exists.
    ///
    /// After an error some of the files can be gone, and this can be called again.
    pub fn delete_set_aside(kept: &Path) -> Result<(), Error> {
        if aside_name(kept).is_none() || !is_history(kept)? {
            return Err(Error::NotSetAside);
        }
        // The key goes last, because the history is only known by it.
        for ending in ["-journal", "-shm", "-wal", "", ".key-new", ".key"] {
            #[cfg(unix)]
            if ending.is_empty() {
                free_space(kept);
            }
            match std::fs::remove_file(with_ending(kept, ending)) {
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                removed => removed?,
            }
        }
        Ok(())
    }

    pub fn in_memory() -> Result<Store, Error> {
        Ok(Self::setup(Connection::open_in_memory()?, None)?.store)
    }

    pub fn set_max_clip_bytes(&mut self, n: u64) {
        self.max_clip_bytes = n;
    }

    /// A clip that is already stored moves to the top, and one that was deleted
    /// comes back. What is known about its origin is replaced by that of the new
    /// copy.
    pub fn add(&mut self, c: &Capture) -> Result<Added, Error> {
        self.put(c, &c.hash(), &[], None)
    }

    /// Like `add`, which waits up to two seconds while another program writes. This one fails at
    /// once. It takes the hash of `c`, so that another try with a large clip does not make it again.
    pub fn try_add(&mut self, c: &Capture, hash: &[u8; 32]) -> Result<Added, Error> {
        self.at_once(|store| store.put(c, hash, &[], None))
    }

    fn at_once<T>(
        &mut self,
        work: impl FnOnce(&mut Store) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.conn.busy_timeout(Duration::ZERO)?;
        let done = work(self);
        self.conn.busy_handler(Some(wait_for_lock))?;
        done
    }

    /// Stores a clip that another computer sent, with the name or key of that one
    /// in `from`. One that is already stored only moves to the top, or comes back
    /// if it was deleted. Everything else about it stays, above all the app it was
    /// copied from, because a rule may forbid to send what that app copies.
    pub fn add_received(&mut self, c: &Capture, from: &str) -> Result<Added, Error> {
        self.put(c, &c.hash(), &[], Some(from))
    }

    /// Stores a text that a tool made. A clip with this text keeps all it has and
    /// only moves to the top, or comes back if it was deleted.
    pub fn add_made(&mut self, c: &Capture) -> Result<Added, Error> {
        let hash = c.hash();
        let known = self
            .conn
            .prepare_cached("SELECT 1 FROM clips WHERE hash = ?1")?
            .exists([&hash[..]])?;
        // With a sender a known clip is left as it is, and the sender is not stored.
        self.put(c, &hash, &[], known.then_some(""))
    }

    /// Stores the cleaned text as the content of the clip and keeps the formats
    /// as copied beside it. Those are neither shown, searched nor pasted, as
    /// HTML or RTF would bring back what was cleaned away.
    ///
    /// Does the same as `add` if the capture is not text, or if the text did not
    /// change or nothing is left of it.
    pub fn add_cleaned(&mut self, copied: &Capture, cleaned: &str) -> Result<Added, Error> {
        let is_text = copied.kind() == Kind::Text;
        let changed = copied.text().is_some_and(|text| text != cleaned);
        if !is_text || !changed || cleaned.trim().is_empty() {
            return self.add(copied);
        }
        let shown = Capture {
            formats: vec![plain_text(cleaned)],
            source_app: copied.source_app.clone(),
            at: copied.at,
            origin: copied.origin.clone(),
        };
        self.put(&shown, &shown.hash(), &copied.formats, None)
    }

    fn put(
        &mut self,
        c: &Capture,
        hash: &[u8; 32],
        original: &[Format],
        from: Option<&str>,
    ) -> Result<Added, Error> {
        if total_size(&c.formats) + total_size(original) > self.max_clip_bytes {
            return Ok(Added::TooLarge);
        }
        let (kind, preview) = (c.kind(), c.preview());
        let added = self.write(|tx| Ok(add_in(tx, c, original, from, hash, kind, &preview)?))?;
        self.merge_a_little();
        Ok(added)
    }

    // Runs `work` in a transaction. If it fails in a way that the search index
    // can be the cause of, it runs once more without the index. The mark that
    // the index is damaged is part of that second transaction, so damage in any
    // other table is never blamed on the index.
    //
    // Damage that is met while the index is out of use lies in what the clips
    // need, and is noted for `is_damaged`.
    pub(crate) fn write<T>(
        &self,
        work: impl Fn(&Connection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let may_use_index = Cell::new(true);
        let run = |without_index: bool| {
            let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            if without_index {
                mark_index_damaged(&tx)?;
            }
            // Asked with the lock held, so nobody can change it before `work`.
            may_use_index.set(index_works(&tx)?);
            let done = work(&tx)?;
            tx.commit()?;
            Ok(done)
        };
        let done = match run(false) {
            Err(Error::Db(e))
                if self.go_on_after(&e, may_be_the_index) && index_works(&self.conn)? =>
            {
                run(true)
            }
            done => done,
        };
        if let Err(Error::Db(e)) = &done
            && !may_use_index.get()
            && self.go_on_after(e, is_damage)
        {
            // The caller gets the error that came first.
            self.ignore(self.note_damage());
        }
        done
    }

    pub(crate) fn note_damage(&self) -> Result<(), Error> {
        if !self.is_damaged()? {
            set_meta(&self.conn, DAMAGED_KEY, 1)?;
        }
        Ok(())
    }

    // Whether an error is of a kind that the caller can go on after. Everything
    // that goes on comes through here first, and has no statement and no
    // transaction open then. An encrypted history has to be opened again at this
    // point: once SQLCipher has met a damaged page, it refuses everything else
    // on that connection.
    pub(crate) fn go_on_after(
        &self,
        e: &rusqlite::Error,
        known: fn(&rusqlite::Error) -> bool,
    ) -> bool {
        known(e)
    }

    // None stands for an error that the caller can go on after.
    pub(crate) fn past<T>(
        &self,
        known: fn(&rusqlite::Error) -> bool,
        done: rusqlite::Result<T>,
    ) -> rusqlite::Result<Option<T>> {
        match done {
            Err(e) if self.go_on_after(&e, known) => Ok(None),
            done => done.map(Some),
        }
    }

    // For work that the caller can do without.
    pub(crate) fn ignore<T>(&self, done: Result<T, Error>) {
        if let Err(Error::Db(e)) = done {
            self.go_on_after(&e, |_| true);
        }
    }

    // FTS5's automatic merging is off in the schema. It would do up to 64 pages
    // for every level of the index inside the commit of one clip, which can take
    // a second. What cannot be turned off is that it merges a whole level once
    // there are 16 segments on it, so this has to come before that, also while a
    // clean-up is pending that nobody carries on with. The clip is saved by now,
    // so an error here is not the caller's: damage is noted, and anything else
    // is met again by the next merge.
    pub(crate) fn merge_a_little(&self) {
        self.ignore(self.merge_for_add());
    }

    fn merge_for_add(&self) -> Result<(), Error> {
        if !self.index_is_whole()? {
            return Ok(());
        }
        let pages = match meta(&self.conn, SCRUB_KEY)? {
            None => MERGE_PAGES_PER_ADD,
            Some(deleted) if self.hardly_any_clip_is_left(deleted)? => return Ok(()),
            Some(_) => MERGE_PAGES_PER_ADD_IN_CLEAN_UP,
        };
        if let Err(e) = self.merge(pages) {
            self.note_index_damage(e)?;
        }
        Ok(())
    }

    // Only for errors of statements that read nothing but the index. Takes the
    // index out of use until `compact` has rebuilt it. Any error that damage
    // does not explain is given back.
    pub(crate) fn note_index_damage(&self, e: rusqlite::Error) -> Result<(), Error> {
        if !self.go_on_after(&e, may_be_the_index) || !index_works(&self.conn)? {
            return Err(e.into());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        mark_index_damaged(&tx)?;
        Ok(tx.commit()?)
    }

    pub fn recent(&self, limit: u32, before_seq: Option<i64>) -> Result<Vec<Row>, Error> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ROW_COLUMNS} FROM clips c WHERE c.deleted_at IS NULL AND c.seq < ?2
             ORDER BY c.seq DESC LIMIT ?1"
        ))?;
        let rows = stmt.query_map(params![limit, before_seq.unwrap_or(i64::MAX)], row_from)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn row(&self, id: ClipId) -> Result<Option<Row>, Error> {
        Ok(self
            .conn
            .prepare_cached(&format!(
                "SELECT {ROW_COLUMNS} FROM clips c WHERE c.id = ?1 AND c.deleted_at IS NULL"
            ))?
            .query_row([id.0], row_from)
            .optional()?)
    }

    /// Also while the clip is deleted and an undo could bring it back.
    pub fn holds(&self, id: ClipId) -> Result<bool, Error> {
        let mut find = self
            .conn
            .prepare_cached("SELECT 1 FROM clips WHERE id = ?1")?;
        Ok(find.exists([id.0])?)
    }

    pub fn details(&self, id: ClipId) -> Result<Option<Details>, Error> {
        Ok(self
            .conn
            .prepare_cached(
                "SELECT created_at, window_title, page_address, expires_at, wipe_after_paste, template,
                    EXISTS (SELECT 1 FROM formats WHERE clip_id = clips.id AND original = 1),
                    received_from
                 FROM clips WHERE id = ?1 AND deleted_at IS NULL",
            )?
            .query_row([id.0], |r| {
                Ok(Details {
                    created_at: r.get(0)?,
                    origin: Origin {
                        window_title: r.get(1)?,
                        page_address: r.get(2)?,
                    },
                    expires_at: r.get(3)?,
                    wipe_after_paste: r.get(4)?,
                    template: r.get(5)?,
                    has_original: r.get(6)?,
                    received_from: r.get(7)?,
                })
            })
            .optional()?)
    }

    /// The clip with up to `each_side` newer and older ones, newest first like
    /// `recent`. Empty when the clip is gone.
    pub fn around(&self, id: ClipId, each_side: u32) -> Result<Vec<Row>, Error> {
        let Some(row) = self.row(id)? else {
            return Ok(Vec::new());
        };
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ROW_COLUMNS} FROM clips c WHERE c.deleted_at IS NULL AND c.seq > ?2
             ORDER BY c.seq LIMIT ?1"
        ))?;
        let newer = stmt.query_map(params![each_side, row.seq], row_from)?;
        let mut rows: Vec<Row> = newer.collect::<Result<_, _>>()?;
        rows.reverse();
        let older = self.recent(each_side, Some(row.seq))?;
        rows.push(row);
        rows.extend(older);
        Ok(rows)
    }

    pub fn formats(&self, id: ClipId) -> Result<Vec<Format>, Error> {
        Ok(format_set(&self.conn, id, false)?)
    }

    /// The formats as copied, if the text was cleaned. Empty if not.
    pub fn original(&self, id: ClipId) -> Result<Vec<Format>, Error> {
        Ok(format_set(&self.conn, id, true)?)
    }

    pub fn touch(&mut self, id: ClipId, at: i64) -> Result<(), Error> {
        let moved = self.write(|tx| {
            let old: Option<i64> = tx
                .prepare_cached("SELECT seq FROM clips WHERE id = ?1 AND deleted_at IS NULL")?
                .query_row([id.0], |r| r.get(0))
                .optional()?;
            let Some(old) = old else { return Ok(false) };
            let next = next_seq(tx)?;
            if old + 1 == next {
                // On top already it keeps its place, so the index need not change.
                tx.prepare_cached("UPDATE clips SET used_at = ?2 WHERE id = ?1")?
                    .execute(params![id.0, at])?;
                return Ok(false);
            }
            unindex(tx, old)?;
            tx.prepare_cached("UPDATE clips SET seq = ?2, used_at = ?3 WHERE id = ?1")?
                .execute(params![id.0, next, at])?;
            index_clip(tx, id.0)?;
            Ok(true)
        })?;
        if moved {
            self.merge_a_little();
        }
        Ok(())
    }

    /// Removes clips for good and returns how many of them there were. `delete`
    /// leaves room for an undo. It is an error only when none of them was removed.
    ///
    /// Call this with small groups when there is much to remove, with a pause of
    /// 5 ms between them. All of a group go in one transaction, and every other
    /// connection waits that long: 2,000 clips took 0.2 to 0.4 s in a history of
    /// 100,000. An `add` gives up after 2 s. [`Store::compact`] does the rest.
    pub fn delete_now(&mut self, ids: &[ClipId]) -> Result<usize, Error> {
        if ids.is_empty() {
            return Ok(0);
        }
        let removed = self.write(|tx| Ok(delete_in(tx, ids)?))?;
        if removed > 0 {
            // The clips are gone by now, and `compact` tries this again.
            self.ignore(self.release_pages(FREE_PAGES_PER_DELETE));
        }
        Ok(removed)
    }

    /// Like `delete_now`, but fails at once while another program writes, as `try_add` does.
    pub fn try_delete_now(&mut self, ids: &[ClipId]) -> Result<usize, Error> {
        self.at_once(|store| store.delete_now(ids))
    }

    /// Like `delete`, but fails at once while another program writes, as `try_add` does.
    pub fn try_delete(&mut self, ids: &[ClipId]) -> Result<usize, Error> {
        self.at_once(|store| store.delete(ids))
    }

    /// Does one short step of the clean-up that `delete_now`, `purge_deleted`,
    /// `expire` and a change of a stored clip leave for idle time. Call it again
    /// until it is [`CleanUp::Done`] or [`CleanUp::Damaged`].
    ///
    /// Right after `delete_now` the clip is gone from every query. Three copies
    /// can remain on disk until this is done: on free pages of the file, in the
    /// write-ahead log, and as trigrams in the search index. What is pending is
    /// noted in the file, so the clean-up carries on when this is next called,
    /// also after a restart.
    ///
    /// A search index that was found damaged is made again here as well. If that
    /// fails, or has to be done twice in one clean-up, every search reads the
    /// clips themselves from there on, and `cut_short` tells when it could not
    /// read them all. The old index then stays in the file, with the whole text
    /// of clips that were deleted before or are deleted later.
    ///
    /// When to call it, each time until it is done:
    /// - After every start, once the window can be used, even if nothing is
    ///   deleted in that session.
    /// - After `delete_now`, and after the last step of `purge_deleted`.
    /// - After `expire` at once if a clip had a time of its own, because those are
    ///   often secrets. For the usual limits at most once an hour, because
    ///   removing one clip rewrites the whole search index. Do not call `expire`
    ///   until it is finished.
    /// - When idle after `add` returned `Moved` or `Restored`. That is quick: a copy of a text
    ///   that is already stored leaves nothing to do in the search index.
    ///
    /// Pause 5 ms after [`CleanUp::More`], so that a waiting `add` on another
    /// connection gets its turn. In a long history the whole can take minutes.
    /// After [`CleanUp::Locked`] pause for longer, and if it stays locked for a
    /// minute, try again every few minutes. After an error stop, and call it
    /// again after the next start and not before: the same error would come
    /// again. Quitting need not wait for any of it.
    ///
    /// A step releases up to `pages` free pages, at most 256, and with zero
    /// pages it gets no further than the index.
    ///
    /// Only one store should do this for a history at a time. Two of them can take
    /// a healthy search index for damaged, and it is then made again.
    pub fn compact(&mut self, pages: u32) -> Result<CleanUp, Error> {
        let pending = meta(&self.conn, SCRUB_KEY)?;
        let replaced = meta(&self.conn, REPLACED_KEY)?;
        let pages = pages.min(FREE_PAGES_PER_DELETE);
        let left = replaced.is_some() || (self.free_pages()? > 0 && !self.is_damaged()?);
        if pending.is_none() && !left && !self.index_has_many_marks()? {
            return self.all_done();
        }
        let step = self.background_step(|store| match pending {
            Some(pending) => store.scrub_step(pending),
            None if left => store.compact_step(replaced, pages),
            // As if a clip was deleted, which merges all of the index.
            None => {
                count_deleted(&store.conn, 1)?;
                Ok(CleanUp::More)
            }
        })?;
        Ok(step.unwrap_or(CleanUp::Locked))
    }

    // Runs one step of work that nobody waits for, so it does not wait for a
    // lock either: None means that another connection holds it.
    pub(crate) fn background_step<T>(
        &mut self,
        step: impl FnOnce(&mut Store) -> Result<T, Error>,
    ) -> Result<Option<T>, Error> {
        self.conn.busy_timeout(Duration::ZERO)?;
        let done = self
            .checkpoint_after(LOG_PAGES_IN_STEPS)
            .and_then(|()| step(self));
        let restored = self.checkpoint_after(LOG_PAGES);
        // Without this every later `add` would fail at once on a locked file,
        // so no error above may return before it.
        self.conn.busy_handler(Some(wait_for_lock))?;
        match done {
            Err(Error::Db(e)) if self.go_on_after(&e, is_locked) => Ok(None),
            done => {
                if let Err(Error::Db(e)) = &done
                    && self.go_on_after(e, is_damage)
                {
                    self.ignore(self.note_damage());
                }
                restored.and(done.map(Some))
            }
        }
    }

    /// Copies the log, in which SQLite writes every change first, into the history.
    /// The drive can take half a second for 12 MB of it, and everything else that
    /// this store is asked for waits so long. So open the history a second time in
    /// a thread of its own and call this there: another store can read and write
    /// meanwhile, and only its `compact` can say `Locked`. Do it about one second
    /// after the last change, and before `compact`, which is then faster. An `add`
    /// only copies the log itself once it has 16 MB.
    ///
    /// Nothing is lost if this is never called, also not in a crash. But a power
    /// cut can take what is only in the log, because no change waits for the drive.
    pub fn copy_log(&self) -> Result<(), Error> {
        self.checkpoint("PASSIVE")?;
        Ok(())
    }

    // Returns false if another connection was in the way.
    fn checkpoint(&self, mode: &str) -> rusqlite::Result<bool> {
        let sql = format!("PRAGMA wal_checkpoint({mode})");
        self.conn
            .query_row(&sql, [], |r| Ok(r.get::<_, i64>(0)? == 0))
    }

    fn checkpoint_after(&self, pages: u32) -> Result<(), Error> {
        Ok(self.conn.pragma_update(None, "wal_autocheckpoint", pages)?)
    }

    fn all_done(&self) -> Result<CleanUp, Error> {
        Ok(if self.index_has_many_marks()? {
            CleanUp::More
        } else if self.is_damaged()? {
            CleanUp::Damaged
        } else {
            CleanUp::Done
        })
    }

    // Gives free pages back and empties the log.
    fn compact_step(&mut self, replaced: Option<i64>, pages: u32) -> Result<CleanUp, Error> {
        if self.free_pages()? > 0 && self.release_pages(pages)? {
            return if replaced.is_none() && self.free_pages()? == 0 {
                self.all_done()
            } else {
                Ok(CleanUp::More)
            };
        }
        let Some(replaced) = replaced else {
            return self.all_done();
        };
        if !self.empty_log()? {
            return Ok(CleanUp::Locked);
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        // Something was deleted or replaced since the start of this step.
        if meta(&tx, REPLACED_KEY)? != Some(replaced) || meta(&tx, SCRUB_KEY)?.is_some() {
            return Ok(CleanUp::More);
        }
        tx.execute(
            "DELETE FROM meta WHERE key = ?1 OR (key = ?2 AND value = ?3)",
            params![REPLACED_KEY, REINDEX_KEY, INDEX_FILLED],
        )?;
        tx.commit()?;
        self.all_done()
    }

    /// Whether damage in the file keeps deleted text in it, leaves it without an
    /// index for its searches, or has kept a clip from being saved, changed or
    /// removed. That stays so, and [`Store::compact`] cannot mend it. Offer the
    /// person [`Store::set_aside`] and a new history then, with the clips that
    /// [`Rescue`](crate::Rescue) can still read.
    ///
    /// This only reads a note that was made when the damage was met, so ask at
    /// every start and after an error of `add`. Damage that nothing has come upon
    /// yet is not known.
    pub fn is_damaged(&self) -> Result<bool, Error> {
        let noted = meta(&self.conn, DAMAGED_KEY);
        // Damage in the notes themselves counts as well.
        Ok(self.past(is_damage, noted)?.is_none_or(|n| n.is_some()))
    }

    /// Whether the file still holds text of clips or groups that were deleted: they
    /// wait for an undo or for [`Store::purge_deleted`], or [`Store::compact`] has not
    /// taken them out of the search index yet. [`Store::backup`] is refused until this
    /// says no. That is so once `compact` was [`CleanUp::Done`] or
    /// [`CleanUp::Damaged`], if nothing was deleted since. After an update that has
    /// changed the search index it says yes too, until `compact` has made that again.
    /// In a history that [`Store::is_damaged`] it says no although pieces of deleted
    /// text can still be in the search index that was given up.
    pub fn holds_deleted_text(&self) -> Result<bool, Error> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM clips WHERE deleted_at IS NOT NULL)
                OR EXISTS (SELECT 1 FROM clip_groups WHERE deleted_at IS NOT NULL)
                OR EXISTS (SELECT 1 FROM meta WHERE key = ?1)",
            [SCRUB_KEY],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn index_has_gaps(&self) -> rusqlite::Result<bool> {
        Ok(meta(&self.conn, GAPS_KEY)?.is_some())
    }

    pub(crate) fn index_is_whole(&self) -> Result<bool, Error> {
        let state = meta(&self.conn, REINDEX_KEY)?;
        Ok(state.is_none_or(|state| state == INDEX_FILLED))
    }

    fn index_has_many_marks(&self) -> Result<bool, Error> {
        let marks = meta(&self.conn, MARKS_KEY)?.unwrap_or(0);
        Ok(marks >= MARKS_TO_MERGE
            && self.index_is_whole()?
            && !self.has_rows("clips", marks.saturating_mul(CLIPS_PER_MARK))?)
    }

    // Drives deleted text out of the search index.
    fn scrub_step(&self, pending: i64) -> Result<CleanUp, Error> {
        if let Err(e) = self.index_step(pending) {
            self.note_index_damage(e)?;
        }
        Ok(CleanUp::More)
    }

    // Errors come from the index and never from the tables of the clips.
    fn index_step(&self, pending: i64) -> rusqlite::Result<()> {
        let state = meta(&self.conn, REINDEX_KEY)?;
        match state.unwrap_or(INDEX_FILLED) {
            INDEX_GIVEN_UP => self.end_scrub(pending),
            state @ (INDEX_DAMAGED | INDEX_DAMAGED_AGAIN) => self.empty_index(state),
            INDEX_FILLED if !self.index_has_deleted_text()? => {
                // A new index is in many segments, which slow down each search.
                if state.is_some() && self.merge(REFILL_MERGE_PAGES)? {
                    return Ok(());
                }
                self.end_scrub(pending)
            }
            // Only once in a clean-up, or it might never end.
            INDEX_FILLED if state.is_none() && self.hardly_any_clip_is_left(pending)? => {
                set_meta(&self.conn, REINDEX_KEY, INDEX_DAMAGED)
            }
            INDEX_FILLED => self.merge_index(pending),
            from => self.refill_index(from),
        }
    }

    // The index is clean, so what is left lies on free pages and in the log.
    fn end_scrub(&self, pending: i64) -> rusqlite::Result<()> {
        let unused = self.conn.execute(
            "DELETE FROM apps WHERE id NOT IN
                 (SELECT source_app FROM clips WHERE source_app IS NOT NULL)",
            [],
        );
        self.past(is_damage, unused)?;
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        // A delete since the start of this step has changed the count.
        if meta(&tx, SCRUB_KEY)? != Some(pending) {
            return Ok(());
        }
        if index_works(&tx)? {
            if meta(&tx, REWRITTEN_KEY)?.is_some() {
                set_fewest_to_merge(&tx, FEWEST_TO_MERGE)?;
            }
            if !self.index_has_deleted_text()? {
                tx.execute("DELETE FROM meta WHERE key = ?1", [MARKS_KEY])?;
            }
        }
        tx.execute(
            "DELETE FROM meta WHERE key IN (?1, ?2)",
            [SCRUB_KEY, REWRITTEN_KEY],
        )?;
        count_replaced(&tx)?;
        tx.commit()
    }

    fn hardly_any_clip_is_left(&self, deleted: i64) -> rusqlite::Result<bool> {
        // Clips that wait for an undo are in the index too.
        let enough = self.past(
            is_damage,
            self.has_rows("clips", deleted / DELETED_PER_CLIP),
        )?;
        // Taking a small index apart is no faster than merging it.
        Ok(enough == Some(false) && self.has_rows("clip_text_idx", EMPTIED_PER_STEP.into())?)
    }

    // Whether there are at least so many. Does not count further than it has to.
    fn has_rows(&self, table: &str, rows: i64) -> rusqlite::Result<bool> {
        let sql = format!("SELECT count(*) FROM (SELECT 1 FROM {table} LIMIT ?1)");
        let count = self
            .conn
            .prepare_cached(&sql)?
            .query_row([rows], |r| r.get::<_, i64>(0))?;
        Ok(count >= rows)
    }

    // Empties a damaged index a little in each step, and then resets it. The
    // tables are written directly, since FTS5 may refuse to work with them.
    fn empty_index(&self, state: i64) -> rusqlite::Result<()> {
        // Rows up to 10 are FTS5's own records and hold no text.
        let tables = [
            ("clip_text_data WHERE id > 10", "id"),
            ("clip_text_idx WHERE 1", "segid, term"),
        ];
        for (rows, key) in tables {
            // Nothing beside a damaged page can be removed, so once the rows
            // before it are gone, those behind it go from the other end.
            for order in ["ASC", "DESC"] {
                let table = rows.split(' ').next().unwrap_or_default();
                let by = key.replace(',', &format!(" {order},"));
                let sql = format!(
                    "DELETE FROM {table} WHERE ({key}) IN
                     (SELECT {key} FROM {rows} ORDER BY {by} {order} LIMIT {EMPTIED_PER_STEP})"
                );
                match self.past(is_damage, self.conn.execute(&sql, []))? {
                    Some(0) => break,
                    Some(_) => return Ok(()),
                    None => {}
                }
            }
        }
        if state == INDEX_DAMAGED && self.past(may_be_the_index, self.reset_index())?.is_some() {
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        set_meta(&tx, REINDEX_KEY, INDEX_GIVEN_UP)?;
        set_meta(&tx, DAMAGED_KEY, 1)?;
        tx.commit()
    }

    fn reset_index(&self) -> rusqlite::Result<()> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO clip_text (clip_text) VALUES ('delete-all')",
            [],
        )?;
        set_fewest_to_merge(&tx, REFILL_FEWEST_TO_MERGE)?;
        set_meta(&tx, REINDEX_KEY, next_seq(&tx)?)?;
        tx.execute(
            "DELETE FROM meta WHERE key IN (?1, ?2)",
            [GAPS_KEY, MARKS_KEY],
        )?;
        tx.commit()
    }

    // Fills an emptied index from the stored text, newest clips first, a little
    // in each step.
    fn refill_index(&self, from: i64) -> rusqlite::Result<()> {
        // Each step adds a segment, so they are merged before there are many.
        if self.merge(REFILL_MERGE_PAGES)? {
            return Ok(());
        }
        // The clips are read before the transaction starts. Once a read has met
        // damage, SQLite refuses every write in the same transaction.
        let version = self.data_version()?;
        let started = Instant::now();
        let mut texts = Vec::new();
        let mut bytes = 0;
        let mut from = from;
        let mut left_out = false;
        while from > INDEX_FILLED && bytes < REFILL_BYTES && started.elapsed() < STEP_TIME {
            let next = self
                .conn
                // With `seq < from` the search starts on the page of `from`, and
                // fails for the last clip before a damaged page.
                .prepare_cached(
                    "SELECT * FROM (SELECT id, seq FROM clips
                         WHERE deleted_at IS NULL AND seq <= ?1 ORDER BY seq DESC LIMIT 1)
                     UNION ALL SELECT * FROM (SELECT id, seq FROM clips
                         WHERE deleted_at IS NOT NULL AND seq <= ?1 ORDER BY seq DESC LIMIT 1)
                     ORDER BY seq DESC LIMIT 1",
                )?
                .query_row([from - 1], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional();
            let Some(next) = self.past(is_damage, next)? else {
                // Every place on a damaged page fails. No list shows those clips.
                from -= 1;
                left_out = true;
                continue;
            };
            let Some((id, seq)) = next else {
                from = INDEX_FILLED;
                break;
            };
            from = seq;
            // Damage can also look like a name that is no text.
            if let Some(text) = self.past(|_| true, searched_text(&self.conn, id))? {
                bytes += text.len();
                texts.push((seq, text));
            } else {
                left_out = true;
            }
        }

        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if self.data_version()? != version {
            // Another connection has changed something. Read it again.
            return Ok(());
        }
        // Upwards, because FTS5 starts a segment for every rowid that is lower than
        // the one before.
        for (seq, text) in texts.iter().rev() {
            index_text(&tx, *seq, text)?;
        }
        if left_out {
            set_meta(&tx, GAPS_KEY, 1)?;
        }
        if from == INDEX_FILLED {
            set_fewest_to_merge(&tx, FEWEST_TO_MERGE)?;
        }
        set_meta(&tx, REINDEX_KEY, from)?;
        tx.commit()
    }

    // Changes whenever another connection has written something.
    pub(crate) fn data_version(&self) -> rusqlite::Result<i64> {
        self.conn.query_row("PRAGMA data_version", [], |r| r.get(0))
    }

    // A delete only marks the clip in the index. FTS5 keeps those marks beside
    // the segment that holds the text and drops both once the segment has been
    // merged into another.
    fn index_has_deleted_text(&self) -> rusqlite::Result<bool> {
        self.conn
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM clip_text_data WHERE id >= ?1)")?
            .query_row([FIRST_TOMBSTONE_ROWID], |r| r.get(0))
    }

    fn merge_index(&self, pending: i64) -> rusqlite::Result<()> {
        // A negative count starts a rewrite of the whole index. Only do that
        // when no merge is under way, or every `add` would start it again.
        if self.merge(MERGE_PAGES)? {
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        if meta(&tx, SCRUB_KEY)? != Some(pending) {
            return Ok(());
        }
        if meta(&tx, REWRITTEN_KEY)? == Some(pending) {
            // Nothing was deleted since the last rewrite, and still there are
            // marks of deleted rows. Clips that moved since can have left them.
            if meta(&tx, MARKS_KEY)?.is_some() {
                drop(tx);
                return self.end_scrub(pending);
            }
            // No rewrite will ever drop those.
            mark_index_damaged(&tx)?;
            return tx.commit();
        }
        set_meta(&tx, REWRITTEN_KEY, pending)?;
        tx.execute("DELETE FROM meta WHERE key = ?1", [MARKS_KEY])?;
        // FTS5 goes on with a merge only if it has at least this many segments,
        // and says that there is nothing to merge otherwise.
        set_fewest_to_merge(&tx, 2)?;
        add_passing_segment(&tx)?;
        // Not after the commit: ending between the two would look like a
        // rewrite that is over and has dropped nothing.
        self.merge(-MERGE_PAGES)?;
        tx.commit()
    }

    // Returns whether there was anything to merge.
    fn merge(&self, pages: i32) -> rusqlite::Result<bool> {
        let before = self.conn.total_changes();
        self.conn
            .prepare_cached("INSERT INTO clip_text (clip_text, rank) VALUES ('merge', ?1)")?
            .execute([pages])?;
        // FTS5 documents one change as "found nothing to merge".
        Ok(self.conn.total_changes() - before > 1)
    }

    // Copying the log does not block writers when passive, so what is left for
    // the truncating run, which does, is short.
    pub(crate) fn empty_log(&self) -> Result<bool, Error> {
        self.checkpoint("PASSIVE")?;
        Ok(self.checkpoint("TRUNCATE")?)
    }

    // Returns false if SQLite would have to move a damaged page for it.
    fn release_pages(&self, pages: u32) -> Result<bool, Error> {
        if pages == 0 {
            return Ok(true);
        }
        // Damage undoes the whole statement, so go up to it in smaller ones.
        let mut pages = pages;
        while pages > 0 {
            if self.past(is_damage, self.vacuum(pages))?.is_some() {
                return Ok(true);
            }
            pages /= 2;
        }
        self.note_damage()?;
        Ok(false)
    }

    // Must not be called with zero, which would free everything at once.
    fn vacuum(&self, pages: u32) -> rusqlite::Result<()> {
        // The pragma frees one page each time a row is read from it.
        let mut stmt = self
            .conn
            .prepare(&format!("PRAGMA incremental_vacuum({pages})"))?;
        let mut rows = stmt.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    }

    fn free_pages(&self) -> Result<u32, Error> {
        let free: i64 = self
            .conn
            .prepare_cached("PRAGMA freelist_count")?
            .query_row([], |r| r.get(0))?;
        Ok(free.max(0) as u32)
    }

    // `aside` is the damaged history that this one takes the place of if it is new, or
    // the copy that is left of a lost one.
    fn open_file(path: &Path, aside: Option<&Path>) -> Result<Opened, Error> {
        let mut conn = Connection::open(path)?;
        // SQLite opens a file only for reading when another program does not let it write, and
        // then nothing could be saved until the next start.
        if conn.is_readonly(MAIN_DB)? {
            return Err(rusqlite::Error::SqliteFailure(
                ffi::Error::new(ffi::SQLITE_READONLY),
                None,
            )
            .into());
        }
        conn.busy_handler(Some(wait_for_lock))?;
        Self::setup(conn, aside)
    }

    pub(crate) fn setup(mut conn: Connection, aside: Option<&Path>) -> Result<Opened, Error> {
        // First, because it is all that can be read of a layout with something
        // in it that this SQLite does not know. The rest would call it damage.
        schema_version(&conn, MIGRATIONS)?;
        // The next line writes, which after a crash would copy a log of 4 MB.
        conn.pragma_update(None, "wal_autocheckpoint", LOG_PAGES)?;
        // Has to come before anything is written; it cannot be changed later.
        conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        // On macOS a plain fsync leaves the data in the cache of the drive, and
        // a power cut could then damage the file. Does nothing elsewhere.
        conn.pragma_update(None, "checkpoint_fullfsync", true)?;
        conn.pragma_update(None, "journal_size_limit", WAL_LIMIT_BYTES)?;
        // Zeroes the pages that become free as well. A page can be used again
        // before `compact` gives it back, and SQLite leaves what is behind the
        // end of the new value as it was. See `delete_content` for large clips.
        conn.pragma_update(None, "secure_delete", "ON")?;
        conn.pragma_update(None, "cache_size", -256)?;
        conn.pragma_update(None, "mmap_size", 0)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        // Without this SQLite looks at the bound values while planning, and
        // compiles a cached statement again each time a LIMIT is bound.
        conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG, true)?;
        crate::search::add_functions(&conn)?;
        let stop_at = StopAt::default();
        stop_at.watch(&mut conn)?;
        let (created, saved_before_update) = migrate(&conn, MIGRATIONS, aside)?;
        // The copies whose time is over go in `check`, because nobody knows here
        // whether the history has damage. They stay longer if no check comes to its
        // end, for somebody who copies all the time.
        before_update::delete_leftovers(&conn);
        let has_key: String = conn.query_row("PRAGMA cipher_status", [], |r| r.get(0))?;
        // A new history says nothing about the damage in the one that was lost, for
        // which the readable copy can be all that is left.
        if has_key == "1" && !created {
            // What cannot be deleted is for `plain_copy` to tell.
            let _ = delete_readable_copies(&conn);
        }
        let store = Store {
            conn,
            max_clip_bytes: DEFAULT_MAX_CLIP_BYTES,
            search_budget: crate::search::DEFAULT_SEARCH_BUDGET,
            stop_at,
            undo_ended: i64::MIN,
            picked: None,
            cleared: false,
        };
        Ok(Opened {
            store,
            recovered_from: None,
            created,
            saved_before_update,
        })
    }
}

// SQLite's own busy timeout sleeps up to 100 ms between tries, which can miss
// the pauses between the steps of `compact` many times in a row.
fn wait_for_lock(tries: i32) -> bool {
    std::thread::sleep(LOCK_POLL);
    tries < LOCK_POLLS
}

pub(crate) fn schema_version(conn: &Connection, migrations: &[&str]) -> Result<usize, Error> {
    let supported = migrations.len() as i64;
    let found: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if found > supported {
        return Err(Error::NewerSchema { found, supported });
    }
    Ok(found as usize)
}

// Returns whether the history is new, and the copy from before the change if it
// is not. The change is made as a whole or not at all, so no crash can leave a new
// history without the note about the damaged or lost one.
fn migrate(
    conn: &Connection,
    migrations: &[&str],
    aside: Option<&Path>,
) -> Result<(bool, Option<PathBuf>), Error> {
    if schema_version(conn, migrations)? == migrations.len() {
        return Ok((false, None));
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    // Another process may have done it while this one waited for the lock.
    let found = schema_version(&tx, migrations)?;
    if found == migrations.len() {
        return Ok((false, None));
    }
    let history = path_of(conn).filter(|_| found > 0);
    let mut copy = None;
    if found > 0 {
        let no_text = std::io::Error::from(ErrorKind::InvalidFilename);
        let copied = history
            .ok_or(no_text)
            .and_then(|history| before_update::copy(conn, history));
        copy = Some(copied.map_err(Error::NotCopied)?);
    }
    let change = || {
        for sql in &migrations[found..] {
            tx.execute_batch(sql)?;
        }
        tx.pragma_update(None, "user_version", migrations.len() as i64)?;
        if found == 0 && aside.is_some() {
            set_recovered(&tx, aside)?;
        }
        if let (Some(copy), Some(history)) = (&mut copy, history) {
            copy.keep(history).map_err(Error::NotCopied)?;
        }
        Ok(tx.commit()?)
    };
    if let Err(e) = change() {
        // Or each start would leave a copy.
        if let Some(copy) = copy
            && schema_version(conn, migrations).is_ok_and(|now| now == found)
        {
            let _ = before_update::remove(&copy.path);
        }
        return Err(e);
    }
    Ok((found == 0, copy.map(|copy| copy.path)))
}

// None for a history in memory, and for one whose path is no valid Unicode.
pub(crate) fn path_of(conn: &Connection) -> Option<&Path> {
    conn.path().filter(|path| !path.is_empty()).map(Path::new)
}

pub(crate) fn plain_text(text: &str) -> Format {
    Format {
        name: "text/plain".into(),
        data: text.into(),
    }
}

pub(crate) fn total_size(formats: &[Format]) -> u64 {
    formats.iter().map(|f| f.data.len() as u64).sum()
}

pub(crate) fn format_set(
    conn: &Connection,
    id: ClipId,
    original: bool,
) -> rusqlite::Result<Vec<Format>> {
    let mut stmt = conn.prepare_cached(
        "SELECT f.name, f.data FROM clips c JOIN formats f ON f.clip_id = c.id
         WHERE c.id = ?1 AND c.deleted_at IS NULL AND f.original = ?2 ORDER BY f.id",
    )?;
    stmt.query_map(params![id.0, original], format_from)?
        .collect()
}

// Takes back that a clip was deleted, if it was. Without the mark "keep" the next expiry would
// remove what a group protected that is still deleted.
pub(crate) const BRING_BACK: &str = "deleted_at = NULL,
    keep = keep OR EXISTS
        (SELECT 1 FROM clip_groups g WHERE g.id = group_id AND g.deleted_at IS NOT NULL),
    group_id = (SELECT g.id FROM clip_groups g WHERE g.id = group_id AND g.deleted_at IS NULL)";

pub(crate) fn add_in(
    conn: &Connection,
    c: &Capture,
    original: &[Format],
    from: Option<&str>,
    hash: &[u8],
    kind: Kind,
    preview: &str,
) -> rusqlite::Result<Added> {
    let size = (total_size(&c.formats) + total_size(original)) as i64;
    let existing: Option<(i64, i64, bool)> = conn
        .prepare_cached("SELECT id, seq, deleted_at IS NOT NULL FROM clips WHERE hash = ?1")?
        .query_row([hash], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let added = match existing {
        None => Added::New,
        Some((.., false)) => Added::Moved,
        Some((.., true)) => Added::Restored,
    };
    let seq = next_seq(conn)?;
    if let Some((_, old, _)) = existing {
        unindex(conn, old)?;
    }
    let id = match existing {
        Some((id, ..)) if from.is_some() => {
            conn.prepare_cached(&format!(
                "UPDATE clips SET seq = ?2, used_at = ?3, {BRING_BACK} WHERE id = ?1"
            ))?
            .execute(params![id, seq, c.at])?;
            index_clip(conn, id)?;
            return Ok(added(ClipId(id)));
        }
        Some((id, ..)) => {
            conn.prepare_cached(&format!(
                "UPDATE clips SET seq = ?2, used_at = ?3, {BRING_BACK}, preview = ?4,
                    source_app = ?5, size = ?6, window_title = ?7, page_address = ?8,
                    received_from = NULL
                 WHERE id = ?1"
            ))?
            .execute(params![
                id,
                seq,
                c.at,
                preview,
                c.source_app,
                size,
                c.origin.window_title,
                c.origin.page_address
            ])?;
            // Only the image or the uri list of these goes into the hash, so the
            // text beside it can differ between copies.
            let beside = matches!(kind, Kind::Files | Kind::Image);
            let same_text = !beside || has_text_of(conn, id, c)?;
            delete_content(conn, "formats WHERE clip_id", id)?;
            // The same file list again leaves nothing that is worth a clean-up.
            if !same_text {
                count_deleted(conn, 1)?;
            } else if kind != Kind::Files {
                count_replaced(conn)?;
            }
            id
        }
        None => {
            conn.prepare_cached(
                "INSERT INTO clips (seq, hash, kind, preview, source_app, created_at, used_at, size,
                    window_title, page_address, received_from)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, ?7, ?8, ?9, ?10)",
            )?
            .execute(params![
                seq,
                hash,
                kind as u8,
                preview,
                c.source_app,
                c.at,
                size,
                c.origin.window_title,
                c.origin.page_address,
                from
            ])?;
            conn.last_insert_rowid()
        }
    };
    add_formats(conn, id, &c.formats, false)?;
    add_formats(conn, id, original, true)?;
    index_clip(conn, id)?;
    Ok(added(ClipId(id)))
}

// Whether the clip has the same text in the search index as `c` would have.
fn has_text_of(conn: &Connection, id: i64, c: &Capture) -> rusqlite::Result<bool> {
    for name in INDEXED_FORMATS {
        let new = c.formats.iter().find(|f| f.name == name);
        let same: bool = conn
            .prepare_cached(
                "SELECT (SELECT data FROM formats
                         WHERE clip_id = ?1 AND original = 0 AND name = ?2) IS ?3",
            )?
            .query_row(params![id, name, new.map(|f| &f.data)], |r| r.get(0))?;
        if !same {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) fn add_formats(
    conn: &Connection,
    id: i64,
    formats: &[Format],
    original: bool,
) -> rusqlite::Result<()> {
    // The first format of a name wins, matching how kind detection looks them up.
    let mut insert = conn.prepare_cached(
        "INSERT OR IGNORE INTO formats (clip_id, name, data, original) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for f in formats {
        insert.execute(params![id, f.name, f.data, original])?;
    }
    Ok(())
}

// Deletes what a clip or a buffer holds; `of` is the table with its column for
// the id.
//
// Zeroing the pages of a large one takes as long as saving it, half a second for
// 60 MiB, and so does giving them back at once. They stay as they are until
// `compact` gives them back. If something else uses one of them before that, less
// than a page of the large clip can stay behind the end of what is there now. The
// same goes for a page of the table that becomes free with it, on which the text
// of small clips can be that were stored beside it.
pub(crate) fn delete_content(conn: &Connection, of: &str, id: i64) -> rusqlite::Result<usize> {
    let bytes: i64 = conn
        .prepare_cached(&format!(
            "SELECT COALESCE(SUM(length(data)), 0) FROM {of} = ?1"
        ))?
        .query_row([id], |r| r.get(0))?;
    let delete = || {
        conn.prepare_cached(&format!("DELETE FROM {of} = ?1"))?
            .execute([id])
    };
    if bytes <= LARGE_CLIP_BYTES {
        return delete();
    }
    conn.pragma_update(None, "secure_delete", "FAST")?;
    let deleted = delete();
    conn.pragma_update(None, "secure_delete", "ON")?;
    deleted
}

pub(crate) fn delete_in(conn: &Connection, ids: &[ClipId]) -> rusqlite::Result<usize> {
    let mut stmt = conn.prepare_cached("DELETE FROM clips WHERE id = ?1 RETURNING seq")?;
    let mut removed = 0;
    for id in ids {
        delete_content(conn, "formats WHERE clip_id", id.0)?;
        if let Some(seq) = stmt.query_row([id.0], |r| r.get(0)).optional()? {
            unindex(conn, seq)?;
            removed += 1;
        }
    }
    if removed > 0 {
        count_deleted(conn, removed)?;
    }
    Ok(removed)
}

// Rewriting an index of one segment puts it one level higher each time, and
// FTS5 calls an index of more than 2,000 levels corrupt. With a second segment
// at the bottom it starts again from level 64 at most. No clip has this `seq`, and
// the rewrite drops the row.
fn add_passing_segment(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO clip_text (rowid, text) VALUES (?1, 'aaa')",
        [i64::MIN],
    )?;
    conn.execute("DELETE FROM clip_text WHERE rowid = ?1", [i64::MIN])?;
    Ok(())
}

fn set_fewest_to_merge(conn: &Connection, segments: i32) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO clip_text (clip_text, rank) VALUES ('usermerge', ?1)",
        [segments],
    )?;
    Ok(())
}

fn index_works(conn: &Connection) -> rusqlite::Result<bool> {
    Ok(meta(conn, REINDEX_KEY)?.is_none_or(|state| state < INDEX_GIVEN_UP))
}

fn mark_index_damaged(conn: &Connection) -> rusqlite::Result<()> {
    count_deleted(conn, 1)?;
    let again = meta(conn, REINDEX_KEY)?.is_some();
    let state = if again {
        INDEX_DAMAGED_AGAIN
    } else {
        INDEX_DAMAGED
    };
    set_meta(conn, REINDEX_KEY, state)
}

// Whether damage in the search index can be the cause of an error. FTS5 reports
// some of it as a failed constraint in its own tables or as a plain SQL error.
pub(crate) fn may_be_the_index(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqlInputError { .. })
        || matches!(
            e.sqlite_error_code(),
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::ConstraintViolation | ErrorCode::Unknown)
        )
}

// Tells `compact` that there is something to clean up. A change counts as one
// deleted clip: what was replaced is still in the log, and in the index if it
// was there.
pub(crate) fn count_deleted(conn: &Connection, clips: usize) -> rusqlite::Result<()> {
    count(conn, SCRUB_KEY, clips as i64)
}

// The same where nothing that was replaced is in the search index.
pub(crate) fn count_replaced(conn: &Connection) -> rusqlite::Result<()> {
    count(conn, REPLACED_KEY, 1)
}

fn count(conn: &Connection, key: &str, more: i64) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = value + excluded.value",
    )?
    .execute(params![key, more])?;
    Ok(())
}

fn meta(conn: &Connection, key: &str) -> rusqlite::Result<Option<i64>> {
    conn.prepare_cached("SELECT value FROM meta WHERE key = ?1")?
        .query_row([key], |r| r.get(0))
        .optional()
}

// Only a name that `set_aside` gives, and no folder in it: a backup from somebody
// else could otherwise lead to any file, on Windows also on another computer.
pub(crate) fn recovered(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let name: Option<String> = conn
        .prepare_cached("SELECT value FROM meta WHERE key = ?1")?
        .query_row([RECOVERED_KEY], |r| r.get(0))
        .optional()?;
    Ok(name.filter(|name| {
        let path = Path::new(name);
        path.file_name() == Some(path.as_os_str()) && aside_name(path).is_some()
    }))
}

pub(crate) fn set_recovered(conn: &Connection, kept: Option<&Path>) -> rusqlite::Result<()> {
    // `set_aside` gives no name that is not text.
    let name = kept.and_then(|kept| kept.file_name()?.to_str());
    match name {
        Some(name) => set_meta(conn, RECOVERED_KEY, name),
        None => conn
            .execute("DELETE FROM meta WHERE key = ?1", [RECOVERED_KEY])
            .map(drop),
    }
}

pub(crate) fn set_meta(conn: &Connection, key: &str, value: impl ToSql) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
        params![key, value],
    )?;
    Ok(())
}

pub(crate) fn index_clip(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    let seq = conn
        .prepare_cached("SELECT seq FROM clips WHERE id = ?1")?
        .query_row([id], |r| r.get(0))?;
    index_text(conn, seq, &searched_text(conn, id)?)
}

// Takes the text at a place in the list out of the search index. A clean-up is up
// to the caller, if the text is not to be found at another place.
pub(crate) fn unindex(conn: &Connection, seq: i64) -> rusqlite::Result<()> {
    // With a damaged index even preparing this can fail.
    if index_works(conn)?
        && conn
            .prepare_cached("DELETE FROM clip_text WHERE rowid = ?1")?
            .execute([seq])?
            > 0
    {
        count(conn, MARKS_KEY, 1)?;
    }
    Ok(())
}

// What searches find in a clip, read back from the tables, so that the index
// always holds what is stored. No search has the line break between two texts.
fn searched_text(conn: &Connection, id: i64) -> rusqlite::Result<String> {
    let title: Option<String> = conn
        .prepare_cached("SELECT title FROM clips WHERE id = ?1")?
        .query_row([id], |r| r.get(0))?;
    let mut texts = Vec::new();
    let mut add = |head: &[u8], is_files| {
        let seen = searched_texts(head, is_files).into_iter();
        texts.extend(seen.map(|(text, end)| one_space(&one_i(&text[..end]))));
    };
    add(title.unwrap_or_default().as_bytes(), false);
    let mut head = Vec::new();
    let mut blob = None;
    for name in INDEXED_FORMATS {
        let format: Option<i64> = conn
            .prepare_cached(
                "SELECT id FROM formats WHERE clip_id = ?1 AND original = 0 AND name = ?2",
            )?
            .query_row(params![id, name], |r| r.get(0))
            .optional()?;
        let Some(format) = format else {
            continue;
        };
        read_head(conn, &mut blob, format, HEAD_BYTES, &mut head)?;
        add(&head, name == "text/uri-list");
    }
    Ok(texts.join("\n"))
}

fn index_text(conn: &Connection, seq: i64, text: &str) -> rusqlite::Result<()> {
    unindex(conn, seq)?;
    if text.trim().is_empty() || !index_works(conn)? {
        return Ok(());
    }
    conn.prepare_cached("INSERT INTO clip_text (rowid, text) VALUES (?1, ?2)")?
        .execute(params![seq, text])?;
    Ok(())
}

fn next_seq(conn: &Connection) -> rusqlite::Result<i64> {
    // A deleted clip may come back to its old place, so that stays taken.
    conn.prepare_cached(
        "SELECT MAX(
            COALESCE((SELECT MAX(seq) FROM clips WHERE deleted_at IS NULL), 0),
            COALESCE((SELECT MAX(seq) FROM clips WHERE deleted_at IS NOT NULL), 0)
         ) + 1",
    )?
    .query_row([], |r| r.get(0))
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub(crate) fn is_locked(e: &rusqlite::Error) -> bool {
    e.sqlite_error_code() == Some(ErrorCode::DatabaseBusy)
}

pub(crate) fn is_damage(e: &rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
    )
}

// Looks at the file without SQLite, which would copy a log it finds beside the
// file into it.
pub(crate) fn is_plain(path: &Path, may_be_in_use: bool) -> std::io::Result<bool> {
    let file = match File::open(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(true),
        file => file?,
    };
    let mut start = Vec::new();
    let read = (&file)
        .take(PLAIN_START.len() as u64)
        .read_to_end(&mut start);
    // Closing any handle of a file drops every lock this process has on it, and
    // a store may be open on it. That costs one open file for each `open`.
    if cfg!(unix) && may_be_in_use {
        std::mem::forget(file);
    }
    read?;
    Ok(start.is_empty() || start == PLAIN_START)
}

// `is_plain` can still hold a history open that is about to be deleted, and it
// would take up its space until the program ends. A file with a second name is
// also the copy that somebody has made with it, so that one stays as it is.
#[cfg(unix)]
fn free_space(path: &Path) {
    use std::os::unix::fs::MetadataExt;
    if std::fs::symlink_metadata(path).is_ok_and(|file| file.is_file() && file.nlink() == 1)
        && let Ok(file) = File::options().write(true).open(path)
    {
        let _ = file.set_len(0);
    }
}

fn set_aside(path: &Path, why: &str) -> Result<PathBuf, Error> {
    let kept = free_name(path, why);
    if move_history(path, &kept, &ENDINGS)? == 0 {
        return Err(std::io::Error::from(ErrorKind::NotFound).into());
    }
    Ok(kept)
}

// Takes the name that `set_aside` has given a history apart: that of the history,
// why it was set aside, and when.
pub(crate) fn aside_name(kept: &Path) -> Option<(&str, &str, u128)> {
    let (rest, ms) = kept.file_name()?.to_str()?.rsplit_once('-')?;
    let (history, why) = rest.rsplit_once('.')?;
    let known = match why {
        // `free_name` goes on from the last time, so a number that is too long for one
        // must not count.
        "damaged" | "kept" => ms.len() <= TIME_DIGITS,
        // A person can have named a file of their own `before-update-20261226`.
        why => before_update::is_copy(why) && ms.len() == TIME_DIGITS,
    };
    let known = known && !history.is_empty() && ms.bytes().all(|b| b.is_ascii_digit());
    Some((history, why, ms.parse().ok().filter(|_| known)?))
}

// True as well if the file is gone, and only those beside it may be left.
fn is_history(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        file => {
            Ok(file?.is_file() && (with_ending(path, ".key").exists() || is_plain(path, false)?))
        }
    }
}

pub(crate) struct Aside {
    ms: u128,
    pub(crate) on_request: bool,
    pub(crate) path: PathBuf,
}

// Of the histories that were at `path`, the one that was set aside or copied last, if
// `counts` says yes to the reason.
pub(crate) fn last_aside(path: &Path, counts: fn(&str) -> bool) -> std::io::Result<Option<Aside>> {
    let (Some(folder), Some(history)) = (path.parent(), path.file_name().and_then(OsStr::to_str))
    else {
        return Ok(None);
    };
    let files = match std::fs::read_dir(folder) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        files => files?,
    };
    let mut asides = Vec::new();
    for file in files {
        let path = path.with_file_name(file?.file_name());
        if let Some((of, why, ms)) = aside_name(&path)
            && of == history
            && counts(why)
        {
            let on_request = why == "kept";
            asides.push(Aside {
                ms,
                on_request,
                path,
            });
        }
    }
    Ok(asides
        .into_iter()
        .max_by_key(|aside| (aside.ms, !aside.on_request)))
}

// What belongs to a history has to stay when the history itself is missing or
// empty, for example after a crash in the middle of `move_history`. SQLite would
// delete the log, and the key would be taken for one of the new history.
pub(crate) fn keep_leftovers(path: &Path) -> std::io::Result<()> {
    let there = |ending: &&str| with_ending(path, ending).exists();
    let mut left: Vec<&str> = ENDINGS[1..].iter().copied().filter(there).collect();
    if left.is_empty() {
        return Ok(());
    }
    let to = match std::fs::metadata(path) {
        Ok(file) if file.len() > 0 => return Ok(()),
        Ok(_) => {
            // Another process may be creating the history. It has a journal then.
            left.retain(|ending| *ending != "-journal");
            None
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            last_aside(path, |why| !before_update::is_copy(why))?
                .filter(|last| left.iter().all(|ending| belongs_to(last, path, ending)))
        }
        Err(e) => return Err(e),
    };
    let to = to.map_or_else(|| free_name(path, "left"), |last| last.path);
    move_history(path, &to, &left).map(drop)
}

// Whether a crash can have left this file behind while the history was renamed.
// One that was written later belongs to a history that something else removed,
// unless the clock was set back in between. It gets a name of its own then.
fn belongs_to(last: &Aside, path: &Path, ending: &str) -> bool {
    let written = std::fs::metadata(with_ending(path, ending)).and_then(|file| file.modified());
    let before = |at: SystemTime| {
        at.duration_since(UNIX_EPOCH)
            .is_ok_and(|at| at.as_millis() <= last.ms)
    };
    written.is_ok_and(before) && !with_ending(&last.path, ending).exists()
}

// The times tell in which order histories were set aside and copied, so none is before
// one that lies there already. The clock can have been set back.
pub(crate) fn free_name(path: &Path, why: &str) -> PathBuf {
    let there = before_update::asides(path).unwrap_or_default();
    let last = there.iter().filter_map(|aside| aside.made).max();
    let mut ms = now_ms().max(last.map_or(0, |last| last as i64 + 1));
    loop {
        let name = with_ending(path, &format!(".{why}-{ms:0TIME_DIGITS$}"));
        if ENDINGS.iter().all(|e| !with_ending(&name, e).exists()) {
            return name;
        }
        ms += 1;
    }
}

// The files beside the history go with it. The new database would throw away or
// replay a log that belongs to the old one, and without its key file an encrypted
// history is lost. Returns how many files there were.
pub(crate) fn move_history(from: &Path, to: &Path, endings: &[&str]) -> std::io::Result<usize> {
    let mut moved = Vec::new();
    for ending in endings {
        let (old, new) = (with_ending(from, ending), with_ending(to, ending));
        match rename(&old, &new) {
            Ok(()) => moved.push((old, new)),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => {
                for (old, new) in moved {
                    let _ = rename(&new, &old);
                }
                return Err(e);
            }
        }
    }
    Ok(moved.len())
}

// On Windows a virus scanner, for one, can hold a file for a moment.
pub(crate) fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    retry(|| std::fs::rename(from, to).map(Some))
}

pub(crate) fn with_ending(path: &Path, ending: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(ending);
    name.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::functions::FunctionFlags;
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::thread;

    #[test]
    fn the_copy_gets_its_name_when_the_layout_is_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let conn = Connection::open(&path).unwrap();
        let folder = dir.path().to_owned();
        conn.create_scalar_function("look", 0, FunctionFlags::empty(), move |_| {
            let names = std::fs::read_dir(&folder).unwrap();
            let mut names: Vec<_> = names.map(|f| f.unwrap().file_name()).collect();
            names.sort();
            Ok(format!("{names:?}"))
        })
        .unwrap();
        let changes = [
            "CREATE TABLE meta (key, value); CREATE TABLE seen (files)",
            "INSERT INTO seen SELECT look()",
        ];
        migrate(&conn, &changes[..1], None).unwrap();
        let (_, copy) = migrate(&conn, &changes, None).unwrap();
        assert!(copy.unwrap().exists());
        let seen: String = conn
            .query_row("SELECT files FROM seen", [], |r| r.get(0))
            .unwrap();
        // The other is the journal, which this history has in place of a log.
        assert_eq!(seen.matches("before-").count(), 1, "{seen}");
        assert!(seen.contains("before-unfinished-update-"), "{seen}");
    }

    #[test]
    fn an_update_leaves_the_copy_of_a_history_that_was_damaged_in_an_earlier_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let conn = Connection::open(&path).unwrap();
        let changes = ["CREATE TABLE meta (key, value)", "CREATE TABLE more (x)"];
        migrate(&conn, &changes[..1], None).unwrap();
        let [only_good_one, of_this_one] = [5, 7].map(|made| {
            let copy = with_ending(&path, &format!(".before-unfinished-update-{made:013}"));
            std::fs::write(&copy, "").unwrap();
            copy
        });
        std::fs::write(with_ending(&path, ".damaged-6"), "").unwrap();
        migrate(&conn, &changes, None).unwrap();
        assert!(only_good_one.exists() && of_this_one.exists());
    }

    // As a virus scanner does.
    #[test]
    fn a_copy_of_which_a_file_was_taken_away_stops_the_update() {
        for taken in ["", "-wal", ".key"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("clips.db");
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            std::fs::write(with_ending(&path, ".key"), "").unwrap();
            let history = path.clone();
            conn.create_scalar_function("take_away", 0, FunctionFlags::empty(), move |_| {
                let copy = before_update::asides(&history).unwrap().remove(0);
                std::fs::remove_file(with_ending(&copy.path, taken)).unwrap();
                Ok(0)
            })
            .unwrap();
            let changes = [
                "CREATE TABLE seen (files)",
                "INSERT INTO seen SELECT take_away()",
            ];
            migrate(&conn, &changes[..1], None).unwrap();
            let changed = migrate(&conn, &changes, None);
            assert!(matches!(changed, Err(Error::NotCopied(_))), "{taken}");
            assert_eq!(schema_version(&conn, &changes).unwrap(), 1);
            assert!(before_update::asides(&path).unwrap().is_empty(), "{taken}");
        }
    }

    #[test]
    fn a_history_that_cannot_be_moved_whole_stays_where_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("clips.db"), dir.path().join("kept"));
        for ending in ["", "-wal", ".key"] {
            std::fs::write(with_ending(&from, ending), ending).unwrap();
        }
        // The key file is the last to go, and its new name is taken by a folder.
        std::fs::create_dir(with_ending(&to, ".key")).unwrap();

        assert!(move_history(&from, &to, &ENDINGS).is_err());
        for ending in ["", "-wal", ".key"] {
            let there = std::fs::read_to_string(with_ending(&from, ending));
            assert_eq!(there.unwrap(), ending);
        }
        assert!(!to.exists() && !with_ending(&to, "-wal").exists());
    }

    #[test]
    fn a_folder_that_cannot_be_read_is_not_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(last_aside(&file.join("clips.db"), |_| true).is_err());
        let missing = last_aside(&dir.path().join("missing/clips.db"), |_| true);
        assert!(missing.unwrap().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn a_history_that_somebody_holds_for_a_moment_is_still_moved() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        drop(Store::open(&path).unwrap());
        // Others can read it meanwhile, but not give it another name.
        let mut hold = std::fs::OpenOptions::new();
        let held = hold.read(true).share_mode(1).open(&path).unwrap();
        let letting_go = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            drop(held);
        });
        let kept = Store::set_aside(&path).unwrap();
        letting_go.join().unwrap();
        assert!(kept.exists() && !path.exists());
    }

    #[test]
    fn copying_the_log_empties_the_cache_of_the_drive() {
        let store = Store::in_memory().unwrap();
        let on: i64 = store
            .conn
            .query_row("PRAGMA checkpoint_fullfsync", [], |r| r.get(0))
            .unwrap();
        assert_eq!(on, 1);
    }

    #[test]
    fn small_clips_are_overwritten_after_a_large_one_could_not_be_deleted() {
        let mut store = Store::in_memory().unwrap();
        let mut large = numbered(1);
        large.formats[0].data = vec![b' '; LARGE_CLIP_BYTES as usize + 1];
        store.add(&large).unwrap();
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER damaged BEFORE DELETE ON formats
                 BEGIN SELECT RAISE(ABORT, 'no'); END",
            )
            .unwrap();
        assert!(store.delete_now(&[ClipId(1)]).is_err());
        let on: i64 = store
            .conn
            .query_row("PRAGMA secure_delete", [], |r| r.get(0))
            .unwrap();
        assert_eq!(on, 1);
    }

    #[test]
    fn two_starts_at_once_make_one_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let first = Connection::open(&path).unwrap();
        first
            .execute_batch("PRAGMA auto_vacuum = INCREMENTAL; PRAGMA journal_mode = WAL;")
            .unwrap();
        // The first start is in the middle of making the tables.
        first.execute_batch("BEGIN IMMEDIATE").unwrap();
        for sql in MIGRATIONS {
            first.execute_batch(sql).unwrap();
        }
        let version = MIGRATIONS.len() as i64;
        first.pragma_update(None, "user_version", version).unwrap();
        let second = thread::spawn(move || {
            let mut conn = Connection::open(&path).unwrap();
            conn.busy_handler(Some(wait_for_lock)).unwrap();
            migrate(&conn, MIGRATIONS, None)
        });
        thread::sleep(Duration::from_millis(200));
        first.execute_batch("COMMIT").unwrap();
        let second = second.join().unwrap();
        assert!(second.is_ok(), "{second:?}");
    }

    fn numbered(i: i64) -> Capture {
        let word = i.wrapping_mul(0x9e37_79b9_7f4a_7c15_u64 as i64);
        let text = format!("filler {i} {}", format!("{word:x} ").repeat(20));
        Capture {
            formats: vec![Format {
                name: "text/plain".into(),
                data: text.into(),
            }],
            source_app: None,
            at: i,
            origin: Origin::default(),
        }
    }

    // Clip 1 was deleted and cleaned up, so the index is one large segment.
    fn store_with_one_segment(path: &Path) -> Store {
        let mut store = Store::open(path).unwrap().store;
        for i in 1..=600 {
            store.add(&numbered(i)).unwrap();
        }
        store.delete_now(&[ClipId(1)]).unwrap();
        clean_up_without_a_rebuild(&mut store);
        store
    }

    fn clean_up_without_a_rebuild(store: &mut Store) {
        for _ in 0..5000 {
            let done = store.compact(200).unwrap() == CleanUp::Done;
            let state = meta(&store.conn, REINDEX_KEY).unwrap();
            assert!(state.is_none_or(|s| s == INDEX_FILLED), "taken for damaged");
            if done {
                return;
            }
        }
        panic!("the clean-up never ends");
    }

    // Copies the history at every commit of a clean-up, as a crash would leave
    // it, and goes on from each copy.
    fn crash_at_every_commit(path: &Path, mut store: Store) {
        let copies = tempfile::tempdir().unwrap();
        let (from, to) = (path.to_owned(), copies.path().to_owned());
        let mut commits = 0;
        let hook = move || {
            let copy = to.join(format!("{commits}.db"));
            commits += 1;
            for ending in ["", "-wal"] {
                std::fs::copy(with_ending(&from, ending), with_ending(&copy, ending)).unwrap();
            }
            false
        };
        store.conn.commit_hook(Some(hook)).unwrap();
        clean_up_without_a_rebuild(&mut store);
        store.conn.commit_hook(None::<fn() -> bool>).unwrap();

        let mut tried = 0;
        while let copy = copies.path().join(format!("{tried}.db"))
            && copy.exists()
        {
            clean_up_without_a_rebuild(&mut Store::open(&copy).unwrap().store);
            tried += 1;
        }
        assert!(tried > 10, "{tried} commits");
    }

    #[test]
    fn a_crash_in_a_clean_up_does_not_cost_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = store_with_one_segment(&path);
        store.delete_now(&[ClipId(2)]).unwrap();
        crash_at_every_commit(&path, store);
    }

    #[test]
    fn a_crash_after_a_rebuild_does_not_cost_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = store_with_one_segment(&path);
        set_meta(&store.conn, REINDEX_KEY, INDEX_DAMAGED).unwrap();
        store.delete_now(&[ClipId(2)]).unwrap();
        while meta(&store.conn, REINDEX_KEY).unwrap() != Some(INDEX_FILLED) {
            store.compact(200).unwrap();
        }
        // Until the index is one segment. Then one more clip goes.
        store.delete_now(&[ClipId(500)]).unwrap();
        while store.index_has_deleted_text().unwrap() {
            store.compact(200).unwrap();
        }
        store.delete_now(&[ClipId(400)]).unwrap();
        crash_at_every_commit(&path, store);
    }

    #[test]
    fn a_delete_after_the_count_was_read_does_not_cost_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = store_with_one_segment(&dir.path().join("clips.db"));
        store.delete_now(&[ClipId(2)]).unwrap();
        let pending = meta(&store.conn, SCRUB_KEY).unwrap();
        while store.index_has_deleted_text().unwrap() {
            store.compact(200).unwrap();
        }
        assert_eq!(meta(&store.conn, REWRITTEN_KEY).unwrap(), pending);
        // Another connection can do this once a step has read the count.
        store.delete_now(&[ClipId(300)]).unwrap();
        store.scrub_step(pending.unwrap()).unwrap();
        clean_up_without_a_rebuild(&mut store);
    }

    #[test]
    fn a_build_that_knows_only_the_first_layout_refuses_a_newer_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        drop(Store::open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        let err = migrate(&conn, &MIGRATIONS[..1], None).unwrap_err();
        assert!(
            matches!(err, Error::NewerSchema { found, supported: 1 } if found > 1),
            "{err}"
        );
    }

    #[test]
    fn a_failed_step_leaves_the_wait_for_locks_on() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        for allowed in [0, 1] {
            let mut store = Store::open(&path).unwrap().store;
            count_deleted(&store.conn, 1).unwrap();
            let mut seen = 0;
            let fail_later = move |ctx: AuthContext<'_>| match ctx.action {
                AuthAction::Pragma {
                    pragma_name: "wal_autocheckpoint",
                    ..
                } => {
                    seen += 1;
                    if seen > allowed {
                        Authorization::Deny
                    } else {
                        Authorization::Allow
                    }
                }
                _ => Authorization::Allow,
            };
            store.conn.authorizer(Some(fail_later)).unwrap();
            assert!(store.compact(10).is_err());
            store
                .conn
                .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
                .unwrap();

            let other = Connection::open(&path).unwrap();
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            let writer = thread::spawn(move || {
                thread::sleep(Duration::from_millis(100));
                other.execute_batch("COMMIT").unwrap();
            });
            let waited = store.touch(ClipId(1), 1);
            writer.join().unwrap();
            assert!(waited.is_ok(), "after {allowed}: {waited:?}");
        }
    }

    #[test]
    fn an_index_that_another_connection_found_damaged_is_no_damaged_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = Store::open(&path).unwrap().store;
        let fail = |store: &Store| {
            let corrupt = rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT);
            let failed = store.write(|_| -> Result<(), Error> {
                Err(rusqlite::Error::SqliteFailure(corrupt, None).into())
            });
            assert!(failed.is_err());
        };
        // Runs once the lock is free, before `write` looks at the index again.
        let other = Connection::open(&path).unwrap();
        let mark = move || mark_index_damaged(&other).unwrap();
        store.conn.rollback_hook(Some(mark)).unwrap();
        fail(&store);
        assert!(!store.index_is_whole().unwrap());
        assert!(!store.is_damaged().unwrap());

        // Now the index is out of use from the start.
        store.conn.rollback_hook(None::<fn()>).unwrap();
        fail(&store);
        assert!(store.is_damaged().unwrap());
    }

    #[test]
    fn only_damage_to_the_index_puts_it_out_of_use() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = Store::open(&path).unwrap().store;
        let group = store.add_group(None, "a").unwrap().0;
        for sql in [
            "INSERT INTO formats (clip_id, name, data) VALUES (99, 'a', '')".to_string(),
            format!("INSERT INTO clip_groups (id, name) VALUES ({group}, 'b')"),
            "INSERT INTO clip_groups (name) VALUES (NULL)".to_string(),
        ] {
            let failed = store.write(|tx| Ok(tx.execute(&sql, [])?));
            assert!(matches!(failed, Err(Error::Db(e))
                if e.sqlite_error_code() == Some(ErrorCode::ConstraintViolation)));
            assert!(store.index_is_whole().unwrap(), "{sql}");
            assert!(!store.is_damaged().unwrap(), "{sql}");
        }

        let mut add = |text: &str| {
            let formats = vec![plain_text(text)];
            let copied = Capture {
                formats,
                source_app: None,
                at: 1,
                origin: Origin::default(),
            };
            store.add(&copied).unwrap();
            store.index_is_whole().unwrap()
        };
        // With an old list of its segments the index takes one number twice.
        let side = Connection::open(&path).unwrap();
        let list = "FROM clip_text_data WHERE id = 10";
        let old: Vec<u8> = side
            .query_row(&format!("SELECT block {list}"), [], |r| r.get(0))
            .unwrap();
        assert!(add("one"));
        side.execute("UPDATE clip_text_data SET block = ?1 WHERE id = 10", [old])
            .unwrap();
        assert!(!add("two"));
        assert_eq!(store.recent(10, None).unwrap().len(), 2);
        assert!(!store.is_damaged().unwrap());
    }
}
