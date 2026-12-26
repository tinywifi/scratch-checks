use crate::before_update;
use crate::search::Stop;
use crate::store::{Error, Store, is_damage, now_ms};
use rusqlite::ffi;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// What [`Store::check`] came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checked {
    /// The clips are in order. If the search index is not, that is noted, and
    /// `compact` makes it again or answers [`CleanUp::Damaged`](crate::CleanUp).
    Fine,
    /// [`Store::is_damaged`] is true from here on, if that could be noted. What
    /// SQLite says about it is for the log, and holds nothing of a clip.
    Damaged(String),
    Interrupted,
}

impl Store {
    /// Goes through the whole file and looks for damage that nothing has met yet.
    /// That takes seconds in a long history, so do it once after each start, when
    /// there is nothing else to do. If `is_damaged` is true already, it does nothing.
    ///
    /// Where it finds nothing at all, it deletes the copies from before an update
    /// that are older than 7 days, and all but the last one. Damage can be old, and
    /// a copy then has what the history has lost. So call it again after
    /// `Interrupted`: until one check comes to its end, the copies stay, for
    /// somebody who copies all the time also longer than 7 days.
    ///
    /// It ends early once another thread sets `stop`. Whoever sends a job to the
    /// thread of the store sends it first and then sets `stop`. That thread sets
    /// it back to false, looks for a job, and only then begins or begins again.
    /// An interrupted check starts from the beginning the next time, so somebody
    /// who copies often may never see the end of it. `compact` does not wait for
    /// that, or deleted text would stay in the file. If the check then finds damage
    /// in the search index, run `compact` once more.
    pub fn check(&self, stop: &Arc<AtomicBool>) -> Result<Checked, Error> {
        if self.is_damaged()? {
            return Ok(Checked::Damaged("noted before".into()));
        }
        self.stop_at.set(Some(Stop::When(stop.clone())));
        let found = self.find_damage();
        self.stop_at.set(None);
        // An interruption can look like damage.
        if stop.load(Ordering::Relaxed) {
            return Ok(Checked::Interrupted);
        }
        match found? {
            Damage::None => {
                before_update::delete_old(&self.conn, now_ms());
                Ok(Checked::Fine)
            }
            Damage::OfTheIndex(e) => {
                // One that is on its way back already must not count as damaged a
                // second time, or it would be given up.
                if self.index_is_whole()? {
                    self.note_index_damage(e)?;
                }
                Ok(Checked::Fine)
            }
            Damage::OfTheFile(why) => {
                // On a full disk it cannot be noted, and has to be told all the same.
                self.ignore(self.note_damage());
                Ok(Checked::Damaged(why))
            }
        }
    }

    fn find_damage(&self) -> rusqlite::Result<Damage> {
        let Some(why) = self.damage_in("1")? else {
            return Ok(Damage::None);
        };
        let tables = self
            .conn
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table'")
            .and_then(|mut stmt| stmt.query_map([], |r| r.get(0))?.collect());
        let tables: Vec<String> = self.past(is_damage, tables)?.unwrap_or_default();
        let mut index = None;
        for table in tables {
            match self.damage_in(&table)? {
                Some(e) if table.starts_with("clip_text") => index = Some(e),
                Some(_) => return Ok(Damage::OfTheFile(why.to_string())),
                None => {}
            }
        }
        if let Some(e) = index {
            return Ok(Damage::OfTheIndex(e));
        }
        // It is in no table, or it was a read that failed only once.
        Ok(match self.damage_in("1")? {
            Some(why) => Damage::OfTheFile(why.to_string()),
            None => Damage::None,
        })
    }

    // `what` is a table, or how many faults are enough when it is the whole file.
    fn damage_in(&self, what: &str) -> rusqlite::Result<Option<rusqlite::Error>> {
        let said = self
            .conn
            .query_row(&format!("PRAGMA quick_check({what})"), [], |r| {
                r.get::<_, String>(0)
            });
        let e = match said {
            Ok(said) if said == "ok" => return Ok(None),
            Ok(said) => {
                rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_CORRUPT), Some(said))
            }
            Err(e) => e,
        };
        if self.go_on_after(&e, is_damage) {
            Ok(Some(e))
        } else {
            Err(e)
        }
    }
}

enum Damage {
    None,
    OfTheIndex(rusqlite::Error),
    OfTheFile(String),
}
