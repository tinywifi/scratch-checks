//! Reads clips out of a Ditto database, always from a private copy of it.

mod convert;

use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, ErrorCode, MAIN_DB, OpenFlags, Row};
use tempfile::TempDir;

use crate::archive::{MAX_FORMATS, MAX_GROUP_LEVELS};
use crate::limit::{LIMIT, retry, within};
use crate::{Capture, Format, Origin};
pub use crate::{Incoming, Skipped};

// The largest clip the store accepts by default.
const MAX_CLIP_BYTES: usize = 64 << 20;
// Windows allows 255 characters, and Ditto's text is UTF-16.
const MAX_NAME_BYTES: usize = 510;
pub(crate) const TOO_LARGE: &str = "it is too large";
pub(crate) const TOO_DEEP: &str = "it is in too many groups inside each other";
const LABEL_CHARS: usize = 60;

// How the folder of a private copy begins, the last one in older versions.
const FOLDER_PREFIXES: [&str; 2] = ["hoardling-copy-", "hoardling-ditto-"];
// The file in it that is locked while the copy is needed.
const IN_USE: &str = "in-use";

// Bytes of a database that the slowest disk reads in a second.
const SLOWEST: u64 = 16 << 20;

const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";
// The files a SQLite database can consist of, as endings of its path.
const PARTS: [&str; 3] = ["", "-wal", "-journal"];

const MAIN_COLUMNS: [&str; 6] = [
    "lID",
    "lDate",
    "mText",
    "lDontAutoDelete",
    "bIsGroup",
    "lParentID",
];
const DATA_COLUMNS: [&str; 4] = ["lID", "lParentID", "strClipBoardFormat", "ooData"];

#[derive(Debug)]
pub enum DittoError {
    NotDitto,
    Encrypted,
    UnknownVersion,
    Io(io::Error),
    Damaged(String),
    TooSlow,
}

impl fmt::Display for DittoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotDitto => write!(f, "not a Ditto database"),
            Self::Encrypted => write!(f, "the file is encrypted"),
            Self::UnknownVersion => {
                write!(
                    f,
                    "the database is from a Ditto version this app doesn't know"
                )
            }
            Self::Io(e) => write!(f, "{e}"),
            Self::Damaged(detail) => write!(f, "the database is damaged: {detail}"),
            Self::TooSlow => write!(f, "checking the database took too long"),
        }
    }
}

impl std::error::Error for DittoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for DittoError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<rusqlite::Error> for DittoError {
    fn from(e: rusqlite::Error) -> Self {
        match e.sqlite_error_code() {
            // Trouble with this machine, not with the file.
            Some(
                ErrorCode::DiskFull
                | ErrorCode::SystemIoFailure
                | ErrorCode::CannotOpen
                | ErrorCode::PermissionDenied
                | ErrorCode::OutOfMemory,
            ) => Self::Io(io::Error::other(e)),
            Some(ErrorCode::OperationInterrupted) => Self::TooSlow,
            _ => Self::Damaged(e.to_string()),
        }
    }
}

/// Databases found where Ditto keeps them by default. A portable Ditto, or one
/// told to use another folder, has to be picked by hand.
pub fn usual_places() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let folder = |name| std::env::var_os(name).map(PathBuf::from);
        places_in(folder("APPDATA"), folder("LOCALAPPDATA"))
    }
    #[cfg(not(windows))]
    Vec::new()
}

#[cfg(any(windows, test))]
fn places_in(roaming: Option<PathBuf>, local: Option<PathBuf>) -> Vec<PathBuf> {
    let installed = roaming.map(|folder| folder.join("Ditto").join("Ditto.db"));
    // The Store build has a package folder whose full name isn't fixed.
    let in_package: PathBuf = ["LocalCache", "Local", "Ditto_WindowsApp", "Ditto.db"]
        .iter()
        .collect();
    let packages = local.and_then(|folder| fs::read_dir(folder.join("Packages")).ok());
    let from_store = packages
        .into_iter()
        .flatten()
        .flatten()
        .map(|package| package.path().join(&in_package));
    installed
        .into_iter()
        .chain(from_store)
        .filter(|path| path.is_file())
        .collect()
}

#[derive(Debug)]
struct Group {
    name: String,
    parent: i64,
}

#[derive(Debug)]
pub struct DittoDb {
    // Declared before the folder: Windows can't remove a file that is open.
    conn: Connection,
    _folder: PrivateFolder,
    clips: u64,
    groups: HashMap<i64, Group>,
    quick_paste: &'static str,
    /// Stands in for a missing date, in Unix milliseconds.
    file_date: i64,
}

/// A database that cannot be checked in time is [`DittoError::TooSlow`]. The time
/// grows with the file, so that this never happens to a sound one.
pub fn open(path: &Path) -> Result<DittoDb, DittoError> {
    open_within(LIMIT, path)
}

fn open_within(limit: Duration, path: &Path) -> Result<DittoDb, DittoError> {
    let (head, meta) = retry(|| read_head(path).map(Some))?;
    check_head(&head, meta.len())?;
    let changed = meta.modified()?;
    let (folder, copy) = private_copy(path)?;

    // Writable, because SQLite has to work a leftover log or journal into the copy.
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(&copy, flags)?;
    let limit = limit + Duration::from_secs(meta.len() / SLOWEST);
    let (clips, groups, has_quick_paste) = within(&mut conn, limit, look)??;
    Ok(DittoDb {
        groups,
        clips,
        quick_paste: if has_quick_paste {
            "QuickPasteText"
        } else {
            "NULL"
        },
        file_date: changed
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64),
        conn,
        _folder: folder,
    })
}

/// The number of clips, the groups, and whether there is a column for quick paste texts.
fn look(conn: &Connection) -> Result<(u64, HashMap<i64, Group>, bool), DittoError> {
    conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA temp_store = MEMORY;")?;
    let main = columns(conn, "Main")?;
    let data = columns(conn, "Data")?;
    if main.is_empty() || data.is_empty() {
        return Err(DittoError::NotDitto);
    }
    let has = |found: &[String], name: &str| found.iter().any(|c| c.eq_ignore_ascii_case(name));
    if !MAIN_COLUMNS.iter().all(|name| has(&main, name))
        || !DATA_COLUMNS.iter().all(|name| has(&data, name))
    {
        return Err(DittoError::UnknownVersion);
    }

    // The check would work out the formulas in a table, which can take hours.
    // Conditions can be left out. Computed columns can't, and Ditto has none in
    // the two tables that are read. The others are not looked at.
    let computed: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_xinfo('Main') WHERE hidden = 2
             UNION ALL SELECT 1 FROM pragma_table_xinfo('Data') WHERE hidden = 2)",
        [],
        |r| r.get(0),
    )?;
    if computed {
        return Err(DittoError::UnknownVersion);
    }
    conn.execute_batch("PRAGMA ignore_check_constraints = ON")?;
    for table in ["Main", "Data"] {
        let check = format!("PRAGMA quick_check({table})");
        let verdict: String = conn.query_row(&check, [], |r| r.get(0))?;
        if verdict != "ok" {
            return Err(DittoError::Damaged(verdict));
        }
    }

    let clips: i64 = conn.query_row(
        "SELECT count(*) FROM Main WHERE ifnull(bIsGroup, 0) = 0",
        [],
        |r| r.get(0),
    )?;
    Ok((
        clips.unsigned_abs(),
        read_groups(conn)?,
        has(&main, "QuickPasteText"),
    ))
}

fn read_head(path: &Path) -> io::Result<(Vec<u8>, Metadata)> {
    let file = File::open(path)?;
    let meta = file.metadata()?;
    let mut head = Vec::new();
    file.take(4096).read_to_end(&mut head)?;
    Ok((head, meta))
}

fn check_head(head: &[u8], file_len: u64) -> Result<(), DittoError> {
    if head.starts_with(SQLITE_MAGIC) {
        return Ok(());
    }
    let mut seen = [false; 256];
    head.iter().for_each(|b| seen[usize::from(*b)] = true);
    let noise = seen.iter().filter(|s| **s).count() > 200;
    // An encrypted SQLite file is whole pages of noise. A compressed file is
    // noise too, but seldom fills its last page.
    if noise && file_len.is_multiple_of(512) {
        Err(DittoError::Encrypted)
    } else {
        Err(DittoError::NotDitto)
    }
}

/// Copies a database that another program may have open, with a log or journal
/// beside it, to where nobody else can read it.
pub(crate) fn private_copy(path: &Path) -> io::Result<(PrivateFolder, PathBuf)> {
    let folder = PrivateFolder::new()?;
    let copy = folder.dir.path().join("copy.db");
    settle(|| stamp(path), || copy_parts(path, &copy))?;
    Ok((folder, copy))
}

#[derive(Debug)]
pub(crate) struct PrivateFolder {
    // Locked for as long as the folder is in use. Declared before it: Windows can't
    // remove a file that is open.
    _in_use: File,
    dir: TempDir,
}

impl PrivateFolder {
    fn new() -> io::Result<PrivateFolder> {
        let mut builder = tempfile::Builder::new();
        builder.prefix(FOLDER_PREFIXES[0]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let mut dir = Err(io::ErrorKind::NotFound.into());
        for place in private_places()? {
            clear_abandoned(&place, SystemTime::now());
            if dir.is_err() {
                dir = builder.tempdir_in(&place);
            }
        }
        let dir = dir?;
        let in_use = File::create(dir.path().join(IN_USE))?;
        // Another program can hold it for as long as it takes to look. Where a drive
        // offers no locks, nobody else gets one either, and that keeps the folder too.
        let _ = in_use.lock();
        Ok(PrivateFolder {
            _in_use: in_use,
            dir,
        })
    }
}

#[cfg(unix)]
fn private_places() -> io::Result<Vec<PathBuf>> {
    Ok(vec![std::env::temp_dir()])
}

// Windows keeps other users out of the profile. %TEMP% is normally inside it, but
// may have been moved to a folder everyone can read.
#[cfg(windows)]
fn private_places() -> io::Result<Vec<PathBuf>> {
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("there is no private folder for the copy"))?;
    Ok(vec![local.join("Temp"), local])
}

// Removes the copies of programs that were killed. They can hold a whole history that
// anybody with this account can read.
fn clear_abandoned(place: &Path, now: SystemTime) {
    let Ok(files) = fs::read_dir(place) else {
        return;
    };
    for file in files.flatten() {
        let name = file.file_name();
        let name = name.to_string_lossy();
        if FOLDER_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
            && file.file_type().is_ok_and(|kind| kind.is_dir())
            && is_abandoned(&file.path(), now)
        {
            let _ = fs::remove_dir_all(file.path());
        }
    }
}

fn is_abandoned(folder: &Path, now: SystemTime) -> bool {
    let rests = match File::open(folder.join(IN_USE)) {
        Ok(in_use) if in_use.try_lock().is_err() => return false,
        // Another program can be about to lock the one that it has just made.
        Ok(_) => Duration::from_secs(60),
        // An older version makes none, and may be reading its copy right now.
        Err(e) if e.kind() == io::ErrorKind::NotFound => Duration::from_secs(24 * 60 * 60),
        Err(_) => return false,
    };
    fs::metadata(folder)
        .and_then(|folder| folder.modified())
        .is_ok_and(|changed| now.duration_since(changed).is_ok_and(|age| age > rests))
}

fn part(db: &Path, ending: &str) -> PathBuf {
    let mut path = OsString::from(db);
    path.push(ending);
    path.into()
}

fn copy_parts(from: &Path, to: &Path) -> io::Result<()> {
    for ending in PARTS {
        let target = part(to, ending);
        match File::open(part(from, ending)) {
            Ok(mut source) => {
                io::copy(&mut source, &mut File::create(target)?)?;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound && !ending.is_empty() => {
                // An earlier try may have copied one that is gone by now.
                if target.exists() {
                    fs::remove_file(target)?;
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[derive(PartialEq)]
struct Part {
    len: u64,
    modified: SystemTime,
    // The database keeps a change counter here and the log a number for each
    // time it starts over. They move even when size and time don't.
    head: Vec<u8>,
}

fn stamp(db: &Path) -> io::Result<Vec<Option<Part>>> {
    let look = |ending| {
        let file = match File::open(part(db, ending)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            opened => opened?,
        };
        let meta = file.metadata()?;
        let mut head = Vec::new();
        file.take(100).read_to_end(&mut head)?;
        Ok(Some(Part {
            len: meta.len(),
            modified: meta.modified()?,
            head,
        }))
    };
    PARTS.into_iter().map(look).collect()
}

// Copies until nothing moved during the copy.
fn settle<T: PartialEq>(
    mut look: impl FnMut() -> io::Result<T>,
    mut copy: impl FnMut() -> io::Result<()>,
) -> io::Result<()> {
    retry(|| {
        let before = look()?;
        copy()?;
        Ok((look()? == before).then_some(()))
    })
}

// Empty unless there is an ordinary table of that name.
fn columns(conn: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    conn.prepare(
        "SELECT c.name FROM sqlite_schema s, pragma_table_info(s.name) c
         WHERE s.type = 'table' AND s.rootpage > 0 AND s.name = ?1 COLLATE NOCASE",
    )?
    .query_map([table], |r| r.get(0))?
    .collect()
}

fn read_groups(conn: &Connection) -> rusqlite::Result<HashMap<i64, Group>> {
    conn.prepare(&format!(
        "SELECT lID, {}, CAST(lParentID AS INTEGER)
         FROM Main WHERE ifnull(bIsGroup, 0) <> 0",
        start_of("mText")
    ))?
    .query_map([], |r| {
        let mut name = text(r, 1)?;
        if name.trim().is_empty() {
            name = "Unnamed group".to_string();
        }
        let parent = r.get::<_, Option<i64>>(2)?.unwrap_or(-1);
        Ok((r.get(0)?, Group { name, parent }))
    })?
    .collect()
}

// SQL for the start of a text. The size is looked at first, since SQLite would
// load all of an oversized one just to shorten it.
fn start_of(column: &str) -> String {
    format!("substr(CASE WHEN octet_length({column}) <= 65536 THEN {column} END, 1, 2000)")
}

// Ditto cuts labels at 500 UTF-16 units, sometimes inside a character, so this
// can't insist on valid text.
fn text(row: &Row<'_>, column: usize) -> rusqlite::Result<String> {
    Ok(match row.get_ref(column)? {
        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
        _ => String::new(),
    })
}

// The name of a format and why it can't be used.
type Unusable<'a> = (&'a str, &'static str);

struct Stored {
    id: i64,
    name: String,
    has_data: bool,
}

impl DittoDb {
    /// How many clips there are, counting those that will be skipped.
    pub fn len(&self) -> u64 {
        self.clips
    }

    pub fn is_empty(&self) -> bool {
        self.clips == 0
    }

    /// Hands over one clip at a time, until `each` returns false. An error means
    /// that clips are missing, so whatever was made of the earlier ones has to
    /// be undone. When only some formats of a clip are unusable, each of those is
    /// reported as skipped just before the clip itself.
    pub fn clips(
        &mut self,
        mut each: impl FnMut(Result<Incoming, Skipped>) -> bool,
    ) -> Result<(), DittoError> {
        let mut query = self.conn.prepare(&format!(
            "SELECT lID, CAST(lDate AS INTEGER), {},
                 ifnull(lDontAutoDelete, 0) <> 0, CAST(lParentID AS INTEGER), {}
             FROM Main WHERE ifnull(bIsGroup, 0) = 0 ORDER BY lID",
            start_of("mText"),
            start_of(self.quick_paste)
        ))?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let label = text(row, 2)?;
            let what = short(&label, "a clip without a name");
            let stored = self.stored(row.get(0)?)?;
            let (formats, skipped) = self.formats(&stored)?;
            if formats.is_empty() {
                let why = skipped.first().map_or("nothing is stored for it", |s| s.1);
                if !each(Err(Skipped { what, why })) {
                    return Ok(());
                }
                continue;
            }
            for (name, why) in skipped {
                let what = format!("{} in \"{what}\"", short(name, "a format"));
                if !each(Err(Skipped { what, why })) {
                    return Ok(());
                }
            }
            let seconds: Option<i64> = row.get(1)?;
            let capture = Capture {
                formats,
                source_app: None,
                // Date zero would make the clip expire at once.
                at: seconds
                    .filter(|s| *s > 0)
                    .and_then(|s| s.checked_mul(1000))
                    .unwrap_or(self.file_date),
                origin: Origin::default(),
            };
            let title = if is_automatic(&label, &capture, &stored) {
                text(row, 5)?
            } else {
                label
            };
            let title = title.trim();
            let group = self.group_path(row.get::<_, Option<i64>>(4)?.unwrap_or(-1));
            if group.len() > MAX_GROUP_LEVELS {
                let why = TOO_DEEP;
                if !each(Err(Skipped { what, why })) {
                    return Ok(());
                }
                continue;
            }
            let incoming = Incoming {
                capture,
                group,
                keep: row.get(3)?,
                title: (!title.is_empty()).then(|| title.to_string()),
                app_name: None,
            };
            if !each(Ok(incoming)) {
                return Ok(());
            }
        }
        Ok(())
    }

    // One more than the limit, so that the rest can be reported.
    fn stored(&self, clip: i64) -> rusqlite::Result<Vec<Stored>> {
        let mut query = self.conn.prepare_cached(&format!(
            "SELECT lID, CASE WHEN octet_length(strClipBoardFormat) <= {MAX_NAME_BYTES}
                 THEN strClipBoardFormat END, typeof(ooData) = 'blob'
             FROM Data WHERE lParentID = ?1 ORDER BY lID LIMIT {}",
            MAX_FORMATS + 1
        ))?;
        let mut stored: Vec<Stored> = query
            .query_map([clip], |r| {
                Ok(Stored {
                    id: r.get(0)?,
                    name: text(r, 1)?,
                    has_data: r.get(2)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        stored.sort_by_key(|s| (convert::rank(&s.name), s.id));
        Ok(stored)
    }

    fn formats<'a>(
        &self,
        stored: &'a [Stored],
    ) -> rusqlite::Result<(Vec<Format>, Vec<Unusable<'a>>)> {
        let mut formats: Vec<Format> = Vec::new();
        let mut skipped = Vec::new();
        let mut room = MAX_CLIP_BYTES;
        for Stored { id, name, has_data } in stored.iter().take(MAX_FORMATS) {
            let target = convert::name(name);
            if formats.iter().any(|f| f.name == target) {
                continue;
            }
            let loaded = if *has_data {
                self.load(*id, convert::max_bytes(name))?.ok_or(TOO_LARGE)
            } else {
                Err("it is empty")
            };
            match loaded.and_then(|data| convert::data(name, data)) {
                Ok(data) if data.len() > room => skipped.push((name.as_str(), TOO_LARGE)),
                Ok(data) => {
                    room -= data.len();
                    formats.push(Format { name: target, data });
                }
                Err(why) => skipped.push((name.as_str(), why)),
            }
        }
        if stored.len() > MAX_FORMATS {
            skipped.push(("other formats", "there are too many"));
        }
        Ok((formats, skipped))
    }

    // Nothing if it is larger than `max`. The size has to come from the opened
    // data: `lID` need not be the row number in a file Ditto didn't write.
    fn load(&self, id: i64, max: usize) -> rusqlite::Result<Option<Vec<u8>>> {
        let blob = self.conn.blob_open(MAIN_DB, c"Data", c"ooData", id, true)?;
        if blob.len() > max {
            return Ok(None);
        }
        let mut data = vec![0; blob.len()];
        blob.read_at_exact(&mut data, 0)?;
        Ok(Some(data))
    }

    // A parent that is missing ends the path, and so does one already in it. One of
    // more than `MAX_GROUP_LEVELS` names is not the whole path.
    fn group_path(&self, mut id: i64) -> Vec<String> {
        let mut seen = Vec::new();
        let mut path = Vec::new();
        while let Some(group) = self.groups.get(&id)
            && !seen.contains(&id)
            && path.len() <= MAX_GROUP_LEVELS
        {
            seen.push(id);
            path.push(group.name.clone());
            id = group.parent;
        }
        path.reverse();
        path
    }
}

// Ditto shows the start of the text, the name of a format or the list of files
// until somebody types a title over it.
fn is_automatic(label: &str, capture: &Capture, stored: &[Stored]) -> bool {
    let visible = |s: &str| -> Vec<char> { s.chars().filter(|c| !c.is_whitespace()).collect() };
    let label = visible(label.trim_end_matches(char::REPLACEMENT_CHARACTER));
    let starts_text = capture.text().is_some_and(|text| {
        let mut text = text.chars().filter(|c| !c.is_whitespace());
        label.iter().all(|c| text.next() == Some(*c))
    });
    label.is_empty()
        || starts_text
        || stored.iter().any(|s| {
            visible(&s.name) == label
                || (s.name == "CF_HDROP" && label.starts_with(&visible("Copied File")))
        })
}

fn short(label: &str, nameless: &str) -> String {
    let line = label.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return nameless.to_string();
    }
    match line.char_indices().nth(LABEL_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_again_until_nothing_moves() {
        let mut looks = [1, 2, 2, 3, 3, 3].into_iter();
        let mut copies = 0;
        settle(
            || Ok(looks.next()),
            || {
                copies += 1;
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(copies, 3);
    }

    #[test]
    fn gives_up_on_a_file_that_never_rests() {
        let mut looks = 0;
        let mut copies = 0;
        let error = settle(
            || {
                looks += 1;
                Ok(looks)
            },
            || {
                copies += 1;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ResourceBusy);
        assert_eq!(copies, crate::limit::TRIES);
    }

    #[test]
    fn an_endless_list_of_tables_is_given_up() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.db");
        Connection::open(&path)
            .and_then(|db| db.execute_batch("CREATE TABLE Main(x); CREATE TABLE Data(x);"))
            .unwrap();
        crate::limit::tests::make_endless(&path);
        let started = std::time::Instant::now();
        let given_up = open_within(Duration::from_millis(200), &path);
        assert!(matches!(given_up, Err(DittoError::TooSlow)), "{given_up:?}");
        assert!(started.elapsed() < LIMIT);
    }

    #[test]
    fn a_large_file_gets_more_time() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.db");
        let [main, data] = [&MAIN_COLUMNS[..], &DATA_COLUMNS[..]].map(|c| c.join(", "));
        let db = Connection::open(&path).unwrap();
        db.execute_batch(&format!(
            "CREATE TABLE Main({main}); CREATE TABLE Data({data});
             INSERT INTO Data(ooData) VALUES (zeroblob({}));
             WITH RECURSIVE n(i) AS (VALUES (1) UNION ALL SELECT i + 1 FROM n WHERE i < 9999)
             INSERT INTO Main(lID) SELECT i FROM n;",
            3 * SLOWEST
        ))
        .unwrap();
        drop(db);
        assert!(open_within(Duration::ZERO, &path).is_ok());
    }

    #[test]
    fn a_save_shows_even_when_size_and_time_stay_the_same() {
        for mode in ["DELETE", "WAL"] {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join("a.db");
            let db = Connection::open(&path).unwrap();
            db.pragma_update(None, "journal_mode", mode).unwrap();
            db.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);")
                .unwrap();
            // After this the next save starts the log again from its beginning.
            db.execute_batch("PRAGMA wal_checkpoint").unwrap();
            let look = || {
                for ending in PARTS {
                    if let Ok(file) = File::options().write(true).open(part(&path, ending)) {
                        file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
                    }
                }
                let sizes = PARTS.map(|e| fs::metadata(part(&path, e)).map_or(0, |m| m.len()));
                (sizes, stamp(&path).unwrap())
            };
            let before = look();
            assert!(before == look(), "{mode}");
            db.execute_batch("UPDATE t SET x = 2").unwrap();
            let after = look();
            assert_eq!(before.0, after.0, "{mode}");
            assert!(before.1 != after.1, "{mode}");
        }
    }

    #[test]
    fn copies_of_programs_that_were_killed_are_cleared_away() {
        let place = tempfile::tempdir().unwrap();
        let folder = |name: &str, in_use: bool| {
            let folder = place.path().join(name);
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("copy.db"), "a whole history").unwrap();
            in_use.then(|| File::create(folder.join(IN_USE)).unwrap())
        };
        drop(folder("hoardling-copy-killed", true));
        folder("hoardling-ditto-older-version", false);
        folder("hoardling-notes", false);
        fs::write(place.path().join("hoardling-copy-file"), "").unwrap();
        let living = folder("hoardling-copy-living", true).unwrap();
        living.lock().unwrap();
        let left_after = |minutes: u64| {
            let now = SystemTime::now() + Duration::from_secs(minutes * 60);
            clear_abandoned(place.path(), now);
            let mut left: Vec<String> = fs::read_dir(place.path())
                .unwrap()
                .map(|file| file.unwrap().file_name().into_string().unwrap())
                .collect();
            left.sort();
            left
        };
        let mut all = vec![
            "hoardling-copy-file",
            "hoardling-copy-killed",
            "hoardling-copy-living",
            "hoardling-ditto-older-version",
            "hoardling-notes",
        ];
        assert_eq!(left_after(0), all);
        all.remove(1);
        assert_eq!(left_after(2), all);
        assert_eq!(left_after(23 * 60), all);
        all.remove(2);
        assert_eq!(left_after(25 * 60), all);
        drop(living);
        all.remove(1);
        assert_eq!(left_after(25 * 60), all);
    }

    #[test]
    fn a_new_copy_clears_the_abandoned_ones_away() {
        let mut options = File::options();
        #[cfg(unix)]
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_FLAG_BACKUP_SEMANTICS, without which Windows opens no folder.
            options.write(true).custom_flags(0x0200_0000);
        }
        let abandoned: Vec<TempDir> = private_places()
            .unwrap()
            .into_iter()
            .map(|place| {
                let mut builder = tempfile::Builder::new();
                let folder = builder
                    .prefix(FOLDER_PREFIXES[0])
                    .tempdir_in(place)
                    .unwrap();
                File::create(folder.path().join(IN_USE)).unwrap();
                let an_hour_ago = SystemTime::now() - Duration::from_secs(3600);
                let opened = options.open(folder.path()).unwrap();
                opened.set_modified(an_hour_ago).unwrap();
                folder
            })
            .collect();
        PrivateFolder::new().unwrap();
        for folder in abandoned {
            assert!(!folder.path().exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_with_the_name_of_a_copy_leads_nowhere() {
        let place = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join("mine"), "").unwrap();
        let link = place.path().join("hoardling-copy-link");
        std::os::unix::fs::symlink(other.path(), &link).unwrap();
        clear_abandoned(
            place.path(),
            SystemTime::now() + Duration::from_secs(1 << 20),
        );
        assert!(link.exists() && other.path().join("mine").exists());
    }

    #[test]
    fn a_folder_in_use_is_kept_by_the_next_one() {
        let one = PrivateFolder::new().unwrap();
        let far = SystemTime::now() + Duration::from_secs(1 << 20);
        assert!(!is_abandoned(one.dir.path(), far));
        let path = one.dir.path().to_owned();
        drop(one);
        assert!(!path.exists());
    }

    #[test]
    fn finds_installed_and_store_databases() {
        let base = tempfile::tempdir().unwrap();
        let roaming = base.path().join("Roaming");
        let local = base.path().join("Local");
        assert!(places_in(Some(roaming.clone()), Some(local.clone())).is_empty());
        assert!(places_in(None, None).is_empty());

        let installed = roaming.join("Ditto");
        let store = local.join("Packages/1234.Ditto_x/LocalCache/Local/Ditto_WindowsApp");
        fs::create_dir_all(local.join("Packages/Other")).unwrap();
        for folder in [&installed, &store] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("Ditto.db"), "").unwrap();
        }
        assert_eq!(
            places_in(Some(roaming), Some(local)),
            [installed.join("Ditto.db"), store.join("Ditto.db")]
        );
    }
}
