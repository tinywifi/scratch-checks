//! Encrypting the history file. The database has a random key, and `<history>.key` beside it
//! holds that key wrapped with the password, and with the login or with what sees the person
//! (Touch ID, Windows Hello) if the user wants that too.
//!
//! Turning encryption on or off writes a second file and swaps it in. The store has to be closed
//! for that, and `clean_up` has to run before every opening, because it finishes or undoes a
//! change that was interrupted.
use crate::before_update;
use crate::store::Error;
use argon2::{Algorithm, Argon2, Block, Params, Version};
use chacha20poly1305::aead::{AeadInOut, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rusqlite::{Connection, ErrorCode, OpenFlags, ffi};
use std::ffi::CStr;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use unicode_normalization::UnicodeNormalization;
use zeroize::{Zeroize, Zeroizing};

const PLAIN_HEADER: [u8; 16] = *b"SQLite format 3\0";
const KEY_FILE_HEADER: &str = "hoardling-key 1";
// The file has a few hundred bytes. Anything much larger was not written here.
const KEY_FILE_MAX_BYTES: u64 = 64 * 1024;
const LOGIN_MAX_BYTES: usize = 16 * 1024;
// In the file a byte takes two, so both lines at their longest still leave room for the rest.
const PRESENCE_MAX_BYTES: usize = 8 * 1024;

// Argon2id with the memory in KiB, the passes and the lanes.
const MEMORY: u32 = 64 * 1024;
const PASSES: u32 = 3;
const LANES: u32 = 1;
// A key file from elsewhere must not make the program reserve gigabytes or run for minutes.
const MEMORY_MAX: u32 = 256 * 1024;
const PASSES_MAX: u32 = 16;
const LANES_MAX: u32 = 4;

#[derive(Debug)]
pub enum LockError {
    Db(rusqlite::Error),
    Io(io::Error),
    WrongPassword,
    /// The key from the login, or from `presence`, belongs to another history, or to an earlier
    /// encryption of this one.
    WrongKey,
    /// The key belongs to the key file, but not to the history, for example after one of them came
    /// back from a backup. Damage at the beginning of the history looks the same, so only the user
    /// can decide what happens to the file.
    KeyDoesNotFit,
    KeyFileMissing,
    KeyFileDamaged,
    /// The new file is not a full copy of the history. The history was left as it is.
    CopyFailed,
    /// Another Hoardling, or another thread, is changing the encryption or the key file, restores a
    /// backup or cleans up. Nothing was done here. It is worth another try after a moment.
    InUse,
    /// A program has the history open.
    Busy,
    /// A second file does not fit on the drive.
    DriveFull,
    /// A part of the history cannot be read, or its search index is broken.
    Damaged,
    /// The name of the history leads to a file in another place.
    OnlyALink,
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LockError::Db(e) => write!(f, "database error: {e}"),
            LockError::Io(e) => write!(f, "file error: {e}"),
            LockError::WrongPassword => write!(f, "the password is wrong"),
            LockError::WrongKey => write!(f, "the kept key does not fit this history"),
            LockError::KeyDoesNotFit => write!(
                f,
                "the key does not fit the history, or the beginning of the history is damaged"
            ),
            LockError::KeyFileMissing => write!(f, "the key file of the history is missing"),
            LockError::KeyFileDamaged => write!(f, "the key file of the history is damaged"),
            LockError::CopyFailed => write!(f, "the history could not be copied completely"),
            LockError::InUse => write!(f, "another Hoardling is working on the history"),
            LockError::Busy => write!(f, "another program has the history open"),
            LockError::DriveFull => write!(f, "the drive is full"),
            LockError::Damaged => write!(f, "the history is damaged"),
            LockError::OnlyALink => write!(f, "the history is only a link"),
        }
    }
}

impl std::error::Error for LockError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            LockError::Db(e) => Some(e),
            LockError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for LockError {
    fn from(e: rusqlite::Error) -> Self {
        // While SQLCipher copies, an error keeps its message and loses its code.
        let says = |words: &str| e.to_string().contains(words);
        match e.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => LockError::Busy,
            Some(ErrorCode::DiskFull) => LockError::DriveFull,
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => LockError::Damaged,
            _ if says("disk is full") => LockError::DriveFull,
            _ if says("malformed") => LockError::Damaged,
            _ => LockError::Db(e),
        }
    }
}

impl From<io::Error> for LockError {
    fn from(e: io::Error) -> Self {
        use io::ErrorKind::{FileTooLarge, QuotaExceeded, StorageFull};
        match e.kind() {
            StorageFull | QuotaExceeded | FileTooLarge => LockError::DriveFull,
            _ => LockError::Io(e),
        }
    }
}

/// The key of a database. It cannot be printed. It stays in one place in memory, which is wiped
/// at the end. What `check` hashes is not wiped.
pub struct DbKey(Box<[u8; 32]>);

impl Drop for DbKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl DbKey {
    fn random() -> io::Result<DbKey> {
        let mut key = DbKey(Box::new([0; 32]));
        random(&mut *key.0)?;
        Ok(key)
    }

    fn from_bytes(bytes: &[u8]) -> Option<DbKey> {
        let mut key = DbKey(Box::new([0; 32]));
        if bytes.len() != key.0.len() {
            return None;
        }
        key.0.copy_from_slice(bytes);
        Some(key)
    }

    /// Only for the two `guard` in hoardling-sys, which hand it to the login or to `presence`.
    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Has to be the first thing that happens on the connection. Also reads the first page,
    /// because a key that does not fit would otherwise look like damage later on.
    pub fn apply(&self, conn: &Connection) -> Result<(), LockError> {
        self.apply_to(conn, c"main")?;
        match conn.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(())) {
            Err(e) if e.sqlite_error_code() == Some(ErrorCode::NotADatabase) => {
                Err(LockError::KeyDoesNotFit)
            }
            read => Ok(read?),
        }
    }

    // Not `PRAGMA key`, because its text would be part of an error message.
    fn apply_to(&self, conn: &Connection, database: &CStr) -> Result<(), LockError> {
        // Written this way, SQLCipher takes the 64 digits as the key and not as a password.
        let mut literal = Zeroizing::new([0u8; 67]);
        literal[..2].copy_from_slice(b"x'");
        for (two, byte) in literal[2..66]
            .as_chunks_mut()
            .0
            .iter_mut()
            .zip(self.0.iter())
        {
            *two = [HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 15)]];
        }
        literal[66] = b'\'';
        let code = unsafe {
            ffi::sqlite3_key_v2(
                conn.handle(),
                database.as_ptr(),
                literal.as_ptr().cast(),
                literal.len() as i32,
            )
        };
        if code != ffi::SQLITE_OK {
            return Err(sqlite_error(code));
        }
        // SQLCipher 5 will write another format unless it is told otherwise.
        let name = database.to_string_lossy();
        Ok(conn.execute_batch(&format!("PRAGMA {name}.cipher_compatibility = 4"))?)
    }

    // Tells whether a key belongs to a key file, without telling anything about the key.
    fn check(&self) -> String {
        let mut mark = blake3::Hasher::new_derive_key("Hoardling 2025 history key check");
        mark.update(&self.0[..]);
        hex(mark.finalize().as_bytes())
    }
}

fn sqlite_error(code: i32) -> LockError {
    rusqlite::Error::SqliteFailure(ffi::Error::new(code), None).into()
}

/// What there is to open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Found {
    /// A readable history, or neither a history nor a key. No key is needed, also not for a new
    /// history.
    Plain,
    Encrypted,
    /// A key file, but the history is gone or its beginning is damaged. A new one has to be
    /// started with the key from this file. Without it, clips would be saved readable from now
    /// on, and nobody would have asked for that.
    KeyOnly,
}

/// Reads this from the first bytes of the file, never from a setting. A file that is missing or
/// starts with zeros, as after a power cut, does not count as encrypted.
///
/// Not while this program has the history open: on Linux and macOS, SQLite loses its locks on a
/// file as soon as the program closes the file anywhere.
pub fn is_encrypted(db: &Path) -> io::Result<bool> {
    Ok(header(db)?.is_some_and(|h| h != PLAIN_HEADER && h != [0; 16]))
}

fn is_plain(db: &Path) -> io::Result<bool> {
    Ok(header(db)? == Some(PLAIN_HEADER))
}

fn header(db: &Path) -> io::Result<Option<[u8; 16]>> {
    let mut head = [0; 16];
    match File::open(db).and_then(|mut f| f.read_exact(&mut head)) {
        Ok(()) => Ok(Some(head)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// Takes about half a second and 64 MB, on purpose.
pub fn unlock(db: &Path, password: &str) -> Result<DbKey, LockError> {
    let file = KeyFile::read(db)?;
    unwrap(
        file.find("password").ok_or(LockError::KeyFileDamaged)?,
        password,
    )
}

/// `key` is what `unguard` in hoardling-sys made of `login_blob` or `presence_blob`.
pub fn unlock_with_login(db: &Path, key: &[u8]) -> Result<DbKey, LockError> {
    let key = DbKey::from_bytes(key).ok_or(LockError::WrongKey)?;
    KeyFile::read(db)?.confirm(&key)?;
    Ok(key)
}

/// What `guard::guard` in hoardling-sys returned, if the history can be unlocked with the login.
pub fn login_blob(db: &Path) -> Result<Option<Vec<u8>>, LockError> {
    blob(db, "login")
}

pub fn set_login_blob(db: &Path, blob: Option<&[u8]>) -> Result<(), LockError> {
    set_blob(db, "login", blob, LOGIN_MAX_BYTES)
}

/// What `presence::guard` in hoardling-sys returned, if the history can be unlocked with Touch ID
/// or Windows Hello.
pub fn presence_blob(db: &Path) -> Result<Option<Vec<u8>>, LockError> {
    blob(db, "presence")
}

pub fn set_presence_blob(db: &Path, blob: Option<&[u8]>) -> Result<(), LockError> {
    set_blob(db, "presence", blob, PRESENCE_MAX_BYTES)
}

fn blob(db: &Path, name: &str) -> Result<Option<Vec<u8>>, LockError> {
    let file = KeyFile::read(db)?;
    file.find(name)
        .map(|blob| unhex(blob).ok_or(LockError::KeyFileDamaged))
        .transpose()
}

/// Whether the password in the key file is undamaged, also if only the login was used to unlock.
/// `change_password` repairs it.
pub fn check_key_file(db: &Path) -> Result<(), LockError> {
    let file = KeyFile::read(db)?;
    let sound = file
        .find("password")
        .and_then(|line| line.rsplit_once(' '))
        .is_some_and(|(line, sum)| sum == checksum(line));
    sound.then_some(()).ok_or(LockError::KeyFileDamaged)
}

fn set_blob(db: &Path, name: &str, blob: Option<&[u8]>, max: usize) -> Result<(), LockError> {
    if blob.is_some_and(|b| b.is_empty() || b.len() > max) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    }
    let _alone = alone(db)?;
    let mut file = KeyFile::read(db)?;
    file.set(name, blob.map(hex));
    file.write_all(db, name)
}

/// Rewrites the key file, and those of the copies from before an update. The key itself stays, so
/// whoever has an old copy of the key file from elsewhere, for example from a backup, and the old
/// password can still open the history.
///
/// After an error, the new password can already be the valid one, because the file is flushed once
/// more after it took its place. `unlock` tells which one it is. If that says the new one, all the
/// others have it, too.
pub fn change_password(db: &Path, key: &DbKey, password: &str) -> Result<(), LockError> {
    let _alone = alone(db)?;
    let mut file = KeyFile::read(db)?;
    file.confirm(key)?;
    file.set("password", Some(wrap(key, password)?));
    file.write_all(db, "password")
}

/// Needs a closed history and free space for a second one. If it fails, the old history is still
/// there and the password was not set.
///
/// The plain file is overwritten and deleted at the end, and so is a readable copy from before an
/// update. `plain_copy` tells if that worked.
pub fn encrypt(db: &Path, password: &str) -> Result<DbKey, LockError> {
    let _alone = alone(db)?;
    finish_or_undo(db)?;
    // Encrypting twice would replace the only key file that opens the history.
    if !is_plain(db)? {
        return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
    }
    // The change would replace the link, and leave the readable history where it leads to.
    if !is_ordinary(db) {
        return Err(LockError::OnlyALink);
    }
    let key = DbKey::random()?;
    let mut file = KeyFile(vec![KEY_FILE_HEADER.into()]);
    file.set("check", Some(key.check()));
    file.set("password", Some(wrap(&key, password)?));
    // A key file that is here already can be the only one of a history that was moved away.
    let present = beside(db, ".key");
    if present.try_exists()? {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        fs::rename(present, beside(db, &format!(".key.old-{ms}")))?;
    }
    file.write(db)?;
    switch(db, None, Some(&key))?;
    Ok(key)
}

/// Needs a closed history and free space for a second one. If it fails, the old history is still
/// there.
pub fn decrypt(db: &Path, key: &DbKey) -> Result<(), LockError> {
    let _alone = alone(db)?;
    finish_or_undo(db)?;
    switch(db, Some(key), None)
}

/// A readable copy beside the encrypted history that could not be deleted, for example because
/// another program has it open. To be asked after `encrypt`, after a `decrypt` that failed, and
/// after every `clean_up` that does not say `Plain`, which has tried again to delete it. One from
/// before an update goes only when the store has opened the history with its key.
///
/// It can also be a readable history that was set aside. That one goes only with
/// `Store::delete_set_aside`.
///
/// Does not open the history itself, see `is_encrypted`, so that may be open.
pub fn plain_copy(db: &Path) -> Option<PathBuf> {
    // Without a key file the history was never encrypted, and its beginning is damaged.
    let encrypted = KeyFile::read(db).is_ok();
    // This leaves out a log that was found without its history, `*.left-*-wal`. It can be readable.
    let mut asides = before_update::asides(db).unwrap_or_default();
    asides.retain(|_| encrypted);
    [".old", ".new"]
        .map(|suffix| beside(db, suffix))
        .into_iter()
        .chain(asides.into_iter().map(|aside| aside.path))
        .find(|copy| is_plain(copy).unwrap_or(true))
}

fn switch(db: &Path, from: Option<&DbKey>, to: Option<&DbKey>) -> Result<(), LockError> {
    if let Err(e) = copy(db, from, to).and_then(|conn| swap(db, conn)) {
        // The first error is the one that says what went wrong.
        let _ = finish_or_undo(db);
        if let Some(key) = to
            && is_plain(db).unwrap_or(false)
            && KeyFile::read(db).is_ok_and(|file| file.confirm(key).is_ok())
        {
            let _ = remove(&beside(db, ".key"));
        }
        return Err(e);
    }
    step(5);
    // The new history is in place, so nothing from here on may count as a failure.
    let _ = finish_or_undo(db);
    if to.is_some() {
        let _ = open(db, to).map(|conn| delete_readable_copies(&conn));
    }
    Ok(())
}

/// Finishes or undoes what an interrupted change or an interrupted [`restore`](crate::restore)
/// left, and tells what there is to open. Has to run before every opening, or a history that lost
/// its name on a drive without hard links would be taken for a new one. After an error, the history
/// must not be opened. Never while this program has it open, see `is_encrypted`.
pub fn clean_up(db: &Path) -> Result<Found, LockError> {
    let _alone = alone(db)?;
    // With an `.old` the change came last, and that file can be the history.
    if !beside(db, ".old").try_exists()? {
        crate::transfer::finish(db)?;
    }
    clean_up_alone(db)
}

// Only while `alone` holds.
pub(crate) fn clean_up_alone(db: &Path) -> Result<Found, LockError> {
    finish_or_undo(db)?;
    Ok(if is_encrypted(db)? {
        Found::Encrypted
    } else if !is_plain(db)? && beside(db, ".key").try_exists()? {
        Found::KeyOnly
    } else {
        Found::Plain
    })
}

// Keeps other Hoardlings away until the returned value is dropped. The file itself stays for
// ever, because after deleting it two of them could each lock a file of their own.
//
// Some network drives offer no locks. There it goes on without one, and two Hoardlings at the same
// moment can undo each other's work.
pub(crate) fn alone(db: &Path) -> Result<Option<impl Sized>, LockError> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    let file = match private(&mut options).open(beside(db, ".lock")) {
        // There is no folder yet, so there is nothing to work on.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        file => file?,
    };
    match hold_lock(file) {
        Ok(lock) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Err(LockError::InUse),
        Err(TryLockError::Error(_)) => Ok(None),
    }
}

/// `File::try_lock`, with the lock ending when the returned value is dropped.
pub fn hold_lock(file: File) -> Result<impl Deref<Target = File>, TryLockError> {
    file.try_lock()?;
    Ok(Lock(file))
}

struct Lock(File);

impl Deref for Lock {
    type Target = File;

    fn deref(&self) -> &File {
        &self.0
    }
}

// Unlocks by name: a program that another thread is starting holds a copy of the handle for a
// moment, and closing ours alone would leave the lock taken.
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn finish_or_undo(db: &Path) -> Result<(), LockError> {
    let old = beside(db, ".old");
    let is_history = |path: &Path| Ok::<_, io::Error>(is_plain(path)? || is_encrypted(path)?);
    if !is_history(db)? && is_ordinary(&old) && is_history(&old)? {
        fs::rename(&old, db)?;
    }
    // Files that cannot be deleted now are tried again the next time.
    let _ = delete_leftovers(db, &old);
    Ok(())
}

fn delete_leftovers(db: &Path, old: &Path) -> io::Result<()> {
    let _ = remove(&beside(db, ".key-new"));
    let new = beside(db, ".new");
    if [&new, old]
        .map(fs::symlink_metadata)
        .iter()
        .all(Result::is_err)
    {
        return Ok(());
    }
    let (plain, encrypted) = (is_plain(db)?, is_encrypted(db)?);
    // The new history never went live, whatever state it is in.
    let new_is_gone = discard(&new, !plain);
    if plain || encrypted {
        settle(db)?;
    }
    if plain {
        remove(&beside(db, ".key"))?;
    }
    // Before the swap, `.old` is the live file under a second name. But then both are readable or
    // both are encrypted, so this never overwrites a history that is in use.
    discard(old, !plain)?;
    settle_folder(db);
    new_is_gone
}

/// Deletes the copies from before an update that are also from before the encryption. Only where a
/// key has opened the history: without that its beginning may be damaged, and such a copy can be
/// all that is left.
pub(crate) fn delete_readable_copies(conn: &Connection) -> Result<(), Error> {
    let mut copies = before_update::deletable(conn)?;
    copies.retain(|copy| copy.made.is_none() || is_plain(&copy.path).unwrap_or(false));
    let removed = copies.iter().map(|copy| {
        discard(&copy.path, true)?;
        let log = beside(&copy.path, "-wal");
        if is_ordinary(&log) {
            // As in `discard`.
            let _ = overwrite(&log);
        }
        before_update::remove(&copy.path)
    });
    // One that is stuck does not keep the others.
    Ok(removed.fold(Ok(()), io::Result::and)?)
}

fn discard(path: &Path, readable_is_secret: bool) -> io::Result<()> {
    if readable_is_secret && is_ordinary(path) && is_plain(path).unwrap_or(false) {
        // Fails on some full drives, where deleting still works.
        let _ = overwrite(path);
    }
    remove(path)
}

// Behind a link can be a file of another program.
fn is_ordinary(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

// Writes a complete copy as `.new` and checks it. Returns the old history, which is still locked.
fn copy(db: &Path, from: Option<&DbKey>, to: Option<&DbKey>) -> Result<Connection, LockError> {
    let new = beside(db, ".new");
    let new_name = new
        .to_str()
        .ok_or(io::ErrorKind::InvalidInput)
        .map_err(io::Error::from)?;
    // Stays open and locked until the new file takes over, or a clip that another program adds in
    // between would be lost. Nothing else here may open the history in that time: on Linux and
    // macOS the lock ends as soon as this program closes the file anywhere.
    let conn = open(db, from)?;
    conn.execute_batch("PRAGMA main.locking_mode = EXCLUSIVE")?;
    // A log beside the new file would be replayed into it, so it has to be gone, not only empty.
    let mode: String = conn.query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))?;
    if mode != "delete" {
        return Err(LockError::Busy);
    }
    // Changes nothing, but as a write it takes the lock in every mode. It also takes over a
    // journal that a crash left here, with a readable page, so that closing deletes it.
    let version: i64 = conn.query_row("PRAGMA main.user_version", [], |r| r.get(0))?;
    conn.execute_batch(&format!("PRAGMA main.user_version = {version}"))?;
    step(1);
    create(&new)?;
    conn.execute("ATTACH ?1 AS new KEY ''", [new_name])?;
    if let Some(key) = to {
        key.apply_to(&conn, c"new")?;
    }
    // The copy is worthless until it is complete, so it needs no journal.
    conn.execute_batch(
        "PRAGMA new.journal_mode = OFF;
         PRAGMA new.synchronous = OFF;
         PRAGMA new.auto_vacuum = INCREMENTAL;",
    )?;
    #[cfg(test)]
    if FAULTS.get().full_disk {
        conn.execute_batch("PRAGMA new.max_page_count = 20")?;
    }
    conn.query_row("SELECT sqlcipher_export('new')", [], |_| Ok(()))?;
    conn.execute_batch(&format!("PRAGMA new.user_version = {version}; DETACH new;"))?;
    step(2);

    let copied = open(&new, to)?;
    if !is_sound(&copied)? || contents(&copied)? != contents(&conn)? {
        // Trying again does not help if the copy only took over what is broken in the history.
        return Err(if is_sound(&conn)? {
            LockError::CopyFailed
        } else {
            LockError::Damaged
        });
    }
    copied.close().map_err(|(_, e)| e)?;
    // Encrypted without its key file, the history would be lost.
    if let Some(key) = to {
        KeyFile::read(db)?.confirm(key)?;
    }
    settle(&new)?;
    step(3);
    Ok(conn)
}

// The second rename is the only step that counts. Before it the old history is in use, after it
// the new one.
fn swap(db: &Path, conn: Connection) -> Result<(), LockError> {
    // Windows does not rename an open file, so there the lock ends here. A clip that another
    // program adds between this and the last rename is lost.
    #[cfg(windows)]
    conn.close().map_err(|(_, e)| e)?;
    let old = beside(db, ".old");
    // A second name, so that the old file can still be overwritten after the swap. exFAT has no
    // hard links. There the history has no name for a moment, and `clean_up` gives it back.
    if hard_link(db, &old).is_err() {
        fs::rename(db, &old)?;
    }
    step(4);
    fs::rename(beside(db, ".new"), db)?;
    #[cfg(not(windows))]
    drop(conn);
    Ok(())
}

fn open(db: &Path, key: Option<&DbKey>) -> Result<Connection, LockError> {
    // Without CREATE, so that a missing history is an error and not an empty one.
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db, flags)?;
    if let Some(key) = key {
        key.apply(&conn)?;
    }
    Ok(conn)
}

fn is_sound(conn: &Connection) -> rusqlite::Result<bool> {
    let state: String = conn.query_row("PRAGMA main.quick_check", [], |r| r.get(0))?;
    Ok(state == "ok")
}

type Entry = (String, String, i64);

// Everything in the database by name, with its definition and the number of rows.
fn contents(conn: &Connection) -> rusqlite::Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = conn
        .prepare(
            "SELECT name, coalesce(sql, ''), type = 'table' AND rootpage > 0
             FROM main.sqlite_schema WHERE name NOT GLOB 'sqlite_*' ORDER BY type, name",
        )?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (name, _, rows) in entries.iter_mut().filter(|e| e.2 == 1) {
        let sql = format!(
            "SELECT count(*) FROM main.\"{}\"",
            name.replace('"', "\"\"")
        );
        *rows = conn.query_row(&sql, [], |r| r.get(0))?;
    }
    Ok(entries)
}

// One line for each way to unlock, and one that recognises the key.
struct KeyFile(Vec<String>);

impl KeyFile {
    fn read(db: &Path) -> Result<KeyFile, LockError> {
        let file = File::open(beside(db, ".key")).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => LockError::KeyFileMissing,
            _ => LockError::Io(e),
        })?;
        let mut bytes = Vec::new();
        file.take(KEY_FILE_MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > KEY_FILE_MAX_BYTES {
            return Err(LockError::KeyFileDamaged);
        }
        // A damaged byte must not stop the ways to unlock that are in the other lines.
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<String> = text.lines().map(Into::into).collect();
        if lines.first().is_none_or(|l| l != KEY_FILE_HEADER) {
            return Err(LockError::KeyFileDamaged);
        }
        Ok(KeyFile(lines))
    }

    fn find(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
    }

    fn set(&mut self, name: &str, value: Option<String>) {
        self.0.retain(|l| l.split(' ').next() != Some(name));
        self.0.extend(value.map(|v| format!("{name} {v}")));
    }

    fn confirm(&self, key: &DbKey) -> Result<(), LockError> {
        match self.find("check") {
            Some(check) if check == key.check() => Ok(()),
            _ => Err(LockError::WrongKey),
        }
    }

    // Also beside all of this history that was set aside or copied. They have the same key, so an
    // old password that opens one of them opens the history of today. This comes last: after an
    // error or a crash the old password counts, and nobody takes it for changed.
    //
    // They get only the line called `name`, which has changed. Another one can be damaged here
    // and sound there, and be the last way in.
    fn write_all(&self, db: &Path, name: &str) -> Result<(), LockError> {
        let check = self.find("check");
        for aside in before_update::asides(db)? {
            match KeyFile::read(&aside.path) {
                Ok(mut its) if check.is_some() && its.find("check") == check => {
                    its.set(name, self.find(name).map(Into::into));
                    its.write(&aside.path)?;
                }
                Err(LockError::Io(e)) => return Err(e.into()),
                _ => {}
            }
        }
        self.write(db)
    }

    fn write(&self, db: &Path) -> Result<(), LockError> {
        let (new, key) = (beside(db, ".key-new"), beside(db, ".key"));
        let written = (|| {
            remove(&new)?;
            create(&new)?.write_all(format!("{}\n", self.0.join("\n")).as_bytes())?;
            settle(&new)?;
            fs::rename(&new, &key)?;
            settle(&key)
        })();
        if written.is_err() {
            let _ = remove(&new);
        }
        Ok(written?)
    }
}

// The settings, the salt, the nonce, the encrypted key, its tag and a checksum. The tag covers
// the settings too, and tells a wrong password from a damaged database, which SQLCipher cannot.
fn wrap(key: &DbKey, password: &str) -> Result<String, LockError> {
    let (mut salt, mut nonce) = ([0; 16], [0; 24]);
    random(&mut salt)?;
    random(&mut nonce)?;
    let settings = format!("{MEMORY} {PASSES} {LANES} {}", hex(&salt));
    let stretched = stretch(password, &salt, [MEMORY, PASSES, LANES])?;
    let mut wrapped = key.0.clone();
    let tag = XChaCha20Poly1305::new((&*stretched.0).into())
        .encrypt_inout_detached(
            &XNonce::from(nonce),
            settings.as_bytes(),
            wrapped.as_mut_slice().into(),
        )
        .map_err(|_| io::Error::other("the key could not be wrapped"))?;
    let line = format!(
        "{settings} {} {} {}",
        hex(&nonce),
        hex(&wrapped[..]),
        hex(&tag)
    );
    Ok(format!("{line} {}", checksum(&line)))
}

// Anybody can compute it. It is only there to tell a damaged file from a wrong password.
fn checksum(line: &str) -> String {
    hex(&blake3::hash(line.as_bytes()).as_bytes()[..8])
}

fn unwrap(line: &str, password: &str) -> Result<DbKey, LockError> {
    let parsed = || {
        let (line, sum) = line.rsplit_once(' ')?;
        if sum != checksum(line) {
            return None;
        }
        let [memory, passes, lanes, salt, nonce, wrapped, tag] =
            line.split(' ').collect::<Vec<_>>()[..]
        else {
            return None;
        };
        let within = |text: &str, least: u32, most: u32| {
            text.parse().ok().filter(|n| (least..=most).contains(n))
        };
        // Below what is written here, somebody has made the password easier to guess.
        let cost = [
            within(memory, MEMORY, MEMORY_MAX)?,
            within(passes, PASSES, PASSES_MAX)?,
            within(lanes, LANES, LANES_MAX)?,
        ];
        let settings = format!("{memory} {passes} {lanes} {salt}");
        let key = DbKey(Box::new(bytes(wrapped)?));
        Some((
            settings,
            cost,
            bytes::<16>(salt)?,
            bytes::<24>(nonce)?,
            key,
            bytes::<16>(tag)?,
        ))
    };
    let (settings, cost, salt, nonce, mut key, tag) = parsed().ok_or(LockError::KeyFileDamaged)?;
    XChaCha20Poly1305::new((&*stretch(password, &salt, cost)?.0).into())
        .decrypt_inout_detached(
            &XNonce::from(nonce),
            settings.as_bytes(),
            key.0.as_mut_slice().into(),
            &tag.into(),
        )
        .map_err(|_| LockError::WrongPassword)?;
    Ok(key)
}

fn bytes<const N: usize>(text: &str) -> Option<[u8; N]> {
    unhex(text)?.try_into().ok()
}

// The result is the key around the key of the history.
fn stretch(
    password: &str,
    salt: &[u8],
    [memory, passes, lanes]: [u32; 3],
) -> Result<DbKey, LockError> {
    // An accented letter can be typed as one character or as two, depending on the system. The
    // text can grow threefold, and must not leave copies behind while it does. The few characters
    // that `nfc` holds at a time are not wiped.
    let mut composed = Zeroizing::new(String::with_capacity(password.len() * 3));
    composed.extend(password.nfc());
    let mut out = DbKey(Box::new([0; 32]));
    let params = Params::new(memory, passes, lanes, Some(out.0.len())).map_err(io::Error::other)?;
    // Its last blocks are enough to compute the result, and `hash_password_into` leaves them.
    let mut blocks = Zeroizing::new(Vec::new());
    blocks
        .try_reserve_exact(params.block_count())
        .map_err(io::Error::other)?;
    blocks.resize(params.block_count(), Block::default());
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into_with_memory(composed.as_bytes(), salt, &mut *out.0, &mut *blocks)
        .map_err(io::Error::other)?;
    Ok(out)
}

// Leaves the header for the deletion, so that `clean_up` still knows the file for a plain one
// if it is interrupted here.
fn overwrite(path: &Path) -> io::Result<()> {
    #[cfg(test)]
    if FAULTS.get().full_disk {
        return Err(io::ErrorKind::StorageFull.into());
    }
    let mut file = OpenOptions::new().write(true).open(path)?;
    let zeros = vec![0; 1 << 20];
    let mut left = file.metadata()?.len().saturating_sub(16);
    file.seek(SeekFrom::Start(16))?;
    while left > 0 {
        let n = left.min(zeros.len() as u64);
        file.write_all(&zeros[..n as usize])?;
        left -= n;
        step(6);
    }
    file.sync_all()
}

// Also makes the name of the file last: overwriting the old history before the swap is safely on
// disk could lose both in a power cut.
pub(crate) fn settle(path: &Path) -> io::Result<()> {
    OpenOptions::new().write(true).open(path)?.sync_all()?;
    settle_folder(path);
    Ok(())
}

// Windows cannot flush a folder. Flushing the file has to do there.
pub(crate) fn settle_folder(file: &Path) {
    #[cfg(unix)]
    if let Some(folder) = file.parent().and_then(|f| File::open(f).ok()) {
        let _ = folder.sync_all();
    }
    #[cfg(not(unix))]
    let _ = file;
}

fn hard_link(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(test)]
    if FAULTS.get().no_links {
        return Err(io::ErrorKind::Unsupported.into());
    }
    fs::hard_link(from, to)
}

// Never through a link that somebody has put there.
pub(crate) fn create(path: &Path) -> io::Result<File> {
    private(OpenOptions::new().write(true).create_new(true)).open(path)
}

// Nobody else may open the file, not even before anything is in it. On Windows it has the rights
// that its folder hands down, also if the history had others.
fn private(options: &mut OpenOptions) -> &OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

fn beside(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

pub(crate) fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

fn random(out: &mut [u8]) -> io::Result<()> {
    getrandom::fill(out).map_err(|_| io::Error::other("the system gave no random numbers"))
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn hex(bytes: &[u8]) -> String {
    let digits = bytes.iter().flat_map(|b| [b >> 4, b & 15]);
    digits.map(|d| char::from(HEX[usize::from(d)])).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let digit = |c: &u8| char::from(*c).to_digit(16).map(|d| d as u8);
    let (pairs, []) = text.as_bytes().as_chunks::<2>() else {
        return None;
    };
    pairs
        .iter()
        .map(|[a, b]| Some(digit(a)? << 4 | digit(b)?))
        .collect()
}

// What a test makes go wrong.
#[cfg(test)]
#[derive(Clone, Copy)]
struct Faults {
    crash_at: u8,
    no_links: bool,
    full_disk: bool,
}

#[cfg(test)]
thread_local! {
    static FAULTS: std::cell::Cell<Faults> = const {
        std::cell::Cell::new(Faults { crash_at: 0, no_links: false, full_disk: false })
    };
    static MEANWHILE: std::cell::RefCell<Box<dyn Fn(u8)>> = std::cell::RefCell::new(Box::new(|_| {}));
}

// A test does something here that comes from another program, or unwinds, so that nothing after it
// runs, as in a crash.
fn step(_at: u8) {
    #[cfg(test)]
    {
        MEANWHILE.with_borrow(|run| run(_at));
        if FAULTS.get().crash_at == _at {
            std::panic::resume_unwind(Box::new(_at));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::rc::Rc;
    use std::time::Duration;

    const CLIPS: i64 = 300;

    fn with<T>(faults: Faults, run: impl FnOnce() -> T) -> T {
        let before = FAULTS.replace(faults);
        let result = run();
        FAULTS.set(before);
        result
    }

    const FINE: Faults = Faults {
        crash_at: 0,
        no_links: false,
        full_disk: false,
    };

    // Runs `other` at every step of a change.
    fn meanwhile<T>(other: impl Fn(u8) + 'static, run: impl FnOnce() -> T) -> T {
        MEANWHILE.set(Box::new(other));
        let result = run();
        MEANWHILE.set(Box::new(|_| {}));
        result
    }

    fn history(folder: &Path) -> PathBuf {
        let db = folder.join("h.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(&format!(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE clips (id INTEGER PRIMARY KEY, data BLOB);
             CREATE VIRTUAL TABLE clip_text USING fts5(text, content='', tokenize='trigram');
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {CLIPS})
             INSERT INTO clips SELECT i, randomblob(2000) FROM n;
             INSERT INTO clip_text (rowid, text) SELECT id, 'clip ' || id || ' text' FROM clips;"
        ))
        .unwrap();
        db
    }

    fn encrypted(folder: &Path) -> (PathBuf, DbKey) {
        let db = history(folder);
        let key = DbKey::random().unwrap();
        write_check(&db, &key);
        switch(&db, None, Some(&key)).unwrap();
        (db, key)
    }

    // A key file without a password, because stretching one takes half a second.
    fn write_check(db: &Path, key: &DbKey) {
        KeyFile(vec![
            KEY_FILE_HEADER.into(),
            format!("check {}", key.check()),
        ])
        .write(db)
        .unwrap();
    }

    fn assert_whole(db: &Path, key: Option<&DbKey>) {
        assert_eq!(is_encrypted(db).unwrap(), key.is_some());
        let conn = open(db, key).unwrap();
        let number = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(number("SELECT count(*) FROM clips"), CLIPS);
        assert_eq!(
            number("SELECT rowid FROM clip_text WHERE clip_text MATCH '\"clip 77 \"'"),
            77
        );
    }

    // Without the lock file, which is always there.
    fn files(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| !name.ends_with(".lock"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn interrupted_change_keeps_a_working_file() {
        for (on, no_links, crash_at) in [true, false]
            .into_iter()
            .flat_map(|on| [true, false].map(|links| (on, links)))
            .flat_map(|(on, links)| (1..=6).map(move |at| (on, links, at)))
        {
            let case = format!("on: {on}, no links: {no_links}, step {crash_at}");
            let dir = tempfile::tempdir().unwrap();
            let (db, key) = if on {
                let db = history(dir.path());
                let key = DbKey::random().unwrap();
                write_check(&db, &key);
                (db, key)
            } else {
                encrypted(dir.path())
            };
            let (from, to) = if on {
                (None, Some(&key))
            } else {
                (Some(&key), None)
            };
            let faults = Faults {
                crash_at,
                no_links,
                ..FINE
            };
            let done = with(FINE, || {
                FAULTS.set(faults);
                catch_unwind(AssertUnwindSafe(|| switch(&db, from, to).unwrap()))
            });
            // Nothing is overwritten on the way back to a plain file.
            assert_eq!(done.is_ok(), !on && crash_at == 6, "{case}");

            let changed = crash_at >= 5;
            let (now, found) = if on == changed {
                (Some(&key), Found::Encrypted)
            } else {
                (None, Found::Plain)
            };
            assert_eq!(clean_up(&db).unwrap(), found, "{case}");
            assert_whole(&db, now);
            // A key file that was written before anything else is replaced the next time.
            let stale = on && crash_at == 1;
            let wanted: &[&str] = if now.is_some() || stale {
                &["h.db", "h.db.key"]
            } else {
                &["h.db"]
            };
            assert_eq!(files(dir.path()), wanted, "{case}");
        }
    }

    const MARKER: &str = "PLAINTEXTMARKER";

    fn mark(db: &Path) {
        let conn = open(db, None).unwrap();
        conn.execute("UPDATE clips SET data = ?1 WHERE id = 5", [MARKER])
            .unwrap();
    }

    fn holds_marker(path: &Path) -> bool {
        let bytes = fs::read(path).unwrap();
        bytes.windows(MARKER.len()).any(|w| w == MARKER.as_bytes())
    }

    // The second name shows what is left on the disk after the old file is deleted.
    #[test]
    fn the_old_history_is_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let db = history(dir.path());
        mark(&db);
        let (old, witness) = (beside(&db, ".old"), dir.path().join("witness"));
        let link = {
            let witness = witness.clone();
            move |at| {
                if at == 4 {
                    fs::hard_link(&old, &witness).unwrap();
                    assert!(holds_marker(&witness));
                }
            }
        };
        meanwhile(link, || encrypt(&db, "password").unwrap());
        assert_eq!(files(dir.path()), ["h.db", "h.db.key", "witness"]);
        assert!(!holds_marker(&witness));
    }

    // Turning it off has written it, and could neither swap nor delete it.
    #[test]
    fn a_readable_copy_is_reported_and_overwritten() {
        for full_disk in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (db, key) = encrypted(dir.path());
            assert_eq!(plain_copy(&db), None);
            let other = tempfile::tempdir().unwrap();
            mark(&history(other.path()));
            let (new, witness) = (beside(&db, ".new"), dir.path().join("witness"));
            fs::copy(other.path().join("h.db"), &new).unwrap();
            fs::hard_link(&new, &witness).unwrap();
            assert_eq!(plain_copy(&db), Some(new));

            let found = with(Faults { full_disk, ..FINE }, || clean_up(&db).unwrap());
            assert_eq!(found, Found::Encrypted);
            assert_eq!(plain_copy(&db), None);
            assert_eq!(files(dir.path()), ["h.db", "h.db.key", "witness"]);
            assert_eq!(holds_marker(&witness), full_disk);
            assert_whole(&db, Some(&key));
        }
    }

    // Windows needs the old history closed before the last two renames.
    const LOCKED_UNTIL: u8 = if cfg!(windows) { 3 } else { 4 };

    // The key file shows that the copy was not meant to be read by anybody.
    #[test]
    fn a_readable_copy_is_overwritten_also_when_the_history_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let (db, _) = encrypted(dir.path());
        fs::remove_file(&db).unwrap();
        let other = tempfile::tempdir().unwrap();
        mark(&history(other.path()));
        let (new, witness) = (beside(&db, ".new"), dir.path().join("witness"));
        fs::copy(other.path().join("h.db"), &new).unwrap();
        fs::hard_link(&new, &witness).unwrap();
        assert!(holds_marker(&witness));

        assert_eq!(clean_up(&db).unwrap(), Found::KeyOnly);
        assert_eq!(files(dir.path()), ["h.db.key", "witness"]);
        assert!(!holds_marker(&witness));
    }

    // It would be missing from the new history, or readable in a log beside it.
    #[test]
    fn nobody_adds_a_clip_during_a_change() {
        for (on, no_links) in [(true, false), (true, true), (false, false), (false, true)] {
            let (dir, crashed) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (db, key) = if on {
                let db = history(dir.path());
                let key = DbKey::random().unwrap();
                write_check(&db, &key);
                (db, key)
            } else {
                encrypted(dir.path())
            };
            let (path, folder) = (db.clone(), crashed.path().to_owned());
            let old = (!on).then(|| DbKey::from_bytes(key.bytes()).unwrap());
            let tries = Rc::new(Cell::new(0));
            let counted = tries.clone();
            let add = move |at| {
                if at > LOCKED_UNTIL {
                    return;
                }
                let refused = open(&path, old.as_ref()).and_then(|conn| {
                    conn.busy_timeout(Duration::ZERO)?;
                    Ok(conn.execute("INSERT INTO clips VALUES (NULL, 'late')", [])?)
                });
                // Without hard links, the history has no name just before the swap.
                let is_gone = at == 4 && no_links;
                let is_expected = match &refused {
                    Err(LockError::Busy) => !is_gone,
                    Err(LockError::Db(e)) => {
                        is_gone && e.sqlite_error_code() == Some(ErrorCode::CannotOpen)
                    }
                    _ => false,
                };
                assert!(
                    is_expected,
                    "on: {on}, no links: {no_links}, step {at}: {refused:?}"
                );
                counted.set(counted.get() + 1);
                // What a crash would leave, with the locked history still open.
                if at == 3 {
                    for name in files(path.parent().unwrap()) {
                        fs::copy(path.with_file_name(&name), folder.join(name)).unwrap();
                    }
                }
            };
            let (from, to) = if on {
                (None, Some(&key))
            } else {
                (Some(&key), None)
            };
            let faults = Faults { no_links, ..FINE };
            with(faults, || {
                meanwhile(add, || switch(&db, from, to).unwrap());
            });
            assert_eq!(tries.get(), LOCKED_UNTIL);
            assert_whole(&db, to);
            let wanted: &[&str] = if on { &["h.db", "h.db.key"] } else { &["h.db"] };
            assert_eq!(files(dir.path()), wanted);

            // Between the swap and the closing, the emptied journal of the old one is still there.
            let journal = beside(&db, "-journal");
            fs::copy(crashed.path().join("h.db-journal"), &journal).unwrap();
            assert_whole(&db, to);
            let conn = open(&db, to).unwrap();
            conn.execute_batch("PRAGMA journal_mode = WAL").unwrap();
            assert!(!journal.exists());
            drop(conn);

            let db = crashed.path().join("h.db");
            finish_or_undo(&db).unwrap();
            assert_whole(&db, from);
            if on {
                write_check(&db, &key);
            }
            switch(&db, from, to).unwrap();
            assert_whole(&db, to);
            assert_eq!(files(crashed.path()), wanted);
        }
    }

    // On a drive without hard links it could put the old file back over the new one.
    #[test]
    fn nobody_cleans_up_during_a_change() {
        for no_links in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let db = history(dir.path());
            let other = || {
                let db = db.clone();
                move |at| {
                    let refused = clean_up(&db);
                    assert!(matches!(refused, Err(LockError::InUse)), "step {at}");
                }
            };
            with(Faults { no_links, ..FINE }, || {
                let key = meanwhile(other(), || encrypt(&db, "password").unwrap());
                assert_whole(&db, Some(&key));
                meanwhile(other(), || decrypt(&db, &key).unwrap());
                assert_whole(&db, None);
            });
        }
    }

    #[test]
    fn a_copy_that_lacks_a_clip_is_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let (db, key) = encrypted(dir.path());
        let new = beside(&db, ".new");
        let lose = move |at| {
            if at == 2 {
                let conn = open(&new, None).unwrap();
                conn.execute("DELETE FROM clips WHERE id = 5", []).unwrap();
            }
        };
        let refused = meanwhile(lose, || decrypt(&db, &key));
        assert!(matches!(refused, Err(LockError::CopyFailed)));
        assert_whole(&db, Some(&key));
        assert_eq!(files(dir.path()), ["h.db", "h.db.key"]);
    }

    #[test]
    fn works_without_hard_links() {
        let dir = tempfile::tempdir().unwrap();
        with(
            Faults {
                no_links: true,
                ..FINE
            },
            || {
                let (db, key) = encrypted(dir.path());
                assert_whole(&db, Some(&key));
                assert_eq!(files(dir.path()), ["h.db", "h.db.key"]);
                decrypt(&db, &key).unwrap();
                assert_whole(&db, None);
                assert_eq!(files(dir.path()), ["h.db"]);
            },
        );
    }

    #[test]
    fn full_disk_leaves_the_old_history() {
        let full = |e: LockError| assert!(matches!(e, LockError::DriveFull), "{e:?}");
        let faults = Faults {
            full_disk: true,
            ..FINE
        };
        let dir = tempfile::tempdir().unwrap();
        let db = history(dir.path());
        let key = DbKey::random().unwrap();
        write_check(&db, &key);
        full(with(faults, || switch(&db, None, Some(&key))).unwrap_err());
        assert_whole(&db, None);
        assert_eq!(files(dir.path()), ["h.db"]);

        let dir = tempfile::tempdir().unwrap();
        let (db, key) = encrypted(dir.path());
        full(with(faults, || decrypt(&db, &key)).unwrap_err());
        assert_whole(&db, Some(&key));
        assert_eq!(files(dir.path()), ["h.db", "h.db.key"]);
    }

    #[test]
    fn a_full_drive_is_the_same_wherever_it_shows_up() {
        use io::ErrorKind::{PermissionDenied, QuotaExceeded, StorageFull};
        for kind in [StorageFull, QuotaExceeded] {
            let e = io::Error::from(kind).into();
            assert!(matches!(e, LockError::DriveFull), "{e:?}");
        }
        assert!(matches!(
            sqlite_error(ffi::SQLITE_FULL),
            LockError::DriveFull
        ));
        let e = io::Error::from(PermissionDenied).into();
        assert!(matches!(e, LockError::Io(_)), "{e:?}");
        assert!(matches!(
            sqlite_error(ffi::SQLITE_READONLY),
            LockError::Db(_)
        ));
    }

    #[test]
    fn no_key_file_no_switch() {
        let dir = tempfile::tempdir().unwrap();
        let db = history(dir.path());
        let key = DbKey::random().unwrap();
        let refused = switch(&db, None, Some(&key));
        assert!(matches!(refused, Err(LockError::KeyFileMissing)));
        assert_whole(&db, None);
        assert_eq!(files(dir.path()), ["h.db"]);

        write_check(&db, &DbKey::random().unwrap());
        assert!(matches!(
            switch(&db, None, Some(&key)),
            Err(LockError::WrongKey)
        ));
        assert_whole(&db, None);
    }

    // The old file is damaged in its search index, which copies without an error.
    #[test]
    fn a_broken_copy_is_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let db = history(dir.path());
        let conn = open(&db, None).unwrap();
        conn.execute_batch("UPDATE clip_text_data SET block = zeroblob(50) WHERE id > 100")
            .unwrap();
        drop(conn);
        let key = DbKey::random().unwrap();
        write_check(&db, &key);
        assert!(matches!(
            switch(&db, None, Some(&key)),
            Err(LockError::Damaged)
        ));
        assert!(is_plain(&db).unwrap());
        assert_eq!(files(dir.path()), ["h.db"]);
    }

    // SQLite notices this one while it copies.
    #[test]
    fn a_page_that_cannot_be_read_counts_as_damage() {
        let dir = tempfile::tempdir().unwrap();
        let db = history(dir.path());
        let conn = open(&db, None).unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
            .unwrap();
        drop(conn);
        let mut bytes = fs::read(&db).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle..].fill(0xff);
        fs::write(&db, bytes).unwrap();
        let key = DbKey::random().unwrap();
        write_check(&db, &key);
        let refused = switch(&db, None, Some(&key));
        assert!(matches!(refused, Err(LockError::Damaged)), "{refused:?}");
        assert!(is_plain(&db).unwrap());
        assert_eq!(files(dir.path()), ["h.db"]);
    }
}
