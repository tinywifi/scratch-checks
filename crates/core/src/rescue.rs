use crate::expire::UNPROTECTED;
use crate::organise::hotkey_owner;
use crate::store::{Added, Error, MIGRATIONS, ROW_COLUMNS, STEP_TIME, Store};
use crate::store::{
    BRING_BACK, add_in, format_from, index_clip, is_damage, is_plain, now_ms, path_of, recovered,
    row_from, schema_version, set_meta, set_recovered, total_size, unindex,
};
use crate::{Capture, ClipId, Format, HotkeyTarget, Origin};
use rusqlite::types::Value;
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, params, params_from_iter};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Instant;

// Rows of a table that are listed at once.
const LISTED: usize = 500;
// Groups inside each other. Damage could make a circle of them.
const DEEPEST_GROUP: usize = 100;
// The key in `meta` of the new history for how far the copy has come.
const REACHED_KEY: &str = "reached";
// Columns of a clip that are not simply copied. The first ones follow from its
// formats, `seq` and `group_id` are different in the new history, and `hotkey`
// can be taken there. Deleted clips are not copied at all.
const NOT_COPIED: [&str; 9] = [
    "id",
    "hash",
    "kind",
    "preview",
    "size",
    "seq",
    "group_id",
    "hotkey",
    "deleted_at",
];

/// Copies what can still be read of a history that was set aside into another,
/// for a person who does not want to start with an empty one.
///
/// Each clip keeps its formats, its times and everything that was set for it,
/// such as its group. If a clip or group in the new history has its hotkey, it
/// comes without one and is marked "keep" instead, or the next expiry could
/// remove it. Hotkeys of groups and the copy buffers are not copied. The clips
/// come below those that are in the new history already, the last used first. One
/// that is there already stays where it is, and gains only what was set for it
/// and is not set here. If it was deleted here, it comes back.
///
/// The old files are not changed, but SQLite can leave an empty `-wal` and a
/// `-shm` beside them. They still hold the text of clips that were deleted, so
/// offer to delete them all afterwards.
///
/// Call [`Rescue::step`] until it returns false, with a pause of 5 ms between
/// two steps. Dropping this stops it, and what was copied stays. To go on with it
/// later, open the same history again: only the rest is copied then, and what a
/// person has changed or deleted since stays that way. Until the last step was
/// done, [`Store::open`] returns its name at every start. Call
/// [`Store::forget_recovered`] if the person does not want the rest.
pub struct Rescue {
    old: Connection,
    /// Clips that are now whole in the new history, or were there before.
    pub copied: u64,
    /// Clips that cannot be read, or only in part. Such a part is copied too,
    /// unless it is only the original of a changed clip.
    /// So does a clip count that the new history had already, but without a
    /// format or the original that it has here: those are not copied. Warn the
    /// person before the old files are deleted if this is not 0.
    /// A clip of which nothing at all is left is not known and not counted.
    pub unreadable: u64,
    // The tables that are still to be listed, the last one first.
    tables: Vec<(&'static str, String)>,
    next_id: i64,
    // Where the damage begins that the list is going through.
    damaged_from: Option<i64>,
    formats_missing: bool,
    // The ids of the formats that belong to each clip.
    formats: HashMap<i64, Vec<i64>>,
    // The clips to copy, by `seq` once all are listed.
    clips: Vec<(i64, i64)>,
    // The clip that an earlier one of these has copied last, by `seq` and id, and
    // its `copied` and `unreadable` then.
    reached: Option<(i64, i64, u64, u64)>,
    // The file name of the old history.
    name: String,
    // The one that `recovered_from` named before, if that was another.
    earlier: Option<String>,
    columns: Vec<Column>,
    has_groups: bool,
    // See `Store::set_app_name`.
    app_names: HashMap<String, String>,
}

struct Column {
    name: String,
    is_text: bool,
    can_be_null: bool,
}

// What a clip has beside its formats.
struct Rest {
    hash: Option<Vec<u8>>,
    size: Option<i64>,
    group: Option<i64>,
    hotkey: Option<String>,
    values: Vec<Value>,
    // Something has a value of the wrong kind and is left out.
    is_whole: bool,
    // That was one of those that protect the clip from the limits.
    may_be_protected: bool,
}

impl Rescue {
    /// `kept` is what [`Store::set_aside`] returned, or `recovered_from`. No
    /// store may be open on it.
    ///
    /// If `recovered_from` names another history, begin with that one.
    /// [`Store::open`] names it again only once the last step of this one was
    /// done, and not at all if this is dropped before. Until then
    /// [`Store::check`] can delete it if it is a copy from before an update.
    pub fn open(kept: &Path, into: &Store) -> Result<Rescue, Error> {
        if !is_plain(kept, false)? {
            return Err(Error::NotPlain);
        }
        // SQLite puts the log of a history into it when it closes it, unless
        // the history was opened only for reading.
        let old = Connection::open_with_flags(kept, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        schema_version(&old, MIGRATIONS)?;
        let theirs = columns_of_clips(&old)?;
        let both = |name: &str| theirs.iter().any(|c| c.name == name);
        let columns = columns_of_clips(&into.conn)?
            .into_iter()
            .filter(|c| both(&c.name) && !NOT_COPIED.contains(&c.name.as_str()))
            .collect();
        let deleted = if both("deleted_at") {
            "typeof(deleted_at) = 'integer'"
        } else {
            "0"
        };
        let name = kept.file_name().unwrap_or_default().to_string_lossy();
        let earlier = recovered(&into.conn)?.filter(|earlier| *earlier != name);
        into.write(|tx| Ok(set_recovered(tx, Some(kept))?))?;
        Ok(Rescue {
            copied: 0,
            unreadable: 0,
            tables: vec![
                // With a wrong place the clip only comes after the others.
                (
                    "clips",
                    format!("iif(typeof(seq) = 'integer', seq, 0), {deleted}"),
                ),
                ("formats", "clip_id, 0".into()),
            ],
            next_id: 0,
            damaged_from: None,
            formats_missing: false,
            formats: HashMap::new(),
            clips: Vec::new(),
            reached: reached(&into.conn, &name)?,
            name: name.into(),
            earlier,
            columns,
            has_groups: both("group_id"),
            // An older history has no table of them. The clips count for more.
            app_names: names_of_apps(&old).unwrap_or_default(),
            old,
        })
    }

    /// Does the next few milliseconds of it, and returns whether there is more
    /// to do. While another connection holds a lock on the new history, a step
    /// does nothing. After an error the same step can be tried again.
    pub fn step(&mut self, into: &mut Store) -> Result<bool, Error> {
        let more = into.background_step(|store| {
            let started = Instant::now();
            while started.elapsed() < STEP_TIME {
                if !self.tables.is_empty() {
                    self.list_some()?;
                } else if let Some(&(seq, id)) = self.clips.last() {
                    self.copy(store, seq, id)?;
                    self.clips.pop();
                } else {
                    self.end(store)?;
                    return Ok(false);
                }
            }
            Ok(true)
        })?;
        Ok(more.unwrap_or(true))
    }

    fn end(&self, store: &Store) -> Result<(), Error> {
        // The old history can itself have been waiting for the rest of another.
        let next = readable(recovered(&self.old))?.flatten();
        let is_there = |name: &&String| {
            path_of(&store.conn).is_some_and(|history| history.with_file_name(name).exists())
        };
        let next = self.earlier.as_ref().filter(is_there).or(next.as_ref());
        store.write(|tx| {
            tx.execute("DELETE FROM meta WHERE key = ?1", [REACHED_KEY])?;
            Ok(set_recovered(tx, next.map(Path::new))?)
        })
    }

    // Goes through a table by the ids of its rows and without any index, which
    // could be damaged as well.
    fn list_some(&mut self) -> rusqlite::Result<()> {
        let Some((table, columns)) = self.tables.last() else {
            return Ok(());
        };
        let sql = format!(
            "SELECT id, {columns} FROM {table} NOT INDEXED WHERE id >= ?1 ORDER BY id LIMIT {LISTED}"
        );
        let mut rows = Vec::new();
        let read = readable(read_rows(&self.old, &sql, self.next_id, &mut rows))?;
        let of_formats = *table == "formats";
        for &(id, value, deleted) in &rows {
            if of_formats {
                self.formats.entry(value).or_default().push(id);
            } else if deleted {
                self.formats.remove(&id);
            } else {
                self.clips.push((value, id));
            }
        }
        let next = rows.last().map_or(0, |(id, ..)| id.saturating_add(1));
        let mut ended = read.is_some() && rows.len() < LISTED;
        if next > self.next_id {
            self.next_id = next;
            self.damaged_from = None;
        }
        if !ended && (read.is_none() || self.next_id != next) {
            // Every id on a damaged page fails, so look for the first one behind
            // it. shortcut: the search goes faster after 1,024 of them and can
            // then miss one in 1,024. Worth more if people lose clips that way.
            let from = *self.damaged_from.get_or_insert(self.next_id);
            let ahead = 1 + (self.next_id - from) / 1024;
            self.next_id = self.next_id.saturating_add(ahead);
            self.formats_missing |= of_formats;
            ended = self.next_id == i64::MAX;
        }
        if ended {
            self.next_id = 0;
            self.damaged_from = None;
            self.tables.pop();
            if self.tables.is_empty() {
                self.clips.sort_unstable();
                let clips: HashSet<i64> = self.clips.iter().map(|(_, id)| *id).collect();
                let lost = self.formats.keys().filter(|id| !clips.contains(id));
                // What is left of them is not copied: without its row nobody can
                // tell whether a clip was deleted.
                self.unreadable += lost.count() as u64;
                if let Some((seq, id, copied, unreadable)) = self.reached {
                    let rest = self.clips.partition_point(|clip| *clip < (seq, id));
                    let done = self.clips.split_off(rest).len() as u64;
                    self.copied = copied;
                    // A failing drive can show clips now that it hid before.
                    let missed = done.saturating_sub(copied);
                    self.unreadable = unreadable.max(self.unreadable + missed);
                }
            }
        }
        Ok(())
    }

    fn copy(&mut self, store: &Store, seq: i64, id: i64) -> Result<(), Error> {
        let mut clip = Capture {
            formats: Vec::new(),
            source_app: None,
            at: 0,
            origin: Origin::default(),
        };
        let mut original = Vec::new();
        let mut whole = true;
        for format in self.formats.get(&id).into_iter().flatten() {
            let read = self
                .old
                .prepare_cached(&format!(
                    "SELECT name, data, {} FROM formats NOT INDEXED WHERE id = ?1",
                    if self.has_groups { "original" } else { "0" }
                ))
                .and_then(|mut format_with| {
                    format_with.query_row([format], |r| Ok((format_from(r)?, r.get(2)?)))
                });
            match readable(read)? {
                Some((format, false)) => clip.formats.push(format),
                Some((format, true)) => original.push(format),
                None => whole = false,
            }
        }
        let rest = readable(self.rest_of(id))?.filter(|_| !clip.formats.is_empty());
        let Some(rest) = rest else {
            self.unreadable += 1;
            return Ok(());
        };
        let size = (total_size(&clip.formats) + total_size(&original)) as i64;
        // Without damage the two can differ as well: when a program has offered
        // two formats of one name, only the first was saved.
        whole &= !self.formats_missing || Some(size) == rest.size;
        // Not every page that was overwritten looks damaged to SQLite.
        whole &= rest.hash.as_deref() == Some(&clip.hash()[..]);
        whole &= rest.is_whole;
        let path = self.group_path(rest.group)?;
        whole &= path.is_some();
        let path = path.unwrap_or_default();

        let put = |tx: &Connection| {
            let whole = self.put(tx, &clip, &original, &rest, &path)? && whole;
            let copied = self.copied + u64::from(whole);
            let unreadable = self.unreadable + u64::from(!whole);
            let reached = format!("{seq} {id} {copied} {unreadable} {}", self.name);
            set_meta(tx, REACHED_KEY, reached)?;
            Ok(whole)
        };
        match store.write(put) {
            Ok(is_whole) => {
                whole = is_whole;
                store.merge_a_little();
            }
            Err(Error::Db(e)) if store.go_on_after(&e, is_wrong_value) => whole = false,
            Err(e) => return Err(e),
        }
        if whole {
            self.copied += 1;
        } else {
            self.unreadable += 1;
        }
        Ok(())
    }

    fn rest_of(&self, id: i64) -> rusqlite::Result<Rest> {
        let apart = if self.has_groups {
            "group_id, hotkey"
        } else {
            "NULL, NULL"
        };
        let names: Vec<&str> = self.columns.iter().map(|c| c.name.as_str()).collect();
        let sql = format!(
            "SELECT hash, size, {apart}, {} FROM clips NOT INDEXED WHERE id = ?1",
            names.join(", ")
        );
        self.old.prepare_cached(&sql)?.query_row([id], |r| {
            let (hash, size, group, hotkey) = (r.get(0), r.get(1), r.get(2), r.get(3));
            let mut rest = Rest {
                is_whole: hash.is_ok() && size.is_ok() && group.is_ok() && hotkey.is_ok(),
                may_be_protected: group.is_err() || hotkey.is_err(),
                hash: hash.unwrap_or_default(),
                size: size.unwrap_or_default(),
                group: group.unwrap_or_default(),
                hotkey: hotkey.unwrap_or_default(),
                values: Vec::new(),
            };
            for (i, column) in self.columns.iter().enumerate() {
                let value = r.get(i + 4).ok().filter(|value| column.takes(value));
                if value.is_none() {
                    rest.is_whole = false;
                    rest.may_be_protected |= ["keep", "pin"].contains(&column.name.as_str());
                }
                rest.values.push(value.unwrap_or_else(|| column.default()));
            }
            Ok(rest)
        })
    }

    // The names from a group up to the outermost, or None if damage hides one.
    fn group_path(&self, group: Option<i64>) -> rusqlite::Result<Option<Vec<String>>> {
        let mut path = Vec::new();
        let mut group = group;
        while let Some(id) = group.filter(|_| path.len() < DEEPEST_GROUP) {
            let read = self
                .old
                .prepare_cached(
                    "SELECT name, parent FROM clip_groups WHERE id = ?1 AND deleted_at IS NULL",
                )
                .and_then(|mut group| {
                    group
                        .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))
                        .optional()
                });
            match readable(read)? {
                Some(Some((name, parent))) => {
                    path.push(name);
                    group = parent;
                }
                Some(None) => break,
                None => return Ok(None),
            }
        }
        Ok(Some(path))
    }

    // Returns whether the new history has every format of the clip now.
    fn put(
        &self,
        tx: &Connection,
        clip: &Capture,
        original: &[Format],
        rest: &Rest,
        path: &[String],
    ) -> Result<bool, Error> {
        let hash = clip.hash();
        let known: Option<i64> = tx
            .prepare_cached("SELECT id FROM clips WHERE hash = ?1")?
            .query_row([hash], |r| r.get(0))
            .optional()?;
        let id = match known {
            Some(id) => {
                tx.prepare_cached(&format!(
                    "UPDATE clips SET {BRING_BACK} WHERE id = ?1 AND deleted_at IS NOT NULL"
                ))?
                .execute([id])?;
                id
            }
            None => match add_in(
                tx,
                clip,
                original,
                None,
                &hash,
                clip.kind(),
                &clip.preview(),
            )? {
                Added::New(id) | Added::Moved(id) | Added::Restored(id) => id.0,
                Added::TooLarge => return Ok(false),
            },
        };
        let group = group_in(tx, path)?;
        let owner = match &rest.hotkey {
            Some(keys) => hotkey_owner(tx, keys)?,
            None => None,
        };
        let taken = owner.is_some_and(|owner| owner != HotkeyTarget::Clip(ClipId(id)));
        let hotkey = rest.hotkey.clone().filter(|_| !taken);

        let mut set = Vec::new();
        if known.is_none() {
            // Asked for every clip: an import between two steps can take the places
            // below. In two parts, as neither index holds both kinds of clips.
            set.push(
                "seq = MIN(
                    COALESCE((SELECT MIN(seq) FROM clips WHERE deleted_at IS NULL), 1),
                    COALESCE((SELECT MIN(seq) FROM clips WHERE deleted_at IS NOT NULL), 1)
                 ) - 1"
                    .to_string(),
            );
        }
        if self.has_groups {
            set.push(assign("group_id", 2, known.is_some()));
            set.push(assign("hotkey", 3, known.is_some()));
        }
        for (i, column) in self.columns.iter().enumerate() {
            set.push(assign(&column.name, i + 4, known.is_some()));
        }
        let first = [id.into(), group.into(), hotkey.into()];
        // Its place in the list, its title or both can change here.
        let place = "SELECT seq FROM clips WHERE id = ?1";
        unindex(tx, tx.query_row(place, [id], |r| r.get(0))?)?;
        tx.prepare_cached(&format!(
            "UPDATE clips SET {} WHERE id = ?1",
            set.join(", ")
        ))?
        .execute(params_from_iter(first.iter().chain(&rest.values)))?;
        if taken || rest.may_be_protected || (rest.group.is_some() && group.is_none()) {
            // What it has lost here protected it from the limits.
            tx.prepare_cached("UPDATE clips SET keep = 1 WHERE id = ?1 AND hotkey IS NULL")?
                .execute([id])?;
        }
        index_clip(tx, id)?;
        // One row that cannot be read would spoil every list of the new history.
        let row = tx
            .prepare_cached(&format!(
                "SELECT {ROW_COLUMNS} FROM clips c WHERE c.id = ?1"
            ))?
            .query_row([id], row_from)?;
        let app = row.source_app.unwrap_or_default();
        if let Some(name) = self.app_names.get(&app) {
            // One that is there already was seen later.
            tx.prepare_cached("INSERT OR IGNORE INTO apps (id, name) VALUES (?1, ?2)")?
                .execute([&app, name])?;
        }

        if known.is_none() {
            return Ok(true);
        }
        let mut has = tx.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM formats
                WHERE clip_id = ?1 AND original = ?2 AND name = ?3 AND data = ?4)",
        )?;
        let wanted = clip.formats.iter().map(|f| (f, false));
        for (format, of_original) in wanted.chain(original.iter().map(|f| (f, true))) {
            let key = params![id, of_original, format.name, format.data];
            if !has.query_row(key, |r| r.get(0))? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

impl Column {
    fn takes(&self, value: &Value) -> bool {
        match value {
            Value::Null => self.can_be_null,
            Value::Integer(_) => !self.is_text,
            Value::Text(_) => self.is_text,
            _ => false,
        }
    }

    // A clip with a time of 0 would be the first to go over the limits. A secret
    // that was to go by itself stays if damage has hit just that: its own expiry
    // time or the mark to wipe it after a paste.
    fn default(&self) -> Value {
        match self.name.as_str() {
            _ if self.can_be_null => Value::Null,
            "created_at" | "used_at" => now_ms().into(),
            _ => 0.into(),
        }
    }
}

// A clip that is in the new history already gains only what it lacks. The marks
// that remove a clip follow the same rule as when two clips become one.
fn assign(column: &str, value: usize, known: bool) -> String {
    match column {
        _ if !known => format!("{column} = ?{value}"),
        "created_at" => format!("{column} = MIN({column}, ?{value})"),
        "keep" | "template" => format!("{column} = MAX({column}, ?{value})"),
        // A time that was over before the text was copied again is not for it.
        "expires_at" => format!(
            "{column} = CASE WHEN {UNPROTECTED} AND ?{value} > used_at
                THEN MIN(COALESCE({column}, ?{value}), ?{value}) ELSE {column} END"
        ),
        "wipe_after_paste" => format!(
            "{column} = CASE WHEN {UNPROTECTED}
                THEN MAX({column}, ?{value}) ELSE {column} END"
        ),
        // As with `add`, a copy that was made on this computer clears it.
        "received_from" => {
            format!("{column} = CASE WHEN ?{value} IS NOT NULL THEN {column} END")
        }
        _ => format!("{column} = COALESCE({column}, ?{value})"),
    }
}

// Where `Rescue::copy` was with the history of this name, if with that one at all.
fn reached(conn: &Connection, name: &str) -> rusqlite::Result<Option<(i64, i64, u64, u64)>> {
    let noted: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            [REACHED_KEY],
            |r| r.get(0),
        )
        .optional()?;
    let parse = |noted: String| {
        let mut parts = noted.splitn(5, ' ');
        let mut next = || parts.next();
        let reached = (
            next()?.parse().ok()?,
            next()?.parse().ok()?,
            next()?.parse().ok()?,
            next()?.parse().ok()?,
        );
        (next()? == name).then_some(reached)
    };
    Ok(noted.and_then(parse))
}

// Finds the group with this path, given from the inside out, and makes what is
// missing of it.
fn group_in(conn: &Connection, path: &[String]) -> rusqlite::Result<Option<i64>> {
    let mut group = None;
    for name in path.iter().rev() {
        let found = conn
            .prepare_cached(
                "SELECT id FROM clip_groups
                 WHERE parent IS ?1 AND name = ?2 AND deleted_at IS NULL ORDER BY id",
            )?
            .query_row(params![group, name], |r| r.get(0))
            .optional()?;
        group = match found {
            Some(id) => Some(id),
            None => {
                conn.prepare_cached("INSERT INTO clip_groups (parent, name) VALUES (?1, ?2)")?
                    .execute(params![group, name])?;
                Some(conn.last_insert_rowid())
            }
        };
    }
    Ok(group)
}

fn columns_of_clips(conn: &Connection) -> rusqlite::Result<Vec<Column>> {
    conn.prepare("SELECT name, type = 'TEXT', NOT \"notnull\" FROM pragma_table_info('clips')")?
        .query_map([], |r| {
            Ok(Column {
                name: r.get(0)?,
                is_text: r.get(1)?,
                can_be_null: r.get(2)?,
            })
        })?
        .collect()
}

pub(crate) fn names_of_apps(conn: &Connection) -> rusqlite::Result<HashMap<String, String>> {
    conn.prepare("SELECT id, name FROM apps")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

// Keeps the rows it has read when it fails at a later one.
fn read_rows(
    conn: &Connection,
    sql: &str,
    from: i64,
    rows: &mut Vec<(i64, i64, bool)>,
) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare_cached(sql)?;
    let mut found = stmt.query([from])?;
    while let Some(r) = found.next()? {
        rows.push((r.get(0)?, r.get(1)?, r.get(2)?));
    }
    Ok(())
}

// A value that is damaged in a way that SQLite has not noticed.
fn is_wrong_value(e: &rusqlite::Error) -> bool {
    e.sqlite_error_code()
        .is_none_or(|code| code == ErrorCode::ConstraintViolation)
}

// Every error of the old history comes through here. None stands for something
// that cannot be read, on a failing drive too, or has a value of the wrong kind.
// See `Store::go_on_after` for what an encrypted history needs at this point.
fn readable<T>(read: rusqlite::Result<T>) -> rusqlite::Result<Option<T>> {
    match read {
        Err(e)
            if is_damage(&e)
                || e.sqlite_error_code()
                    .is_none_or(|code| code == ErrorCode::SystemIoFailure) =>
        {
            Ok(None)
        }
        read => read.map(Some),
    }
}
