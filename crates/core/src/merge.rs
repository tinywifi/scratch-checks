//! Reads the clips of another history of Hoardling, always from a private copy of
//! it, for [`Store::import`].

use crate::archive::{MAX_FORMATS, MAX_GROUP_LEVELS, MAX_NAME_BYTES};
use crate::buffers::SLOTS;
use crate::ditto::{PrivateFolder, TOO_DEEP, TOO_LARGE, private_copy};
use crate::rescue::names_of_apps;
use crate::transfer::vet;
use crate::{Capture, ClipId, Error, Incoming, Origin, Skipped, Store, lock};
use rusqlite::{Connection, OpenFlags};
use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

pub struct HoardlingDb {
    // Declared before the folder: Windows can't remove a file that is open.
    store: Store,
    _folder: PrivateFolder,
    clips: u64,
    max_clip_bytes: u64,
    /// Stands in for the date that copy buffers do not have, in Unix milliseconds.
    file_date: i64,
}

/// Opens the history at `path` to read its clips for `into`. The file itself and
/// what lies beside it are only read, and may be in use by another Hoardling.
///
/// The history that is open as `into` is [`Error::StillOpen`]. An encrypted one
/// needs its key file beside it, and is [`Error::NeedsPassword`] without a
/// password. One that holds more than Hoardling writes is [`Error::NotOurs`].
pub fn open(path: &Path, password: Option<&str>, into: &Store) -> Result<HoardlingDb, Error> {
    // Before the file is opened for the first time, see `Store::open`.
    if into.is_at(path) {
        return Err(Error::StillOpen);
    }
    let key = match (lock::is_encrypted(path)?, password) {
        (true, None) => return Err(Error::NeedsPassword),
        (true, Some(password)) => Some(lock::unlock(path, password)?),
        (false, _) => None,
    };
    let changed = fs::metadata(path)?.modified()?;
    let (folder, copy) = private_copy(path)?;
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(copy, flags)?;
    if let Some(key) = key {
        key.apply(&conn)?;
    }
    vet(&mut conn)?;
    let store = Store::setup(conn, None)?.store;
    let clips: i64 = store.conn.query_row(
        "SELECT (SELECT count(*) FROM clips WHERE deleted_at IS NULL)
            + (SELECT count(DISTINCT slot) FROM buffers)",
        [],
        |r| r.get(0),
    )?;
    Ok(HoardlingDb {
        store,
        clips: clips as u64,
        _folder: folder,
        max_clip_bytes: into.max_clip_bytes,
        file_date: changed
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64),
    })
}

impl HoardlingDb {
    /// How many clips there are, counting those that will be skipped.
    pub fn len(&self) -> u64 {
        self.clips
    }

    pub fn is_empty(&self) -> bool {
        self.clips == 0
    }

    /// Hands over one clip at a time, the oldest first and the copy buffers last,
    /// until `each` returns false. After an error clips are missing.
    ///
    /// A clip that was to be deleted soon is skipped. Here it would stay. So is one
    /// that cannot be read, or whose title or names are longer than an export file
    /// takes.
    pub fn clips(
        &self,
        mut each: impl FnMut(Result<Incoming, Skipped>) -> bool,
    ) -> Result<(), Error> {
        let conn = &self.store.conn;
        let groups = self.store.group_names()?;
        // They only help to find clips, so it goes on without them.
        let app_names = names_of_apps(conn).unwrap_or_default();
        let ids: Vec<i64> = conn
            .prepare("SELECT id FROM clips WHERE deleted_at IS NULL ORDER BY seq")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for id in ids {
            let (soon_gone, formats, bytes, longest) = conn
                .prepare_cached(
                    "SELECT c.expires_at IS NOT NULL OR c.wipe_after_paste, count(f.id),
                        ifnull(sum(octet_length(f.data)), 0),
                        max(octet_length(c.preview), ifnull(octet_length(c.title), 0),
                            ifnull(octet_length(c.source_app), 0),
                            ifnull(octet_length(c.window_title), 0),
                            ifnull(octet_length(c.page_address), 0),
                            ifnull(max(octet_length(f.name)), 0))
                     FROM clips c LEFT JOIN formats f ON f.clip_id = c.id AND f.original = 0
                     WHERE c.id = ?1",
                )?
                .query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            let why = if soon_gone {
                Some("it was to be deleted soon")
            } else {
                self.too_much(formats, bytes, longest)
            };
            let next = match why {
                Some(why) => Err(why),
                None => match unless_damaged(self.store.outgoing(ClipId(id), &groups))? {
                    Ok(None) => continue,
                    Ok(Some(clip)) if clip.group.len() > MAX_GROUP_LEVELS => Err(TOO_DEEP),
                    Ok(Some(clip)) if clip.group.iter().any(|name| too_long(name.len())) => {
                        Err(TOO_LARGE)
                    }
                    Ok(Some(mut clip)) => {
                        let app = clip.capture.source_app.as_ref();
                        let name = app.and_then(|app| app_names.get(app));
                        clip.app_name = name.filter(|name| !too_long(name.len())).cloned();
                        Ok(clip)
                    }
                    Err(why) => Err(why),
                },
            };
            if !each(next.map_err(|why| Skipped {
                what: format!("clip {id}"),
                why,
            })) {
                return Ok(());
            }
        }
        for slot in SLOTS {
            let (formats, bytes, longest) = conn
                .prepare_cached(
                    "SELECT count(*), ifnull(sum(octet_length(data)), 0),
                        ifnull(max(octet_length(name)), 0) FROM buffers
                     WHERE slot = ?1",
                )?
                .query_row([slot], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            if formats == 0 {
                continue;
            }
            let read = match self.too_much(formats, bytes, longest) {
                Some(why) => Err(why),
                None => unless_damaged(self.store.buffer(slot))?,
            };
            let next = read.map(|formats| Incoming {
                capture: Capture {
                    formats,
                    source_app: None,
                    at: self.file_date,
                    origin: Origin::default(),
                },
                group: Vec::new(),
                keep: true,
                title: None,
                app_name: None,
            });
            if !each(next.map_err(|why| Skipped {
                what: format!("copy buffer {slot}"),
                why,
            })) {
                break;
            }
        }
        Ok(())
    }

    // Asked before anything is loaded.
    fn too_much(&self, formats: i64, bytes: i64, longest: i64) -> Option<&'static str> {
        if bytes as u64 > self.max_clip_bytes || too_long(longest as usize) {
            Some(TOO_LARGE)
        } else if formats > MAX_FORMATS as i64 {
            Some("there are too many")
        } else {
            None
        }
    }
}

fn too_long(name: usize) -> bool {
    name > MAX_NAME_BYTES as usize
}

// The history as a whole has passed `vet`. So an error that is not from SQLite is
// about a single value, such as a letter that is none, and only costs that clip.
fn unless_damaged<T>(read: Result<T, Error>) -> Result<Result<T, &'static str>, Error> {
    match read {
        Err(Error::Db(e)) if e.sqlite_error_code().is_none() => Ok(Err("it is damaged")),
        read => read.map(Ok),
    }
}
