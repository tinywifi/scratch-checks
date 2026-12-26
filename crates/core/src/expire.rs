use crate::store::{Error, STEP_TIME, Store, delete_in, is_damage, kind_from, may_be_the_index};
use crate::{ClipId, Kind};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::cmp::Reverse;
use std::time::Instant;

const DAY_MS: i64 = 86_400_000;
const CLIPS_PER_STEP: usize = 100;
// Clips that nothing protects from the limits.
pub(crate) const UNPROTECTED: &str =
    "deleted_at IS NULL AND keep = 0 AND pin IS NULL AND group_id IS NULL AND hotkey IS NULL";

/// What may stay in the history. None stands for no limit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Limits {
    pub max_clips: Option<u32>,
    /// Since a clip was last used.
    pub max_age_days: Option<u32>,
    /// The data of the clips together, which is the sum of [`Row::size`](crate::Row::size).
    /// The file is larger than that, see [`Usage`](crate::Usage).
    pub max_total_bytes: Option<u64>,
    /// Counts instead of `max_age_days` for clips of that kind, shorter or longer.
    pub kind_age_days: Vec<(Kind, u32)>,
}

impl Limits {
    // A clip of this kind that was last used before this time is too old.
    fn oldest(&self, kind: Kind, now: i64) -> i64 {
        let own = self.kind_age_days.iter().find(|(of, _)| *of == kind);
        let days = own.map(|(_, days)| *days).or(self.max_age_days);
        days.map_or(i64::MIN, |days| {
            now.saturating_sub(i64::from(days).saturating_mul(DAY_MS))
        })
    }
}

impl Store {
    /// Removes some clips for good and returns whether there may be more; call it
    /// again until there are not. First go those whose own time has come, whatever
    /// protects them, then those over the limits, oldest first. Clips that are
    /// kept, pinned, in a group or have a hotkey are neither removed nor counted
    /// by a limit.
    ///
    /// Nothing asks the person here. Before limits that are stricter than the last
    /// ones come here, show what [`Store::over_limits`] answers for them, and go on
    /// with the old ones until the person has agreed. Do the same after an import:
    /// its clips keep the times that they had, and can be too old at once.
    ///
    /// The write lock is held for short transactions only. As with `compact`, pause
    /// 5 ms between calls, and take true as well to mean that another connection
    /// held the lock or has changed something. While one does that all the time, no
    /// clip over the limits goes.
    ///
    /// The removed text stays in the file until `compact` has run. If a clip had a
    /// time of its own, which `next_expiry` tells beforehand, start that as soon
    /// as this has returned false: such clips are often secrets. It rewrites the
    /// whole search index even for one clip, so after the limits start it at most
    /// once an hour and never after each copy, and do not call `expire` again
    /// until it is done. After an error stop, as with `compact`.
    pub fn expire(&mut self, limits: &Limits, now: i64) -> Result<bool, Error> {
        let left = self.background_step(|store| {
            // These go first, or they would count toward the limit on the number.
            // Clips that are waiting for an undo go as well.
            if store.remove_where("expires_at", "<=", now)? {
                return Ok(true);
            }
            store.remove_over_limits(limits, now)
        })?;
        Ok(left.unwrap_or(true))
    }

    /// How many clips [`Store::expire`] would remove for good with these limits.
    /// Those whose own time has come by `now` are not counted, because no limit
    /// removes them.
    pub fn over_limits(&self, limits: &Limits, now: i64) -> Result<u64, Error> {
        Ok(self.over(limits, now)?.len() as u64)
    }

    // The clips that are over the limits, the newest first.
    fn over(&self, limits: &Limits, now: i64) -> rusqlite::Result<Vec<Doomed>> {
        if *limits == Limits::default() {
            return Ok(Vec::new());
        }
        let max_bytes = limits.max_total_bytes.unwrap_or(u64::MAX);
        // Not along the index on `seq`: clips that were used again lie all over the
        // table, and each would mean another page to read.
        let mut clips = self
            .conn
            .prepare_cached(&format!(
                "SELECT id, seq, kind, used_at, size FROM clips NOT INDEXED
                 WHERE {UNPROTECTED} AND (expires_at IS NULL OR expires_at > ?1)"
            ))?
            .query_map([now], |r| {
                let size = r.get::<_, i64>(4)?.max(0) as u64;
                // These go whatever else there is, so they take no room from
                // others. Without that, one clip that can never fit would empty
                // the history.
                let alone = r.get::<_, i64>(3)? < limits.oldest(kind_from(r.get(2)?), now)
                    || size > max_bytes;
                Ok(((r.get(0)?, r.get(1)?), (!alone).then_some(size)))
            })?
            .collect::<Result<Vec<(Doomed, Option<u64>)>, _>>()?;
        clips.sort_unstable_by_key(|((_, seq), _)| Reverse(*seq));

        let mut clips_left = limits.max_clips.unwrap_or(u32::MAX);
        let mut bytes_left = max_bytes;
        clips.retain(|(_, size)| {
            let Some(size) = size else { return true };
            let stays = clips_left > 0 && *size <= bytes_left;
            if stays {
                clips_left -= 1;
                bytes_left -= size;
            } else {
                // Nor does an older clip that is smaller take the place of this one.
                clips_left = 0;
            }
            !stays
        });
        Ok(clips.into_iter().map(|(clip, _)| clip).collect())
    }

    fn remove_over_limits(&mut self, limits: &Limits, now: i64) -> Result<bool, Error> {
        let version = self.data_version()?;
        let picked = match self.picked.take() {
            Some(picked)
                if picked.limits == *limits
                    && picked.version == version
                    && picked.changes == self.conn.total_changes()
                    // The clock was ahead, and has been set right.
                    && picked.now <= now =>
            {
                picked
            }
            // This can take a while in a long history, so it runs before the lock.
            _ => Picked {
                limits: limits.clone(),
                now,
                version,
                changes: self.conn.total_changes(),
                over: self.over(limits, now)?,
            },
        };
        self.remove_picked(picked)
    }

    fn remove_picked(&mut self, mut picked: Picked) -> Result<bool, Error> {
        let over = &mut picked.over;
        let oldest: Vec<Doomed> = over.iter().rev().take(CLIPS_PER_STEP).copied().collect();
        let (past, _) = self.remove(&oldest, &still_over(picked.version))?;
        over.truncate(over.len() - past);
        // After a change elsewhere nothing was removed, and the next step looks again.
        let more =
            !over.is_empty() || (!oldest.is_empty() && self.data_version()? != picked.version);
        picked.changes = self.conn.total_changes();
        self.picked = more.then_some(picked);
        Ok(more)
    }

    // Removes some of the clips whose time in `column` is over the limit, the
    // earliest first. Returns whether there may be more to remove.
    pub(crate) fn remove_where(&self, column: &str, over: &str, limit: i64) -> Result<bool, Error> {
        let doomed = self
            .conn
            .prepare_cached(&format!(
                "SELECT id, ?1 FROM clips WHERE {column} {over} ?1 ORDER BY {column} LIMIT ?2"
            ))?
            .query_map([limit, CLIPS_PER_STEP as i64], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<Result<Vec<Doomed>, _>>()?;
        let (past, any) = self.remove(&doomed, &format!("{column} {over} ?2"))?;
        // shortcut: 100 clips on damaged pages at the old end stop the others. A
        // file with that much damage is better set aside.
        Ok(any && (past < doomed.len() || doomed.len() == CLIPS_PER_STEP))
    }

    // `still` is the condition under which a clip has to go, with its value as
    // ?2. Returns how many of them it got through before the time was up, and
    // whether damage did not stop them all.
    fn remove(&self, doomed: &[Doomed], still: &str) -> Result<(usize, bool), Error> {
        if doomed.is_empty() {
            return Ok((0, false));
        }
        // Not with `write`: its second run could be out of time before it comes to
        // the clip that stopped the first, and then the index gets the blame.
        let all_at_once = || {
            let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            let started = Instant::now();
            let mut left = doomed.iter();
            while started.elapsed() < STEP_TIME
                && let Some(clip) = left.next()
            {
                remove_unchanged(&tx, *clip, still)?;
            }
            tx.commit()?;
            Ok(doomed.len() - left.len())
        };
        if let Some(past) = self.past(may_be_the_index, all_at_once())? {
            return Ok((past, true));
        }
        // One of them lies on a damaged page and cannot be removed. The others
        // can, each on its own.
        let mut stuck = 0;
        for clip in doomed {
            match self.write(|tx| Ok(remove_unchanged(tx, *clip, still)?)) {
                Err(Error::Db(e)) if self.go_on_after(&e, is_damage) => stuck += 1,
                done => done?,
            }
        }
        Ok((doomed.len(), stuck < doomed.len()))
    }

    /// When the next clip expires on its own, so that a timer for `expire` is
    /// only needed if there is one.
    pub fn next_expiry(&self) -> Result<Option<i64>, Error> {
        Ok(self
            .conn
            .prepare_cached("SELECT MIN(expires_at) FROM clips WHERE expires_at IS NOT NULL")?
            .query_row([], |r| r.get(0))?)
    }
}

// The id of a clip, and the value it was picked for.
type Doomed = (i64, i64);

// What is left of the clips that were over the limits, the newest first. As long as
// nothing else has changed the history, the next step need not look for them again.
pub(crate) struct Picked {
    limits: Limits,
    now: i64,
    version: i64,
    changes: u64,
    over: Vec<Doomed>,
}

// The condition for `remove`, with the `seq` that the clip had. On top it keeps that
// when it is used, which `remove_over_limits` sees by `total_changes`. Once another
// connection has changed something, the limit may be kept without this clip.
fn still_over(version: i64) -> String {
    format!(
        "seq = ?2 AND {UNPROTECTED}
         AND (SELECT data_version FROM pragma_data_version) = {version}"
    )
}

fn remove_unchanged(conn: &Connection, (id, value): Doomed, still: &str) -> rusqlite::Result<()> {
    // It may have been used, protected or brought back since it was picked.
    let unchanged: bool = conn
        .prepare_cached(&format!(
            "SELECT EXISTS (SELECT 1 FROM clips WHERE id = ?1 AND {still})"
        ))?
        .query_row([id, value], |r| r.get(0))?;
    if unchanged {
        delete_in(conn, &[ClipId(id)])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Capture, Format, Origin, Pin};
    use rusqlite::hooks::Action;
    use std::collections::HashSet;
    use std::thread::sleep;

    fn store_with(clips: i64) -> Store {
        let mut store = Store::in_memory().unwrap();
        fill(&mut store, clips);
        store
    }

    fn fill(store: &mut Store, clips: i64) {
        for i in 1..=clips {
            let formats = vec![Format {
                name: "text/plain".into(),
                data: format!("clip {i}").into(),
            }];
            let clip = Capture {
                formats,
                source_app: None,
                at: i,
                origin: Origin::default(),
            };
            store.add(&clip).unwrap();
        }
    }

    // The clips to remove for a limit of one clip, the oldest first.
    fn all_but_one(store: &Store) -> Vec<Doomed> {
        let limits = Limits {
            max_clips: Some(1),
            ..Limits::default()
        };
        let mut doomed = store.over(&limits, 0).unwrap();
        doomed.reverse();
        doomed
    }

    #[test]
    fn a_slow_moment_does_not_cost_the_index() {
        let mut store = store_with(20);
        // As if clip 10 was on a damaged page.
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER damaged BEFORE DELETE ON clips WHEN OLD.id = 10
                 BEGIN SELECT RAISE(ABORT, 'no'); END",
            )
            .unwrap();
        let mut seen = HashSet::new();
        let slow_the_second_time = move |_: Action, _: &str, table: &str, id: i64| {
            if table == "clips" && !seen.insert(id) {
                sleep(STEP_TIME);
            }
        };
        store.conn.update_hook(Some(slow_the_second_time)).unwrap();
        let doomed = all_but_one(&store);
        let version = store.data_version().unwrap();
        let _ = store.remove(&doomed, &still_over(version));
        assert!(store.index_is_whole().unwrap());
    }

    #[test]
    fn a_limit_that_is_kept_by_the_time_of_the_lock_removes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = Store::open(&path).unwrap().store;
        fill(&mut store, 300);
        let limits = Limits {
            max_clips: Some(100),
            ..Limits::default()
        };
        let picked = Picked {
            limits: limits.clone(),
            now: 0,
            version: store.data_version().unwrap(),
            changes: store.conn.total_changes(),
            over: store.over(&limits, 0).unwrap(),
        };
        assert_eq!(picked.over.len(), 200);
        // Another process is faster, and now 100 clips are left that count.
        let newest: Vec<ClipId> = (101..=300).map(ClipId).collect();
        let mut other = Store::open(&path).unwrap().store;
        other.set_keep(&newest, true).unwrap();

        assert!(store.remove_picked(picked).unwrap());
        while store.expire(&limits, 0).unwrap() {}
        assert_eq!(store.recent(1000, None).unwrap().len(), 300);
    }

    #[test]
    fn nothing_over_the_limits_is_the_end_while_another_connection_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = Store::open(&path).unwrap().store;
        fill(&mut store, 5);
        let picked = Picked {
            limits: Limits::default(),
            now: 0,
            version: store.data_version().unwrap(),
            changes: store.conn.total_changes(),
            over: Vec::new(),
        };
        let mut other = Store::open(&path).unwrap().store;
        other.set_keep(&[ClipId(1)], true).unwrap();
        assert!(!store.remove_picked(picked).unwrap());
    }

    #[test]
    fn a_clip_kept_or_used_after_it_was_picked_stays() {
        let mut store = store_with(5);
        let doomed = all_but_one(&store);
        assert_eq!(doomed.len(), 4);
        store.set_keep(&[ClipId(2)], true).unwrap();
        store.touch(ClipId(3), 6).unwrap();
        store.set_pin(&[ClipId(4)], Some(Pin::Top)).unwrap();

        let still = still_over(store.data_version().unwrap());
        // On a busy computer the time of a step can be over before all have had their turn.
        let mut to_do = &doomed[..];
        while !to_do.is_empty() {
            let (past, any) = store.remove(to_do, &still).unwrap();
            assert!(any);
            to_do = &to_do[past..];
        }
        let left: Vec<i64> = store
            .recent(10, None)
            .unwrap()
            .iter()
            .map(|r| r.id.0)
            .collect();
        assert_eq!(left, [3, 5, 4, 2]);

        // The same for a purge, when an undo came first.
        store.remove(&[(5, 100)], "deleted_at < ?2").unwrap();
        assert!(store.row(ClipId(5)).unwrap().is_some());
    }

    // What a step has left for the next one.
    fn pick(store: &mut Store, limits: &Limits, now: i64) {
        store.picked = Some(Picked {
            limits: limits.clone(),
            now,
            version: store.data_version().unwrap(),
            changes: store.conn.total_changes(),
            over: store.over(limits, now).unwrap(),
        });
    }

    // Such a clip keeps its `seq`, so only `total_changes` tells.
    #[test]
    fn a_clip_on_top_that_was_used_after_it_was_picked_stays() {
        let mut store = store_with(1);
        let now = DAY_MS + 2;
        let by_age = Limits {
            max_age_days: Some(1),
            ..Limits::default()
        };
        pick(&mut store, &by_age, now);
        assert_eq!(store.picked.as_ref().unwrap().over.len(), 1);
        store.touch(ClipId(1), now).unwrap();
        while store.remove_over_limits(&by_age, now).unwrap() {}
        assert!(store.row(ClipId(1)).unwrap().is_some());
    }

    // As when two uses fall into one millisecond.
    #[test]
    fn a_clip_that_has_moved_with_its_old_time_after_it_was_picked_stays() {
        let mut store = store_with(2);
        let only_one = Limits {
            max_clips: Some(1),
            ..Limits::default()
        };
        pick(&mut store, &only_one, 0);
        assert_eq!(store.picked.as_ref().unwrap().over[0].0, 1);
        fill(&mut store, 1);
        while store.remove_over_limits(&only_one, 0).unwrap() {}
        let left = store.recent(10, None).unwrap();
        let left: Vec<_> = left.iter().map(|row| (row.id.0, row.used_at)).collect();
        assert_eq!(left, [(1, 1)]);
    }
}
