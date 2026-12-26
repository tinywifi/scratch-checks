use crate::ClipId;
use crate::before_update;
use crate::expire::UNPROTECTED;
use crate::store::{Error, Store, count_replaced, is_damage, now_ms};
use rusqlite::{Connection, Params, Transaction};
use std::ops::RangeInclusive;

/// How long a delete can be undone.
pub const UNDO_MS: i64 = 10 * 60 * 1000;

impl Store {
    /// Takes the clips out of every list and search. For `UNDO_MS` they stay in
    /// the file and `undo_delete` brings them back.
    pub fn delete(&mut self, ids: &[ClipId]) -> Result<usize, Error> {
        if ids.is_empty() {
            return Ok(0);
        }
        let (tx, step) = self.begin_delete()?;
        let mut deleted = 0;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE clips SET deleted_at = ?2 WHERE id = ?1 AND deleted_at IS NULL",
            )?;
            for id in ids {
                deleted += stmt.execute([id.0, step])?;
            }
        }
        tx.commit()?;
        Ok(deleted)
    }

    /// Deletes every clip that the limits could remove, as one step for an undo.
    /// Clips that are kept, pinned, in a group or have a hotkey stay.
    pub fn clear_history(&mut self) -> Result<usize, Error> {
        let (tx, step) = self.begin_delete()?;
        let deleted = tx
            .prepare_cached(&format!(
                "UPDATE clips SET deleted_at = ?1 WHERE {UNPROTECTED}"
            ))?
            .execute([step])?;
        tx.commit()?;
        self.cleared = true;
        Ok(deleted)
    }

    /// The same without an undo, also for what was deleted before. This is for a
    /// history that has to be gone when Hoardling quits. The copy from before an
    /// update goes as with `forget_deleted`, the clips themselves with
    /// `purge_deleted` and `compact`.
    ///
    /// After [`Error::Io`] the history is cleared, but the copy is still there.
    /// Go on as without the error, and call this again to delete the copy.
    pub fn clear_for_good(&mut self) -> Result<usize, Error> {
        let deleted = self.clear_history()?;
        self.forget_deleted()?;
        Ok(deleted)
    }

    /// Ends the undo like `end_undo`, and deletes the copy from before an update,
    /// which still has the deleted clips. For a person who wants them gone now.
    /// The copy stays if a history that was set aside later lies beside it, or if a
    /// [`Rescue`](crate::Rescue) from it is not done: call `forget_recovered` first
    /// if the person does not want the rest. After [`Error::Io`] the undo has
    /// ended, but a copy is still there. [`Store::copies_before_update`] tells in
    /// both cases which ones.
    pub fn forget_deleted(&mut self) -> Result<(), Error> {
        self.end_undo()?;
        let copies = before_update::deletable(&self.conn)?;
        let removed = copies.iter().map(|copy| before_update::remove(&copy.path));
        // One that is stuck does not keep the others.
        Ok(removed.fold(Ok(()), std::io::Result::and)?)
    }

    /// Whether `clear_history` has run since the last call. A copy from before it that is not in the
    /// history yet must not get there any more.
    pub fn take_cleared(&mut self) -> bool {
        std::mem::take(&mut self.cleared)
    }

    /// How many clips there are, without the deleted ones.
    pub fn clips(&self) -> Result<u64, Error> {
        self.count("clips WHERE deleted_at IS NULL")
    }

    /// How many clips `clear_history` would delete.
    pub fn clearable(&self) -> Result<u64, Error> {
        self.count(&format!("clips WHERE {UNPROTECTED}"))
    }

    /// How many deleted clips and groups are still in the file, also those that no undo can
    /// bring back any more. `end_undo` and then `purge_deleted` remove them all.
    pub fn deleted_waiting(&self) -> Result<u64, Error> {
        let clips = self.count("clips WHERE deleted_at IS NOT NULL")?;
        Ok(clips + self.count("clip_groups WHERE deleted_at IS NOT NULL")?)
    }

    fn count(&self, what: &str) -> Result<u64, Error> {
        let found: i64 = self
            .conn
            .prepare_cached(&format!("SELECT COUNT(*) FROM {what}"))?
            .query_row([], |r| r.get(0))?;
        Ok(found.max(0) as u64)
    }

    /// Brings back what the last delete removed and returns how many clips that
    /// were, which is 0 for an empty group. Called again, it undoes the delete
    /// before that one. None means that there is nothing to undo.
    pub fn undo_delete(&mut self) -> Result<Option<usize>, Error> {
        let span = undo_span(now_ms(), self.undo_ended);
        let tx = self.begin()?;
        let Some(step) = last_step(&tx, &span)? else {
            return Ok(None);
        };
        // After a wrong clock the group around it can still be deleted. A group
        // would be out of sight in there, and a clip would go on counting as
        // protected until the purge.
        take_out_of_groups(&tx, "deleted_at = ?1", "deleted_at <> ?1", [step])?;
        tx.prepare_cached("UPDATE clip_groups SET deleted_at = NULL WHERE deleted_at = ?1")?
            .execute([step])?;
        let restored = tx
            .prepare_cached("UPDATE clips SET deleted_at = NULL WHERE deleted_at = ?1")?
            .execute([step])?;
        tx.commit()?;
        Ok(Some(restored))
    }

    /// Ends the undo for everything that is deleted by now, so that
    /// `purge_deleted` removes it as well. This is for the start, where it covers
    /// what earlier sessions deleted.
    pub fn end_undo(&mut self) -> Result<(), Error> {
        let span = undo_span(now_ms(), self.undo_ended);
        if let Some(step) = last_step(&self.conn, &span)? {
            self.undo_ended = step;
        }
        Ok(())
    }

    /// How far `end_undo` has gone, for `end_undo_until` on the next `Store` for this history.
    pub fn undo_ended(&self) -> i64 {
        self.undo_ended
    }

    pub fn end_undo_until(&mut self, ended: i64) {
        self.undo_ended = self.undo_ended.max(ended);
    }

    /// Removes for good some of what can no longer be undone, oldest first, and
    /// returns whether there may be more; call it again until there is not. That
    /// is every delete more than `UNDO_MS` away from `now`. One in the future
    /// comes from a clock that was wrong, and would otherwise stay for as long.
    ///
    /// The store runs no timer, so call this at the start, after `end_undo`, and a
    /// little more than `UNDO_MS` after each delete. The write lock is held for
    /// short transactions only. As with `compact`, pause 5 ms between calls, and
    /// take true as well to mean that another connection held the lock.
    ///
    /// The removed text stays in the file until `compact` has run. Start that
    /// after the last step, because it goes through the whole search index. After
    /// an error stop, as with `compact`.
    pub fn purge_deleted(&mut self, now: i64) -> Result<bool, Error> {
        let left = self.background_step(|store| store.purge_step(now))?;
        Ok(left.unwrap_or(true))
    }

    fn purge_step(&self, now: i64) -> Result<bool, Error> {
        let span = undo_span(now, self.undo_ended);
        if self.remove_where("deleted_at", "<", *span.start())?
            || self.remove_where("deleted_at", ">", *span.end())?
        {
            return Ok(true);
        }
        match self.write(|tx| Ok(purge_groups(tx, &span)?)) {
            // A clip of theirs lies on a damaged page. The groups stay, too.
            Err(Error::Db(e)) if self.go_on_after(&e, is_damage) => {}
            purged => purged?,
        }
        Ok(false)
    }

    // A delete is known by its time, so two of them may not share one.
    pub(crate) fn begin_delete(&mut self) -> Result<(Transaction<'_>, i64), Error> {
        let now = now_ms();
        let span = undo_span(now, self.undo_ended);
        let tx = self.begin()?;
        let after_last = last_step(&tx, &span)?.map_or(now, |step| step + 1);
        Ok((tx, after_last.max(now).max(*span.start())))
    }
}

// The deletes that an undo may take. The purge takes all others, so an undo
// never finds one that is half gone. `ended` is the last that was given up.
fn undo_span(now: i64, ended: i64) -> RangeInclusive<i64> {
    let start = now.saturating_sub(UNDO_MS);
    let end = now.saturating_add(UNDO_MS);
    // Further ahead than that, the clock has been set back in the meantime, and
    // new deletes would count as given up too.
    if ended < end {
        start.max(ended + 1)..=end
    } else {
        start..=end
    }
}

fn last_step(conn: &Connection, span: &RangeInclusive<i64>) -> rusqlite::Result<Option<i64>> {
    conn.prepare_cached(
        "SELECT MAX(step) FROM (
            SELECT MAX(deleted_at) AS step FROM clips WHERE deleted_at >= ?1 AND deleted_at <= ?2
            UNION ALL SELECT MAX(deleted_at) FROM clip_groups
            WHERE deleted_at >= ?1 AND deleted_at <= ?2)",
    )?
    .query_row([span.start(), span.end()], |r| r.get(0))
}

// Only runs once their clips are gone, except for those that an undo may still
// bring back.
fn purge_groups(conn: &Connection, span: &RangeInclusive<i64>) -> rusqlite::Result<()> {
    let due = "deleted_at < ?1 OR deleted_at > ?2";
    let span = [*span.start(), *span.end()];
    take_out_of_groups(conn, "TRUE", due, span)?;
    let removed = conn
        .prepare_cached(&format!("DELETE FROM clip_groups WHERE {due}"))?
        .execute(span)?;
    if removed > 0 {
        count_replaced(conn)?;
    }
    Ok(())
}

// Without the mark "keep" the next expiry would remove what the group protected.
fn take_out_of_groups(
    conn: &Connection,
    what: &str,
    groups: &str,
    params: impl Params + Copy,
) -> rusqlite::Result<()> {
    for (change, group) in [
        ("clips SET group_id = NULL, keep = 1", "group_id"),
        ("clip_groups SET parent = NULL", "parent"),
    ] {
        conn.prepare_cached(&format!(
            "UPDATE {change} WHERE {what}
             AND {group} IN (SELECT id FROM clip_groups WHERE {groups})"
        ))?
        .execute(params)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clock_set_back_far_gives_new_deletes_their_undo() {
        let (now, hour) = (1_800_000_000_000, 3_600_000);
        assert_eq!(*undo_span(now, i64::MIN).start(), now - UNDO_MS);
        assert_eq!(*undo_span(now, now - hour).start(), now - UNDO_MS);
        assert_eq!(*undo_span(now, now + 1000).start(), now + 1001);
        assert_eq!(*undo_span(now, now + hour).start(), now - UNDO_MS);
        assert_eq!(*undo_span(i64::MAX, i64::MAX).end(), i64::MAX);
    }
}
