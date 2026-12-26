//! One list of everything that is due later, so that the app sets one timer at
//! most, and none while the list is empty.
//!
//! Times are clock times, because other timers stand still while the computer
//! sleeps. A clock set forward makes things due early. After a clock set back,
//! nothing waits longer than its own delay again.

use std::time::{Duration, SystemTime};

/// `skip-next` waits this long for a copy.
pub const SKIP_FOR: Duration = Duration::from_secs(60);
const IDLE_FOR: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// With the number of the copy that is to go.
    ClearClipboard(i64),
    /// `skip-next` gave up waiting for a copy.
    SkipEnded,
    /// The feature with this id was idle long enough to be released.
    Release(&'static str),
}

#[derive(Debug)]
struct Item {
    what: Due,
    at: SystemTime,
    after: Duration,
}

impl Item {
    fn clears(&self) -> bool {
        matches!(self.what, Due::ClearClipboard(_))
    }

    fn wait(&self, now: SystemTime) -> Duration {
        let left = self.at.duration_since(now).unwrap_or_default();
        left.min(self.after)
    }

    /// Also moves the end closer after a clock set back.
    fn settle(&mut self, now: SystemTime) -> Duration {
        let wait = self.wait(now);
        if !wait.is_zero() {
            self.at = now + wait;
        }
        wait
    }
}

#[derive(Debug, Default)]
pub struct Timers {
    items: Vec<Item>,
    keeps_clipboard: bool,
}

impl Timers {
    /// Replaces a clearing that was still waiting. 0 is a number that could not be read, and nobody
    /// could tell that copy from a newer one.
    pub fn clear_clipboard(&mut self, number: i64, after: Duration, now: SystemTime) {
        self.drop_clearing();
        if number != 0 {
            self.add(Due::ClearClipboard(number), after, now);
        }
    }

    pub fn drop_clearing(&mut self) {
        self.items.retain(|item| !item.clears());
    }

    /// While this is on, a clearing waits, however late it gets.
    pub fn keep_clipboard(&mut self, on: bool) {
        self.keeps_clipboard = on;
    }

    pub fn skip_next(&mut self, now: SystemTime) {
        self.add(Due::SkipEnded, SKIP_FOR, now);
    }

    pub fn drop_skip(&mut self) {
        self.items.retain(|item| item.what != Due::SkipEnded);
    }

    /// Call it when a feature has finished some work.
    pub fn used(&mut self, feature: &'static str, now: SystemTime) {
        self.add(Due::Release(feature), IDLE_FOR, now);
    }

    fn add(&mut self, what: Due, after: Duration, now: SystemTime) {
        self.items.retain(|item| item.what != what);
        self.items.push(Item {
            what,
            // A delay past the end of time is due at once, which errs towards
            // clearing.
            at: now.checked_add(after).unwrap_or(now),
            after,
        });
    }

    /// How long until something is due. `None` when the app needs no timer.
    pub fn next(&mut self, now: SystemTime) -> Option<Duration> {
        let keeps = self.keeps_clipboard;
        let running = self
            .items
            .iter_mut()
            .filter(|item| !(keeps && item.clears()));
        running.map(|item| item.settle(now)).min()
    }

    /// Takes off the list what is due.
    pub fn take(&mut self, now: SystemTime) -> Vec<Due> {
        let keeps = self.keeps_clipboard;
        let is_due = |item: &mut Item| !(keeps && item.clears()) && item.settle(now).is_zero();
        self.items
            .extract_if(.., is_due)
            .map(|item| item.what)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    const HOUR: Duration = Duration::from_secs(3600);

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_000_000 + secs)
    }

    fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    #[test]
    fn no_timer_without_need() {
        let mut timers = Timers::default();
        assert_eq!(timers.next(at(0)), None);
        timers.used("ocr", at(0));
        timers.clear_clipboard(5, secs(30), at(0));
        assert_eq!(timers.next(at(10)), Some(secs(20)));
        assert_eq!(timers.take(at(30)), [Due::ClearClipboard(5)]);
        assert_eq!(timers.next(at(30)), Some(secs(90)));
        assert_eq!(timers.take(at(120)), [Due::Release("ocr")]);
        assert_eq!(timers.next(at(120)), None);
    }

    #[test]
    fn a_later_copy_drops_the_clearing() {
        let mut timers = Timers::default();
        timers.used("ocr", at(0));
        timers.clear_clipboard(5, secs(30), at(0));
        timers.drop_clearing();
        assert_eq!(timers.take(at(30)), []);
        assert_eq!(timers.next(at(30)), Some(secs(90)));
    }

    #[test]
    fn an_unknown_number_clears_nothing() {
        let mut timers = Timers::default();
        timers.clear_clipboard(5, secs(30), at(0));
        timers.clear_clipboard(0, secs(30), at(0));
        assert_eq!(timers.next(at(0)), None);
    }

    #[test]
    fn the_latest_copy_and_use_count() {
        let mut timers = Timers::default();
        timers.clear_clipboard(5, secs(30), at(0));
        timers.clear_clipboard(6, secs(30), at(20));
        timers.used("ocr", at(0));
        timers.used("ocr", at(100));
        assert_eq!(timers.take(at(30)), []);
        assert_eq!(timers.take(at(120)), [Due::ClearClipboard(6)]);
        assert_eq!(timers.take(at(220)), [Due::Release("ocr")]);
    }

    #[test]
    fn wipe_happens_after_sleep() {
        let mut timers = Timers::default();
        timers.clear_clipboard(5, secs(30), at(0));
        let woke = at(0) + HOUR;
        assert_eq!(timers.next(woke), Some(Duration::ZERO));
        assert_eq!(timers.take(woke), [Due::ClearClipboard(5)]);
    }

    #[test]
    fn a_clock_set_back_does_not_hold_anything_up() {
        let mut timers = Timers::default();
        timers.clear_clipboard(5, secs(30), at(0) + HOUR);
        assert_eq!(timers.next(at(0)), Some(secs(30)));
        assert_eq!(timers.take(at(0)), []);
        assert_eq!(timers.take(at(30)), [Due::ClearClipboard(5)]);
    }

    #[test]
    fn a_clearing_waits_for_the_end_of_a_pause() {
        let mut timers = Timers::default();
        timers.clear_clipboard(5, secs(30), at(0));
        timers.used("ocr", at(0));
        timers.keep_clipboard(true);
        assert_eq!(timers.next(at(10)), Some(secs(110)));
        assert_eq!(timers.take(at(200)), [Due::Release("ocr")]);
        assert_eq!(timers.next(at(200)), None);
        timers.keep_clipboard(false);
        assert_eq!(timers.next(at(200)), Some(Duration::ZERO));
        assert_eq!(timers.take(at(200)), [Due::ClearClipboard(5)]);
    }

    #[test]
    fn asking_for_the_next_one_is_enough_after_a_clock_set_back() {
        let mut timers = Timers::default();
        timers.clear_clipboard(5, secs(30), at(0) + HOUR);
        assert_eq!(timers.next(at(0)), Some(secs(30)));
        assert_eq!(timers.next(at(20)), Some(secs(10)));
    }

    #[test]
    fn a_skip_ends_after_a_minute() {
        let mut timers = Timers::default();
        timers.skip_next(at(0));
        timers.skip_next(at(30));
        assert_eq!(timers.take(at(89)), []);
        assert_eq!(timers.take(at(90)), [Due::SkipEnded]);
        timers.skip_next(at(100));
        timers.drop_skip();
        assert_eq!(timers.next(at(100)), None);
    }
}
