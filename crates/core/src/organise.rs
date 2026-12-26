use crate::expire::UNPROTECTED;
use crate::search::fold;
use crate::store::{
    Error, ROW_COLUMNS, Row, Store, add_formats, count_deleted, count_replaced, delete_content,
    delete_in, format_set, index_clip, plain_text, row_from, total_size, unindex,
};
use crate::{Capture, ClipId, Format, Origin};
use rusqlite::types::Value;
use rusqlite::{
    Connection, OptionalExtension, ToSql, Transaction, TransactionBehavior, params,
    params_from_iter,
};
use std::cmp::Reverse;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GroupId(pub i64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub id: GroupId,
    pub parent: Option<GroupId>,
    pub name: String,
    /// Clips in the group itself, without those in groups below it.
    pub clips: u32,
    pub hotkey: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyTarget {
    Clip(ClipId),
    Group(GroupId),
}

/// Where a pinned clip stands: above the other clips or below them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Pin {
    Top = 0,
    Bottom = 1,
}

impl Pin {
    pub(crate) fn from_number(n: i64) -> Pin {
        if n == 0 { Pin::Top } else { Pin::Bottom }
    }
}

// Group ?1 and every group below it, without those that wait for an undo.
const BRANCH: &str = "WITH RECURSIVE branch(id) AS (
        SELECT ?1
        UNION SELECT g.id FROM clip_groups g JOIN branch ON g.parent = branch.id
        WHERE g.deleted_at IS NULL
    )";

impl Store {
    /// Every group comes right before the groups inside it. Groups beside each
    /// other are sorted by name.
    pub fn groups(&self) -> Result<Vec<Group>, Error> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT g.id, g.parent, g.name, g.hotkey,
                    (SELECT COUNT(*) FROM clips c WHERE c.group_id = g.id AND c.deleted_at IS NULL)
             FROM clip_groups g WHERE g.deleted_at IS NULL",
        )?;
        let groups = stmt.query_map([], |r| {
            Ok(Group {
                id: GroupId(r.get(0)?),
                parent: r.get::<_, Option<i64>>(1)?.map(GroupId),
                name: r.get(2)?,
                hotkey: r.get(3)?,
                clips: r.get(4)?,
            })
        })?;
        Ok(in_tree_order(groups.collect::<Result<_, _>>()?))
    }

    pub fn add_group(&mut self, parent: Option<GroupId>, name: &str) -> Result<GroupId, Error> {
        let name = group_name(name)?;
        let tx = self.begin()?;
        if let Some(parent) = parent {
            need_group(&tx, parent)?;
        }
        let id = insert_group(&tx, parent, name)?;
        tx.commit()?;
        Ok(id)
    }

    /// Finds the group at the end of a path of names, and creates what is
    /// missing on the way. Blank names are left out.
    pub fn group_at(&mut self, path: &[String]) -> Result<Option<GroupId>, Error> {
        let tx = self.begin()?;
        let at = group_at(&tx, path)?;
        tx.commit()?;
        Ok(at)
    }

    pub fn rename_group(&mut self, id: GroupId, name: &str) -> Result<(), Error> {
        let name = group_name(name)?;
        let tx = self.begin()?;
        need_group(&tx, id)?;
        tx.prepare_cached("UPDATE clip_groups SET name = ?2 WHERE id = ?1")?
            .execute(params![id.0, name])?;
        count_replaced(&tx)?;
        tx.commit()?;
        Ok(())
    }

    /// Fails with `GroupLoop` when `parent` is the group itself or inside it.
    pub fn move_group(&mut self, id: GroupId, parent: Option<GroupId>) -> Result<(), Error> {
        let tx = self.begin()?;
        need_group(&tx, id)?;
        if let Some(parent) = parent {
            need_group(&tx, parent)?;
            let inside: bool = tx
                .prepare_cached(&format!(
                    "{BRANCH} SELECT EXISTS (SELECT 1 FROM branch WHERE id = ?2)"
                ))?
                .query_row([id.0, parent.0], |r| r.get(0))?;
            if inside {
                return Err(Error::GroupLoop);
            }
        }
        tx.prepare_cached("UPDATE clip_groups SET parent = ?2 WHERE id = ?1")?
            .execute(params![id.0, parent.map(|p| p.0)])?;
        tx.commit()?;
        Ok(())
    }

    /// Removes the group and the groups inside it. With `with_clips` their clips
    /// are deleted too, and `undo_delete` brings back all of it.
    ///
    /// Without, there is no undo, so ask the user first: the groups are gone for
    /// good, and `undo_delete` would bring back whatever was deleted before. The
    /// clips stay in the history and are marked "keep", or the next expiry would
    /// remove what the group protected so far.
    pub fn remove_group(&mut self, id: GroupId, with_clips: bool) -> Result<(), Error> {
        let (tx, step) = self.begin_delete()?;
        need_group(&tx, id)?;
        if with_clips {
            for (table, group) in [("clips", "group_id"), ("clip_groups", "id")] {
                tx.prepare_cached(&format!(
                    "{BRANCH} UPDATE {table} SET deleted_at = ?2
                     WHERE {group} IN (SELECT id FROM branch) AND deleted_at IS NULL"
                ))?
                .execute([id.0, step])?;
            }
        } else {
            for change in [
                "UPDATE clips SET group_id = NULL, keep = 1 WHERE group_id",
                "UPDATE clip_groups SET parent = NULL WHERE deleted_at IS NOT NULL AND parent",
                "DELETE FROM clip_groups WHERE id",
            ] {
                tx.prepare_cached(&format!("{BRANCH} {change} IN (SELECT id FROM branch)"))?
                    .execute([id.0])?;
            }
            count_replaced(&tx)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// A clip is in one group at most, so this takes it out of the one it was in.
    pub fn set_group(&mut self, ids: &[ClipId], group: Option<GroupId>) -> Result<(), Error> {
        let tx = self.begin()?;
        if let Some(group) = group {
            need_group(&tx, group)?;
        }
        set_each(
            &tx,
            ids,
            "UPDATE clips SET group_id = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            group.map(|g| g.0),
        )?;
        Ok(tx.commit()?)
    }

    pub fn set_keep(&mut self, ids: &[ClipId], keep: bool) -> Result<(), Error> {
        let tx = self.begin()?;
        set_each(
            &tx,
            ids,
            "UPDATE clips SET keep = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            keep,
        )?;
        Ok(tx.commit()?)
    }

    /// The clips pinned to the top in their order, then those at the bottom.
    pub fn pinned(&self) -> Result<Vec<Row>, Error> {
        let mut stmt = self.conn.prepare_cached(&format!(
            "SELECT {ROW_COLUMNS} FROM clips c WHERE c.pin IS NOT NULL AND c.deleted_at IS NULL
             ORDER BY c.pin, c.pin_order"
        ))?;
        let rows = stmt.query_map([], row_from)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// New pins go after the ones already there, in the order given. A clip
    /// that is pinned to the same end keeps its place.
    pub fn set_pin(&mut self, ids: &[ClipId], pin: Option<Pin>) -> Result<(), Error> {
        let tx = self.begin()?;
        set_each(
            &tx,
            ids,
            "UPDATE clips SET pin = ?2, pin_order =
                (SELECT COALESCE(MAX(pin_order), -1) + 1 FROM clips WHERE pin = ?2)
             WHERE id = ?1 AND pin IS NOT ?2 AND deleted_at IS NULL",
            pin.map(|p| p as u8),
        )?;
        Ok(tx.commit()?)
    }

    /// Moves a pinned clip to place `to`, counted from 0 among the clips pinned
    /// to the same end. A place past the last one means the last.
    pub fn move_pin(&mut self, id: ClipId, to: u32) -> Result<(), Error> {
        let tx = self.begin()?;
        let pin: Option<i64> = tx
            .prepare_cached("SELECT pin FROM clips WHERE id = ?1 AND deleted_at IS NULL")?
            .query_row([id.0], |r| r.get(0))
            .optional()?
            .flatten();
        let pin = pin.ok_or(Error::Missing)?;
        let mut order: Vec<(i64, bool)> = tx
            .prepare_cached(
                "SELECT id, deleted_at IS NULL FROM clips
                 WHERE pin = ?1 AND id <> ?2 ORDER BY pin_order",
            )?
            .query_map([pin, id.0], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        // Deleted clips are not counted but keep their place for an undo.
        let mut places = (0..order.len()).filter(|i| order[*i].1);
        let place = places.nth(to as usize).unwrap_or(order.len());
        order.insert(place, (id.0, true));
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE clips SET pin_order = ?2 WHERE id = ?1 AND pin_order <> ?2",
            )?;
            for (place, (id, _)) in order.iter().enumerate() {
                stmt.execute(params![id, place as i64])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// A title is found by every search, beside the text of the clip.
    pub fn set_title(&mut self, id: ClipId, title: Option<&str>) -> Result<(), Error> {
        let title = title.map(str::trim).filter(|t| !t.is_empty());
        self.write(|tx| {
            let old: Option<String> = tx
                .prepare_cached("SELECT title FROM clips WHERE id = ?1 AND deleted_at IS NULL")?
                .query_row([id.0], |r| r.get(0))
                .optional()?
                .ok_or(Error::Missing)?;
            tx.prepare_cached("UPDATE clips SET title = ?2 WHERE id = ?1")?
                .execute(params![id.0, title])?;
            index_clip(tx, id.0)?;
            if old.is_some() {
                count_deleted(tx, 1)?;
            }
            Ok(())
        })?;
        self.merge_a_little();
        Ok(())
    }

    /// Makes the text the only content of the clip, so that no older formatting
    /// is left to paste. If another clip already has this text, the two become
    /// one: that other clip keeps what it holds, and its id is returned.
    pub fn set_text(&mut self, id: ClipId, text: &str) -> Result<ClipId, Error> {
        if text.is_empty() {
            return Err(Error::EmptyText);
        }
        if text.len() as u64 > self.max_clip_bytes {
            return Err(Error::TooLarge);
        }
        self.change_formats(id, |_| Ok(vec![plain_text(text)]))
    }

    /// `set_text` for a picture.
    pub fn set_image(&mut self, id: ClipId, png: &[u8]) -> Result<ClipId, Error> {
        if png.len() as u64 > self.max_clip_bytes {
            return Err(Error::TooLarge);
        }
        let image = || Format {
            name: "image/png".into(),
            data: png.into(),
        };
        self.change_formats(id, |_| Ok(vec![image()]))
    }

    /// Undoes the cleaning of a text. Like `set_text`, this can end in another
    /// clip that already has the same text. Without an original nothing changes.
    pub fn restore_original(&mut self, id: ClipId) -> Result<ClipId, Error> {
        self.change_formats(id, |tx| format_set(tx, id, true))
    }

    // `new` reads with the lock held, so nothing can change in between. If it
    // finds no formats, the clip stays as it is.
    fn change_formats(
        &mut self,
        id: ClipId,
        new: impl Fn(&Connection) -> rusqlite::Result<Vec<Format>>,
    ) -> Result<ClipId, Error> {
        let kept = self.write(|tx| {
            need_clip(tx, id)?;
            let formats = new(tx)?;
            if formats.is_empty() {
                return Ok(id);
            }
            replace_formats(tx, id, formats)
        })?;
        self.merge_a_little();
        Ok(kept)
    }

    /// Fails with `HotkeyTaken` when the keys belong to something else. Keys are
    /// compared as text, so write them the same way every time. Blank ones are
    /// taken for none.
    pub fn set_hotkey(&mut self, target: HotkeyTarget, keys: Option<&str>) -> Result<(), Error> {
        let keys = keys.filter(|k| !k.trim().is_empty());
        let tx = self.begin()?;
        if let Some(keys) = keys
            && let Some(owner) = hotkey_owner(&tx, keys)?.filter(|owner| *owner != target)
        {
            return Err(Error::HotkeyTaken(owner));
        }
        let (sql, id) = match target {
            HotkeyTarget::Clip(id) => (
                "UPDATE clips SET hotkey = ?2 WHERE id = ?1 AND deleted_at IS NULL",
                id.0,
            ),
            HotkeyTarget::Group(id) => (
                "UPDATE clip_groups SET hotkey = ?2 WHERE id = ?1 AND deleted_at IS NULL",
                id.0,
            ),
        };
        if tx.prepare_cached(sql)?.execute(params![id, keys])? == 0 {
            return Err(Error::Missing);
        }
        tx.commit()?;
        Ok(())
    }

    pub fn hotkeys(&self) -> Result<Vec<(String, HotkeyTarget)>, Error> {
        Ok(hotkeys_in(&self.conn)?)
    }

    /// The clip is removed for good at this time, in Unix milliseconds, by the
    /// next `expire`. Nothing that protects it from the usual limits helps.
    pub fn set_expires_at(&mut self, ids: &[ClipId], at: Option<i64>) -> Result<(), Error> {
        let tx = self.begin()?;
        set_each(
            &tx,
            ids,
            "UPDATE clips SET expires_at = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            at,
        )?;
        Ok(tx.commit()?)
    }

    /// Only a mark: whoever pastes the clip calls `delete_now` afterwards.
    pub fn set_wipe_after_paste(&mut self, ids: &[ClipId], on: bool) -> Result<(), Error> {
        let tx = self.begin()?;
        set_each(
            &tx,
            ids,
            "UPDATE clips SET wipe_after_paste = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            on,
        )?;
        Ok(tx.commit()?)
    }

    /// Marks a clip whose placeholders are filled in when it is pasted.
    pub fn set_template(&mut self, id: ClipId, on: bool) -> Result<(), Error> {
        let changed = self
            .conn
            .prepare_cached("UPDATE clips SET template = ?2 WHERE id = ?1 AND deleted_at IS NULL")?
            .execute(params![id.0, on])?;
        if changed == 0 {
            return Err(Error::Missing);
        }
        Ok(())
    }

    // Takes the write lock at once, so what is checked first still holds when
    // the change is made.
    pub(crate) fn begin(&mut self) -> rusqlite::Result<Transaction<'_>> {
        self.conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
    }
}

pub(crate) fn group_at(conn: &Connection, path: &[String]) -> rusqlite::Result<Option<GroupId>> {
    let mut at = None;
    for name in path.iter().filter_map(|n| group_name(n).ok()) {
        let found = conn
            .prepare_cached(
                "SELECT id FROM clip_groups
                 WHERE parent IS ?1 AND name = ?2 AND deleted_at IS NULL ORDER BY id",
            )?
            .query_row(params![at.map(|g: GroupId| g.0), name], |r| r.get(0))
            .optional()?;
        at = Some(match found {
            Some(id) => GroupId(id),
            None => insert_group(conn, at, name)?,
        });
    }
    Ok(at)
}

fn group_name(name: &str) -> Result<&str, Error> {
    match name.trim() {
        "" => Err(Error::EmptyName),
        name => Ok(name),
    }
}

fn need_group(conn: &Connection, id: GroupId) -> Result<(), Error> {
    let found = conn
        .prepare_cached("SELECT 1 FROM clip_groups WHERE id = ?1 AND deleted_at IS NULL")?
        .exists([id.0])?;
    if found { Ok(()) } else { Err(Error::Missing) }
}

fn need_clip(conn: &Connection, id: ClipId) -> Result<(), Error> {
    let found = conn
        .prepare_cached("SELECT 1 FROM clips WHERE id = ?1 AND deleted_at IS NULL")?
        .exists([id.0])?;
    if found { Ok(()) } else { Err(Error::Missing) }
}

fn replace_formats(conn: &Connection, id: ClipId, formats: Vec<Format>) -> Result<ClipId, Error> {
    let c = Capture {
        formats,
        source_app: None,
        at: 0,
        origin: Origin::default(),
    };
    let hash = c.hash();
    let twin = conn
        .prepare_cached("SELECT id, deleted_at IS NULL FROM clips WHERE hash = ?1 AND id <> ?2")?
        .query_row(params![&hash[..], id.0], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    let mut target = id;
    match twin {
        Some((twin, true)) => {
            merge(conn, id, twin)?;
            target = ClipId(twin);
            let has = format_set(conn, target, false)?;
            if c.formats.iter().all(|f| has.contains(f)) {
                // The title may be new.
                index_clip(conn, twin)?;
                return Ok(target);
            }
        }
        Some((deleted, false)) => {
            delete_in(conn, &[ClipId(deleted)])?;
        }
        None => {}
    }
    conn.prepare_cached(
        "UPDATE clips SET hash = ?2, kind = ?3, preview = ?4, size = ?5 WHERE id = ?1",
    )?
    .execute(params![
        target.0,
        &hash[..],
        c.kind() as u8,
        c.preview(),
        total_size(&c.formats) as i64
    ])?;
    delete_content(conn, "formats WHERE clip_id", target.0)?;
    add_formats(conn, target.0, &c.formats, false)?;
    index_clip(conn, target.0)?;
    count_deleted(conn, 1)?;
    Ok(target)
}

// Removes clip `from` and hands what was set on it to clip `into`, which keeps
// whatever it already has. Of two marks that remove a clip the stricter one wins,
// unless `into` is protected: nobody has marked that one. The caller puts `into`
// back into the search index.
fn merge(conn: &Connection, from: ClipId, into: i64) -> rusqlite::Result<()> {
    let mut values: Vec<Value> = conn
        .prepare_cached(
            "SELECT id, seq, used_at, keep, group_id, pin, pin_order, title, hotkey,
                    expires_at, wipe_after_paste, template
             FROM clips WHERE id = ?1",
        )?
        .query_row([from.0], |r| (0..12).map(|i| r.get(i)).collect())?;
    values[0] = into.into();
    delete_in(conn, &[from])?;
    let place = "SELECT seq FROM clips WHERE id = ?1";
    unindex(conn, conn.query_row(place, [into], |r| r.get(0))?)?;
    // Every right-hand side sees the clip as it was before this update.
    conn.prepare_cached(&format!(
        "UPDATE clips SET
            seq = MAX(seq, ?2),
            used_at = MAX(used_at, ?3),
            keep = MAX(keep, ?4),
            group_id = COALESCE(group_id, ?5),
            pin = COALESCE(pin, ?6),
            pin_order = CASE WHEN pin IS NULL THEN ?7 ELSE pin_order END,
            title = COALESCE(title, ?8),
            hotkey = COALESCE(hotkey, ?9),
            expires_at = CASE WHEN {UNPROTECTED}
                THEN MIN(COALESCE(expires_at, ?10), COALESCE(?10, expires_at))
                ELSE expires_at END,
            wipe_after_paste = CASE WHEN {UNPROTECTED}
                THEN MAX(wipe_after_paste, ?11) ELSE wipe_after_paste END,
            template = MAX(template, ?12)
         WHERE id = ?1"
    ))?
    .execute(params_from_iter(values))?;
    Ok(())
}

// The statement gets a clip as ?1 and the value as ?2.
fn set_each(
    conn: &Connection,
    ids: &[ClipId],
    sql: &str,
    value: impl ToSql,
) -> rusqlite::Result<()> {
    let mut stmt = conn.prepare_cached(sql)?;
    for id in ids {
        stmt.execute(params![id.0, value])?;
    }
    Ok(())
}

fn insert_group(
    conn: &Connection,
    parent: Option<GroupId>,
    name: &str,
) -> rusqlite::Result<GroupId> {
    conn.prepare_cached("INSERT INTO clip_groups (parent, name) VALUES (?1, ?2)")?
        .insert(params![parent.map(|p| p.0), name])
        .map(GroupId)
}

// The clip or group that has these keys. One that is deleted loses them first.
pub(crate) fn hotkey_owner(
    conn: &Connection,
    keys: &str,
) -> rusqlite::Result<Option<HotkeyTarget>> {
    // After an undo the clip has to be as safe from the limits as it was.
    for change in [
        "clips SET hotkey = NULL, keep = 1",
        "clip_groups SET hotkey = NULL",
    ] {
        conn.prepare_cached(&format!(
            "UPDATE {change} WHERE hotkey = ?1 AND deleted_at IS NOT NULL"
        ))?
        .execute([keys])?;
    }
    let mut hotkeys = hotkeys_in(conn)?.into_iter();
    Ok(hotkeys.find(|(k, _)| k == keys).map(|(_, owner)| owner))
}

fn hotkeys_in(conn: &Connection) -> rusqlite::Result<Vec<(String, HotkeyTarget)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT hotkey, id, 0 FROM clips WHERE hotkey IS NOT NULL AND deleted_at IS NULL
         UNION ALL SELECT hotkey, id, 1 FROM clip_groups
         WHERE hotkey IS NOT NULL AND deleted_at IS NULL
         ORDER BY hotkey",
    )?;
    let hotkeys = stmt.query_map([], |r| {
        let target = match r.get(2)? {
            0 => HotkeyTarget::Clip(ClipId(r.get(1)?)),
            _ => HotkeyTarget::Group(GroupId(r.get(1)?)),
        };
        Ok((r.get(0)?, target))
    })?;
    hotkeys.collect()
}

fn in_tree_order(mut groups: Vec<Group>) -> Vec<Group> {
    // Backwards, because the last one of a list is taken out first.
    groups.sort_by_cached_key(|g| Reverse((fold(&g.name), g.id)));
    let mut inside: HashMap<Option<GroupId>, Vec<Group>> = HashMap::new();
    for g in groups {
        inside.entry(g.parent).or_default().push(g);
    }
    let mut sorted = Vec::new();
    let mut waiting = inside.remove(&None).unwrap_or_default();
    while let Some(g) = waiting.pop() {
        waiting.extend(inside.remove(&Some(g.id)).unwrap_or_default());
        sorted.push(g);
    }
    sorted
}
