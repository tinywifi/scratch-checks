use hoardling_core::{CleanUp, UNDO_MS};
use std::time::{Duration, Instant};

/// Between two steps, so that another program that waits for the file gets its turn.
const PAUSE: Duration = Duration::from_millis(5);
/// While another program has the file locked.
const LOCKED_PAUSE: Duration = Duration::from_millis(250);
/// After this long the lock is there to stay for a while.
const PATIENCE: Duration = Duration::from_secs(60);
const LATER: Duration = Duration::from_secs(300);
/// Getting a single clip out of the file rewrites the whole search index. This is also how often
/// clips that got too old are looked for while nothing else happens.
const HOUR: Duration = Duration::from_secs(3600);
/// A little more than a delete can be undone, or the purge would come too early for it.
pub const UNDO: Duration = Duration::from_millis(UNDO_MS as u64 + 1000);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chore {
    /// Removes the deleted clips that no undo can bring back any more.
    Purge,
    /// Removes clips whose time has come, and those over the limits.
    Expire,
    /// Gets what was removed out of the file.
    Compact,
}

struct UnderWay {
    chore: Chore,
    step_at: Instant,
    /// When it last got on.
    since: Instant,
    /// The clips that it removes had a time of their own, so they may be secrets.
    urgent: bool,
}

/// Which clean-up step the history needs next, and when. A chore that has begun is finished before
/// the next one begins, except that a clip's own time does not wait for `Compact`, nor anything for a
/// `Purge` or an `Expire` that was put off.
pub struct Tidy {
    idle: Duration,
    undo: Duration,
    has_age_limit: bool,
    under_way: Option<UnderWay>,
    purge_at: Option<Instant>,
    expire_at: Option<Instant>,
    compact_at: Option<Instant>,
    /// When the next clip expires on its own.
    own_time: Option<Instant>,
    own_time_from: Instant,
    last_delete: Option<Instant>,
    last_compacted: Instant,
    failed: bool,
}

impl Tidy {
    /// Begins with what an earlier run may have left behind.
    pub fn new(idle: Duration, undo: Duration, has_age_limit: bool, now: Instant) -> Tidy {
        let mut tidy = Tidy {
            idle,
            undo,
            has_age_limit,
            under_way: None,
            purge_at: None,
            expire_at: Some(now + idle),
            compact_at: None,
            own_time: None,
            own_time_from: now,
            last_delete: None,
            last_compacted: now,
            failed: false,
        };
        tidy.begin(Chore::Purge, now);
        tidy
    }

    /// `None` when nothing is left to do until something changes.
    pub fn due(&self) -> Option<(Chore, Instant)> {
        if self.failed {
            return None;
        }
        if let Some(at_work) = &self.under_way {
            // The expiry starts it again.
            return match self.own_time {
                Some(at) if at_work.chore == Chore::Compact && at <= at_work.step_at => {
                    Some((Chore::Expire, at))
                }
                _ => Some((at_work.chore, at_work.step_at)),
            };
        }
        let expire_at = self.expire_at.into_iter().chain(self.own_time).min();
        [
            (Chore::Purge, self.purge_at),
            (Chore::Expire, expire_at),
            (Chore::Compact, self.compact_at),
        ]
        .into_iter()
        .filter_map(|(chore, at)| Some((chore, at?)))
        .min_by_key(|(_, at)| *at)
    }

    /// The chore whose step has to be done now. `step_done` or `try_later` follows.
    pub fn start_step(&mut self, now: Instant) -> Option<Chore> {
        let (chore, _) = self.due()?;
        if self.under_way.as_ref().is_none_or(|w| w.chore != chore) {
            self.begin(chore, now);
        }
        Some(chore)
    }

    fn begin(&mut self, chore: Chore, now: Instant) {
        let urgent = chore == Chore::Expire && self.own_time.is_some_and(|at| at <= now);
        match chore {
            Chore::Purge => self.purge_at = None,
            Chore::Expire => self.expire_at = None,
            Chore::Compact => self.compact_at = None,
        }
        self.under_way = Some(UnderWay {
            chore,
            step_at: now,
            since: now,
            urgent,
        });
    }

    /// They stay in the file until the person cannot take it back any more. Further deletes until
    /// then all go together, that long after the last one.
    pub fn clips_deleted(&mut self, now: Instant) {
        self.last_delete = Some(now);
        self.purge_at.get_or_insert(now + self.undo);
    }

    /// Nothing brings them back, so they leave the file at once. What was under way comes after that.
    pub fn clips_removed(&mut self, now: Instant) {
        match self.under_way.take().map(|work| work.chore) {
            Some(Chore::Purge) => self.purge_at = Some(now),
            Some(Chore::Expire) => self.expire_at = Some(now),
            Some(Chore::Compact) | None => {}
        }
        self.begin(Chore::Compact, now);
    }

    pub fn clip_added(&mut self, now: Instant) {
        self.apply_limits(now + self.idle);
    }

    pub fn apply_limits(&mut self, at: Instant) {
        self.expire_at = Some(at);
    }

    /// They count after a while without a job, as after a copy. So a number that the person mistyped
    /// and corrects right away removes nothing.
    pub fn limits_changed(&mut self, has_age_limit: bool, now: Instant) {
        self.has_age_limit = has_age_limit;
        let stopped = self.under_way.take_if(|work| work.chore == Chore::Expire);
        if stopped.is_some_and(|work| work.urgent) {
            // It may have removed the clip already.
            self.begin(Chore::Compact, now);
        }
        self.apply_limits(now + self.idle);
    }

    /// When the next clip expires on its own, if there is one. Nothing puts that off. `tried` for one
    /// whose time had come at the last expiry: it cannot be removed, so it has to wait.
    pub fn expires_next(&mut self, at: Option<Instant>, tried: bool) {
        self.own_time = at.map(|at| {
            if tried {
                at.max(self.own_time_from)
            } else {
                at
            }
        });
    }

    /// Something is gone for good that may be a secret, so it leaves the file at once.
    pub fn purge_now(&mut self, now: Instant) {
        if self
            .under_way
            .take_if(|w| w.chore == Chore::Expire)
            .is_some()
        {
            self.expire_at = Some(now);
        }
        self.begin(Chore::Purge, now);
    }

    /// The last one has left some. They were too new for it by the clock, which may have been set
    /// back, or they cannot be removed.
    pub fn purge_again(&mut self, now: Instant) {
        self.purge_at.get_or_insert(now + self.undo);
    }

    /// The history is in use, so what has not begun can wait.
    pub fn disturbed(&mut self, now: Instant) {
        for at in [&mut self.expire_at, &mut self.compact_at] {
            *at = at.map(|at| at.max(now + self.idle));
        }
    }

    /// `Done` and `Damaged` both mean that no other step would do anything.
    pub fn step_done(&mut self, step: CleanUp, now: Instant) {
        let Some(at_work) = &mut self.under_way else {
            return;
        };
        let (chore, urgent) = (at_work.chore, at_work.urgent);
        match step {
            CleanUp::More | CleanUp::Locked => {
                // The other two take a lock for more work.
                if step == CleanUp::More && chore == Chore::Compact {
                    at_work.since = now;
                }
                let pause = if step == CleanUp::More {
                    PAUSE
                } else {
                    LOCKED_PAUSE
                };
                at_work.step_at = now + pause;
                if now.saturating_duration_since(at_work.since) >= PATIENCE {
                    self.try_later(now);
                }
                return;
            }
            CleanUp::Done | CleanUp::Damaged => self.under_way = None,
        }
        match chore {
            Chore::Purge => {
                let last = self.last_delete.map(|at| at + self.undo);
                if self.purge_at.is_none() {
                    self.purge_at = last.filter(|at| *at > now);
                }
                self.begin(Chore::Compact, now);
            }
            // The time can also have come while it was put off.
            Chore::Expire if urgent || self.own_time.is_some_and(|at| at <= now) => {
                // One that cannot be removed would come up again at once.
                self.own_time_from = now + PATIENCE;
                self.own_time = None;
                self.begin(Chore::Compact, now);
            }
            Chore::Expire => self.compact_at = Some(now.max(self.last_compacted + HOUR)),
            Chore::Compact => {
                self.last_compacted = now;
                self.compact_at = None;
                if self.has_age_limit {
                    self.expire_at.get_or_insert(now + HOUR);
                }
            }
        }
    }

    /// For a file that another program has locked.
    pub fn try_later(&mut self, now: Instant) {
        let at = now + LATER;
        match &mut self.under_way {
            Some(work) if work.chore == Chore::Purge => {
                self.under_way = None;
                self.purge_at = Some(at);
            }
            Some(work) if work.chore == Chore::Expire => {
                let urgent = work.urgent || self.own_time.is_some_and(|at| at <= now);
                self.under_way = None;
                self.expire_at = Some(at);
                if urgent {
                    // That clip waits too if it is still there. If it has gone, it is still in the file.
                    self.own_time = None;
                    self.own_time_from = at;
                    self.begin(Chore::Compact, at);
                }
            }
            Some(work) => {
                work.step_at = at;
                work.since = at;
            }
            None => {}
        }
    }

    /// No more steps until the next start: a file that is damaged or read-only stays that way.
    pub fn give_up(&mut self) {
        self.failed = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CleanUp::{Damaged, Done, Locked, More};

    const IDLE: Duration = Duration::from_secs(30);
    const MINUTE: Duration = Duration::from_secs(60);

    /// One that has done what comes at the start.
    fn tidy(has_age_limit: bool) -> (Tidy, Instant) {
        let start = Instant::now();
        let mut tidy = Tidy::new(IDLE, UNDO, has_age_limit, start);
        for chore in [Chore::Purge, Chore::Compact] {
            assert_eq!(next(&tidy, start), Some((chore, Duration::ZERO)));
            step(&mut tidy, start, Done);
        }
        (tidy, start)
    }

    fn next(tidy: &Tidy, start: Instant) -> Option<(Chore, Duration)> {
        let (chore, at) = tidy.due()?;
        Some((chore, at - start))
    }

    fn step(tidy: &mut Tidy, at: Instant, came_to: CleanUp) {
        assert!(tidy.due().is_some_and(|(_, due)| due <= at), "too early");
        tidy.start_step(at);
        tidy.step_done(came_to, at);
    }

    #[test]
    fn a_start_finishes_the_last_clean_up_and_then_rests() {
        let start = Instant::now();
        let mut tidy = Tidy::new(IDLE, UNDO, false, start);
        assert_eq!(next(&tidy, start), Some((Chore::Purge, Duration::ZERO)));
        tidy.disturbed(start);
        step(&mut tidy, start, More);
        assert_eq!(next(&tidy, start), Some((Chore::Purge, PAUSE)));
        step(&mut tidy, start + PAUSE, Done);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, PAUSE)));
        step(&mut tidy, start + PAUSE, Done);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, IDLE)));

        step(&mut tidy, start + IDLE, More);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, IDLE + PAUSE)));
        step(&mut tidy, start + IDLE + PAUSE, Done);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, HOUR + PAUSE)));
        step(&mut tidy, start + HOUR + PAUSE, Done);
        assert_eq!(next(&tidy, start), None);
        tidy.disturbed(start + HOUR);
        assert_eq!(next(&tidy, start), None);
    }

    #[test]
    fn clips_get_too_old_while_nothing_happens() {
        let (mut tidy, start) = tidy(true);
        step(&mut tidy, start + IDLE, Done);
        step(&mut tidy, start + HOUR, Done);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, 2 * HOUR)));
        step(&mut tidy, start + 2 * HOUR, Done);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, 2 * HOUR)));
    }

    #[test]
    fn what_was_removed_for_good_leaves_the_file_at_once() {
        let (mut tidy, start) = tidy(false);
        tidy.purge_now(start);
        tidy.disturbed(start);
        assert_eq!(next(&tidy, start), Some((Chore::Purge, Duration::ZERO)));
        step(&mut tidy, start, Done);
        // Again, since what comes now is not deleted yet for the clean-up that has begun.
        tidy.purge_now(start);
        for chore in [Chore::Purge, Chore::Compact] {
            assert_eq!(next(&tidy, start), Some((chore, Duration::ZERO)));
            step(&mut tidy, start, Done);
        }
        // The limits are applied after it.
        step(&mut tidy, start + IDLE, More);
        tidy.purge_now(start + IDLE);
        for chore in [Chore::Purge, Chore::Compact, Chore::Expire] {
            assert_eq!(next(&tidy, start), Some((chore, IDLE)));
            step(&mut tidy, start + IDLE, Done);
        }
    }

    #[test]
    fn deleted_clips_that_a_purge_has_left_get_another_one() {
        let (mut tidy, start) = tidy(false);
        step(&mut tidy, start + IDLE, Done);
        tidy.purge_again(start + MINUTE);
        assert_eq!(next(&tidy, start), Some((Chore::Purge, UNDO + MINUTE)));
        // Not later because somebody looks again.
        tidy.purge_again(start + 2 * MINUTE);
        assert_eq!(next(&tidy, start), Some((Chore::Purge, UNDO + MINUTE)));
    }

    #[test]
    fn deleted_clips_leave_once_no_undo_can_bring_them_back() {
        let (mut tidy, start) = tidy(false);
        step(&mut tidy, start + IDLE, Done);
        tidy.clips_deleted(start + MINUTE);
        tidy.clips_deleted(start + 2 * MINUTE);
        // Not for copies and searches that go on either.
        tidy.disturbed(start + UNDO);
        assert_eq!(next(&tidy, start), Some((Chore::Purge, UNDO + MINUTE)));
        step(&mut tidy, start + UNDO + MINUTE, Done);
        // What it removed leaves the file at once, and clips expire only afterwards.
        tidy.clip_added(start);
        tidy.disturbed(start + UNDO + MINUTE);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, UNDO + MINUTE)));
        tidy.clips_deleted(start + UNDO + MINUTE);
        step(&mut tidy, start + UNDO + MINUTE, Done);
        // The second delete was too new for that one, and the third too.
        tidy.expire_at = None;
        assert_eq!(next(&tidy, start), Some((Chore::Purge, UNDO + 2 * MINUTE)));
        step(&mut tidy, start + UNDO + 2 * MINUTE, Done);
        step(&mut tidy, start + UNDO + 2 * MINUTE, Done);
        let last = 2 * UNDO + MINUTE;
        assert_eq!(next(&tidy, start), Some((Chore::Purge, last)));
        step(&mut tidy, start + last, Done);
        step(&mut tidy, start + last, Done);
        assert_eq!(next(&tidy, start), None);
    }

    #[test]
    fn clips_that_no_undo_brings_back_leave_the_file_at_once() {
        let (mut tidy, start) = tidy(false);
        tidy.clips_removed(start);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, Duration::ZERO)));
        step(&mut tidy, start, Done);

        // In the middle of a clean-up that would wait for an hour with this part of it.
        step(&mut tidy, start + IDLE, More);
        tidy.clips_removed(start + IDLE);
        for chore in [Chore::Compact, Chore::Expire] {
            assert_eq!(next(&tidy, start), Some((chore, IDLE)));
            step(&mut tidy, start + IDLE, Done);
        }
        tidy.clips_deleted(start + HOUR);
        let purge_at = HOUR + UNDO;
        step(&mut tidy, start + purge_at, More);
        tidy.clips_removed(start + purge_at);
        for chore in [Chore::Compact, Chore::Purge, Chore::Compact] {
            assert_eq!(next(&tidy, start), Some((chore, purge_at)));
            step(&mut tidy, start + purge_at, Done);
        }
    }

    #[test]
    fn a_clip_with_its_own_time_leaves_the_file_when_that_comes() {
        let (mut tidy, start) = tidy(false);
        step(&mut tidy, start + IDLE, Done);
        tidy.expires_next(Some(start + MINUTE), false);
        tidy.disturbed(start + MINUTE);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, MINUTE)));
        step(&mut tidy, start + MINUTE, More);
        step(&mut tidy, start + MINUTE + PAUSE, Done);
        // Not only after an hour, as for the limits.
        let done = MINUTE + PAUSE;
        assert_eq!(next(&tidy, start), Some((Chore::Compact, done)));
        step(&mut tidy, start + done, Done);

        // It lies on a damaged page and is still there.
        tidy.expires_next(Some(start + MINUTE), true);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, done + PATIENCE)));
        // The next clip does not wait for that.
        let second = done + 5 * PAUSE;
        tidy.expires_next(Some(start + second), false);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, second)));
    }

    #[test]
    fn a_clips_own_time_does_not_wait_for_a_long_clean_up() {
        let start = Instant::now();
        let mut tidy = Tidy::new(IDLE, UNDO, false, start);
        step(&mut tidy, start, Done);
        // Another program reads the file.
        step(&mut tidy, start, Locked);
        tidy.expires_next(Some(start + MINUTE), false);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, LOCKED_PAUSE)));
        step(&mut tidy, start + MINUTE, Locked);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, MINUTE)));
        step(&mut tidy, start + MINUTE, Done);
        tidy.expires_next(None, false);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, MINUTE)));
    }

    #[test]
    fn a_clips_own_time_does_not_wait_for_a_purge_that_was_put_off() {
        let start = Instant::now();
        let mut tidy = Tidy::new(IDLE, UNDO, false, start);
        step(&mut tidy, start, More);
        // The lock is gone after a minute.
        step(&mut tidy, start + PATIENCE, Locked);
        step(&mut tidy, start + PATIENCE, Done);
        tidy.expires_next(Some(start + 2 * MINUTE), false);
        for chore in [Chore::Expire, Chore::Compact] {
            assert_eq!(next(&tidy, start), Some((chore, 2 * MINUTE)));
            step(&mut tidy, start + 2 * MINUTE, Done);
        }
        tidy.expires_next(None, false);
        let later = PATIENCE + LATER;
        assert_eq!(next(&tidy, start), Some((Chore::Purge, later)));
    }

    #[test]
    fn a_clips_own_time_does_not_wait_for_an_expiry_that_was_put_off() {
        let (mut tidy, start) = tidy(false);
        step(&mut tidy, start + IDLE, Locked);
        tidy.try_later(start + IDLE);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, IDLE + LATER)));
        tidy.expires_next(Some(start + MINUTE), false);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, MINUTE)));
    }

    #[test]
    fn a_clips_own_time_that_was_put_off_waits_and_that_of_another_one_does_not() {
        let (mut tidy, start) = tidy(false);
        step(&mut tidy, start + IDLE, Done);
        tidy.expires_next(Some(start + MINUTE), false);
        step(&mut tidy, start + MINUTE, Locked);
        step(&mut tidy, start + 2 * MINUTE, Locked);
        let later = 2 * MINUTE + LATER;
        tidy.expires_next(Some(start + MINUTE), true);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, later)));
        tidy.expires_next(Some(start + 3 * MINUTE), false);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, 3 * MINUTE)));
        // The first step can have removed it.
        tidy.expires_next(None, false);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, later)));
    }

    #[test]
    fn a_time_that_comes_while_the_expiry_is_put_off_is_urgent() {
        let (mut tidy, start) = tidy(false);
        step(&mut tidy, start + IDLE, Locked);
        tidy.expires_next(Some(start + 2 * MINUTE), false);
        step(&mut tidy, start + IDLE + PATIENCE, Locked);
        let at = IDLE + PATIENCE + LATER;
        step(&mut tidy, start + at, Done);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, at)));
    }

    #[test]
    fn new_limits_during_an_urgent_expiry_leave_it_urgent() {
        let (mut tidy, start) = tidy(false);
        step(&mut tidy, start + IDLE, Done);
        tidy.expires_next(Some(start + MINUTE), false);
        step(&mut tidy, start + MINUTE, More);
        // The clip has gone with that step, so there is no next time.
        tidy.limits_changed(false, start + MINUTE);
        tidy.expires_next(None, false);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, MINUTE)));
        step(&mut tidy, start + MINUTE, Done);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, MINUTE + IDLE)));
    }

    #[test]
    fn copies_are_checked_once_it_is_quiet() {
        let (mut tidy, start) = tidy(false);
        tidy.clip_added(start + IDLE);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, 2 * IDLE)));
        tidy.disturbed(start + 2 * IDLE);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, 3 * IDLE)));
        tidy.apply_limits(start + 2 * IDLE);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, 2 * IDLE)));
    }

    #[test]
    fn a_locked_file_is_left_alone_for_a_while() {
        let start = Instant::now();
        let mut tidy = Tidy::new(IDLE, UNDO, false, start);
        step(&mut tidy, start, Done);
        step(&mut tidy, start, Locked);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, LOCKED_PAUSE)));
        step(&mut tidy, start + PATIENCE, Locked);
        let later = PATIENCE + LATER;
        assert_eq!(next(&tidy, start), Some((Chore::Compact, later)));
        step(&mut tidy, start + later, More);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, later + PAUSE)));
        // A long clean-up that gets on is not put off.
        let long = later + 2 * PATIENCE;
        step(&mut tidy, start + long, More);
        assert_eq!(next(&tidy, start), Some((Chore::Compact, long + PAUSE)));
    }

    #[test]
    fn an_expiry_that_does_not_get_on_is_left_alone_for_a_while() {
        let (mut tidy, start) = tidy(false);
        step(&mut tidy, start + IDLE, More);
        step(&mut tidy, start + IDLE + PATIENCE, More);
        let later = IDLE + PATIENCE + LATER;
        assert_eq!(next(&tidy, start), Some((Chore::Expire, later)));
    }

    #[test]
    fn changed_limits_wait_for_a_quiet_moment() {
        let (mut tidy, start) = tidy(false);
        // In the middle of the clean-up by the old ones.
        tidy.apply_limits(start);
        step(&mut tidy, start, More);
        tidy.limits_changed(true, start);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, IDLE)));
        step(&mut tidy, start + IDLE, Done);
        step(&mut tidy, start + HOUR, Done);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, 2 * HOUR)));
    }

    #[test]
    fn a_damaged_file_is_cleaned_as_far_as_it_goes_and_an_error_ends_it() {
        let start = Instant::now();
        let mut tidy = Tidy::new(IDLE, UNDO, true, start);
        step(&mut tidy, start, Done);
        step(&mut tidy, start, Damaged);
        assert_eq!(next(&tidy, start), Some((Chore::Expire, IDLE)));
        tidy.give_up();
        assert_eq!(tidy.due(), None);
        tidy.clips_deleted(start);
        tidy.clip_added(start);
        assert_eq!(tidy.due(), None);
    }
}
