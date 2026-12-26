//! Which notice the main page shows, for how long, and what waits behind it:
//! one at a time, in the order of their kinds, the oldest first within one.
//!
//! No text of a clip ever gets into a notice. Whoever writes the sentence sees
//! to that, because nothing here can tell. A notice that is gone is dropped
//! whole.
//!
//! The time comes in as a parameter and nothing here starts a timer: `wait`
//! says when to ask again, and never while the window is hidden.

use std::time::{Duration, SystemTime};

const NEWS: Duration = Duration::from_secs(6);
const WITH_ACTION: Duration = Duration::from_secs(12);

/// A second notice with the same cause takes the place of the first, whatever its kind. So all
/// notices of one cause go the same way: once read, when the cause ends, or at a deadline. What
/// lasts differently gets a cause of its own, or a passing remark would take a failure away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// The name of what is asked.
    Question(&'static str),
    Paused,
    UnreadSettings,
    BrokenRule,
    RecordingNotResumed,
    /// Copies are not being saved. Ends when one is saved again.
    NotSaved,
    /// A text from the editor that the history did not take.
    EditNotSaved,
    /// Where a file is that another program has edited.
    EditedFile,
    /// One copy could not be saved.
    CopyNotSaved,
    /// One copy was left out or changed on purpose.
    CopyLeftOut,
    /// The next copy will be left out. Ends with that copy or after a minute.
    Skipping,
    HistoryClosed,
    /// The file is damaged.
    HistoryDamaged,
    /// Some work on the history failed.
    HistoryTrouble,
    /// A private copy is still stored. Ends when it is removed or the person closes it.
    PrivateNotRemoved,
    NewHistory,
    NotPasted,
    CommandRefused,
    /// What a command of the person came to.
    Done,
    /// What a command of the person should have done, and did not.
    NotDone,
    /// The text of a picture is being read.
    Reading,
    /// Something about the groups that nobody asked for.
    Groups,
    SearchCutShort,
    SearchFailed,
    SettingsProblem,
    SettingsNotSaved,
    /// The command that has no hotkey.
    Hotkey(&'static str),
    WinV,
    LoginEntry,
    SessionNotWatched,
    FrontNotWatched,
    /// Win+V could not be changed.
    WinVNotChanged,
    LoginNotChecked,
    /// What the start of Hoardling has to say.
    Started,
    /// Others can read the data folder.
    OpenFolder,
    /// What came of the wish for administrator rights.
    Rights,
    /// A limit from the settings file waits for an answer.
    HeldLimit,
    CommandLine,
    /// A regular backup was not made. Ends with the next one that is.
    Backup,
    /// The colour file cannot be used. Ends when it can, or is not chosen any more.
    ThemeFile,
    Deleted,
    Update,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Stays until it is answered, and nothing interrupts it.
    Question,
    /// Recording fails or settings are unsafe. Stays until its cause ends.
    Failure,
    FailedOperation,
    /// Stays until recording resumes.
    Pause,
    /// Gone at `until`, read or not.
    Undo {
        until: SystemTime,
    },
    Update,
    News,
    /// True for as long as what it is about is on screen. Stays until its cause ends.
    Standing,
}

impl Kind {
    fn rank(self) -> u8 {
        match self {
            Kind::Question => 0,
            Kind::Failure => 1,
            Kind::FailedOperation => 2,
            Kind::Update | Kind::News => 3,
            Kind::Pause => 4,
            Kind::Undo { .. } => 5,
            Kind::Standing => 6,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub cause: Cause,
    pub kind: Kind,
    pub sentence: String,
    /// Ids of commands.
    pub actions: [Option<&'static str>; 2],
}

#[derive(Debug, PartialEq, Eq)]
pub struct Shown<'a> {
    pub notice: &'a Notice,
    /// How many others wait.
    pub more: usize,
    /// Whether `step` goes to one of them.
    pub can_step: bool,
}

#[derive(Debug)]
struct Item {
    notice: Notice,
    put: SystemTime,
    /// How long it has been there to read.
    read: Duration,
}

impl Item {
    /// The reading time that is left, for those that go once they were read.
    fn left(&self, system: Duration) -> Option<Duration> {
        let ours = match self.notice.kind {
            Kind::Question | Kind::Failure | Kind::Pause | Kind::Standing => return None,
            Kind::Undo { .. } => return None,
            _ if self.notice.actions == [None, None] => NEWS,
            _ => WITH_ACTION,
        };
        Some(ours.max(system).saturating_sub(self.read))
    }

    fn is_over(&self, system: Duration, now: SystemTime) -> bool {
        match self.notice.kind {
            Kind::Undo { until } => {
                let left = until.duration_since(now).unwrap_or_default();
                // As the store: a clock set back by more than the whole time ends it too.
                left.is_zero() || left > 2 * until.duration_since(self.put).unwrap_or_default()
            }
            _ => self.left(system).is_some_and(|left| left.is_zero()),
        }
    }
}

#[derive(Debug, Default)]
pub struct NoticeQueue {
    /// Oldest first.
    items: Vec<Item>,
    /// The one that `step` went to, instead of the first.
    stepped: Option<Cause>,
    visible: bool,
    held: bool,
    system_time: Duration,
    /// Reading time is counted up to here.
    counted: Option<SystemTime>,
}

impl NoticeQueue {
    /// A question that waits keeps its words and buttons, whatever comes for its cause. `false`
    /// then: the notice was not taken, so do not remember what it asked about.
    #[must_use]
    pub fn put(&mut self, notice: Notice, now: SystemTime) -> bool {
        self.advance(now);
        let says_new = !self.items.iter().any(|item| item.notice == notice);
        let urgent = self
            .current()
            .is_some_and(|i| notice.kind.rank() < self.items[i].notice.kind.rank());
        if says_new && urgent {
            self.stepped = None;
        }
        let item = Item {
            notice,
            put: now,
            read: Duration::ZERO,
        };
        let cause = item.notice.cause;
        match self.items.iter_mut().find(|old| old.notice.cause == cause) {
            Some(old) if old.notice.kind == Kind::Question => return false,
            Some(old) => *old = item,
            None => self.items.push(item),
        }
        true
    }

    /// The cause is over: solved, answered or used.
    pub fn end(&mut self, cause: Cause, now: SystemTime) {
        self.advance(now);
        self.items.retain(|item| item.notice.cause != cause);
    }

    pub fn show(&mut self, now: SystemTime) -> Option<Shown<'_>> {
        self.advance(now);
        let notice = &self.items[self.current()?].notice;
        let more = self.items.len() - 1;
        Some(Shown {
            notice,
            more,
            can_step: more > 0 && notice.kind != Kind::Question,
        })
    }

    /// To the next that waits, and after the last back to the first.
    pub fn step(&mut self, now: SystemTime) {
        self.advance(now);
        let Some(current) = self.current() else {
            return;
        };
        if self.items[current].notice.kind == Kind::Question {
            return;
        }
        let mut order: Vec<usize> = (0..self.items.len()).collect();
        order.sort_by_key(|i| self.items[*i].notice.kind.rank());
        let next = order.iter().skip_while(|i| **i != current).nth(1);
        self.stepped = next.map(|i| self.items[*i].notice.cause);
    }

    /// In front of what comes first by its kind, for what the person has just tried. A question
    /// that waits for its answer stays.
    pub fn bring(&mut self, cause: Cause, now: SystemTime) {
        self.advance(now);
        let current = self.current().map(|i| self.items[i].notice.kind);
        if current != Some(Kind::Question) {
            self.stepped = Some(cause);
        }
    }

    pub fn set_visible(&mut self, visible: bool, now: SystemTime) {
        self.advance(now);
        self.visible = visible;
        if !visible {
            // A window that is gone does not report that the pointer left it.
            self.held = false;
            self.stepped = None;
        }
    }

    /// For the first call after the computer slept: nobody read in that time.
    pub fn woke(&mut self, now: SystemTime) {
        self.counted = Some(now);
        self.advance(now);
    }

    /// Whether the pointer or the focus is on the notice.
    pub fn set_held(&mut self, held: bool, now: SystemTime) {
        self.advance(now);
        self.held = held;
    }

    /// The reading time that the system asks for. It only ever makes ours longer.
    pub fn set_reading_time(&mut self, time: Duration) {
        self.system_time = time;
    }

    /// How long until what is shown changes by itself. `None` when the app needs no timer.
    pub fn wait(&mut self, now: SystemTime) -> Option<Duration> {
        self.advance(now);
        if !self.visible {
            return None;
        }
        let reading = self
            .current()
            .filter(|_| !self.held)
            .and_then(|i| self.items[i].left(self.system_time));
        let deadlines = self.items.iter().filter_map(|item| match item.notice.kind {
            Kind::Undo { until } => until.duration_since(now).ok(),
            _ => None,
        });
        deadlines.chain(reading).min()
    }

    fn current(&self) -> Option<usize> {
        let stepped = self
            .items
            .iter()
            .position(|item| Some(item.notice.cause) == self.stepped);
        // `min_by_key` takes the first of equals, which is the oldest.
        stepped.or_else(|| (0..self.items.len()).min_by_key(|i| self.items[*i].notice.kind.rank()))
    }

    /// Counts the reading time up to `now` and drops what is over. Everything that reads or
    /// changes the queue comes through here first.
    fn advance(&mut self, now: SystemTime) {
        let before = self.counted.replace(now);
        if self.visible
            && !self.held
            && let Some(i) = self.current()
        {
            // A clock set back counts nothing, and counting goes on from there.
            let passed = before.and_then(|then| now.duration_since(then).ok());
            let read = &mut self.items[i].read;
            *read = read.saturating_add(passed.unwrap_or_default());
        }
        let system = self.system_time;
        self.items.retain(|item| !item.is_over(system, now));
        // What goes away under the pointer or the focus does not report that they left it.
        if self.items.is_empty() {
            self.held = false;
        }
        // The same cause may come again later, and it is not the one stepped to.
        if !self
            .items
            .iter()
            .any(|i| Some(i.notice.cause) == self.stepped)
        {
            self.stepped = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_000_000 + secs)
    }

    fn secs(secs: u64) -> Duration {
        Duration::from_secs(secs)
    }

    fn notice(cause: Cause, kind: Kind, sentence: &str) -> Notice {
        Notice {
            cause,
            kind,
            sentence: sentence.into(),
            actions: [None, None],
        }
    }

    fn news(cause: Cause) -> Notice {
        notice(cause, Kind::News, "news")
    }

    fn paused() -> Notice {
        notice(Cause::Paused, Kind::Pause, "Recording is paused.")
    }

    fn undo(until: u64) -> Notice {
        notice(Cause::Deleted, Kind::Undo { until: at(until) }, "Deleted.")
    }

    fn failure() -> Notice {
        notice(Cause::BrokenRule, Kind::Failure, "A rule is broken.")
    }

    fn question() -> Notice {
        notice(Cause::Question("delete"), Kind::Question, "Delete?")
    }

    /// Visible from the start.
    fn queue(notices: impl IntoIterator<Item = Notice>) -> NoticeQueue {
        let mut queue = NoticeQueue::default();
        queue.set_visible(true, at(0));
        for notice in notices {
            assert!(queue.put(notice, at(0)));
        }
        queue
    }

    fn shown(queue: &mut NoticeQueue, now: u64) -> Option<Cause> {
        queue.show(at(now)).map(|s| s.notice.cause)
    }

    fn more(queue: &mut NoticeQueue) -> (usize, bool) {
        let shown = queue.show(at(0)).unwrap();
        (shown.more, shown.can_step)
    }

    /// Takes each away in turn.
    fn all(queue: &mut NoticeQueue) -> Vec<Cause> {
        std::iter::from_fn(|| {
            let cause = shown(queue, 0)?;
            queue.end(cause, at(0));
            Some(cause)
        })
        .collect()
    }

    #[test]
    fn what_was_just_tried_goes_in_front_but_not_of_a_question() {
        let other = notice(Cause::HistoryDamaged, Kind::Failure, "Damaged.");
        let mut queue = queue([failure(), other]);
        queue.bring(Cause::HistoryDamaged, at(0));
        assert_eq!(shown(&mut queue, 0), Some(Cause::HistoryDamaged));
        assert!(queue.put(question(), at(0)));
        let asked = shown(&mut queue, 0);
        queue.bring(Cause::HistoryDamaged, at(0));
        assert_eq!(shown(&mut queue, 0), asked);
    }

    #[test]
    fn kinds_come_in_their_order_and_the_oldest_first_within_one() {
        let update = notice(Cause::Update, Kind::Update, "Version 1.1 is ready");
        let failed = notice(Cause::NotPasted, Kind::FailedOperation, "Not pasted.");
        let mut queue = queue([
            news(Cause::WinV),
            update,
            undo(600),
            paused(),
            failed,
            failure(),
            question(),
        ]);
        assert_eq!(
            all(&mut queue),
            [
                Cause::Question("delete"),
                Cause::BrokenRule,
                Cause::NotPasted,
                Cause::WinV,
                Cause::Update,
                Cause::Paused,
                Cause::Deleted,
            ]
        );
    }

    #[test]
    fn the_same_cause_replaces_and_keeps_its_place() {
        let mut queue = queue([news(Cause::WinV), news(Cause::LoginEntry)]);
        assert!(queue.put(notice(Cause::WinV, Kind::News, "again"), at(0)));
        assert_eq!(more(&mut queue), (1, true));
        assert_eq!(queue.show(at(0)).unwrap().notice.sentence, "again");
    }

    #[test]
    fn a_question_keeps_its_words_and_is_not_interrupted() {
        let mut queue = queue([question()]);
        let mut other = question();
        other.sentence = "Delete 3 clips?".into();
        assert!(!queue.put(other, at(1)));
        let failure = notice(Cause::NotSaved, Kind::Failure, "Not saved.");
        assert!(queue.put(failure, at(1)));
        assert_eq!(queue.show(at(9999)).unwrap().notice, &question());
    }

    #[test]
    fn a_question_shows_how_many_wait_but_cannot_be_stepped_past() {
        let mut queue = queue([question(), paused()]);
        assert_eq!(more(&mut queue), (1, false));
        queue.step(at(0));
        assert_eq!(shown(&mut queue, 0), Some(Cause::Question("delete")));
    }

    #[test]
    fn stepping_goes_through_the_waiting_and_back_to_the_first() {
        let mut queue = queue([news(Cause::WinV), paused(), undo(600)]);
        assert_eq!(more(&mut queue), (2, true));
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.extend(shown(&mut queue, 0));
            queue.step(at(0));
        }
        use Cause::{Deleted, Paused, WinV};
        assert_eq!(seen, [WinV, Paused, Deleted, WinV]);
    }

    #[test]
    fn a_more_urgent_newcomer_ends_the_stepping_and_the_state_comes_back() {
        let mut queue = queue([news(Cause::WinV), paused()]);
        queue.step(at(0));
        assert_eq!(shown(&mut queue, 0), Some(Cause::Paused));
        let failed = notice(Cause::NotPasted, Kind::FailedOperation, "Not pasted.");
        assert!(queue.put(failed, at(0)));
        assert_eq!(shown(&mut queue, 0), Some(Cause::NotPasted));
        assert_eq!(shown(&mut queue, 6), Some(Cause::WinV));
    }

    #[test]
    fn a_repeat_that_says_nothing_new_leaves_the_stepping_alone() {
        let mut queue = queue([failure(), news(Cause::WinV)]);
        queue.step(at(0));
        assert!(queue.put(failure(), at(1)));
        assert_eq!(shown(&mut queue, 1), Some(Cause::WinV));
    }

    #[test]
    fn hiding_the_window_returns_to_the_first() {
        let mut queue = queue([failure(), news(Cause::WinV)]);
        queue.step(at(0));
        assert_eq!(shown(&mut queue, 0), Some(Cause::WinV));
        queue.set_visible(false, at(1));
        queue.set_visible(true, at(2));
        assert_eq!(shown(&mut queue, 2), Some(Cause::BrokenRule));
    }

    #[test]
    fn short_news_stays_6_seconds() {
        let mut queue = queue([news(Cause::WinV)]);
        assert_eq!(queue.wait(at(2)), Some(secs(4)));
        assert_eq!(shown(&mut queue, 5), Some(Cause::WinV));
        assert_eq!(shown(&mut queue, 6), None);
        assert_eq!(queue.wait(at(6)), None);
    }

    #[test]
    fn news_with_an_action_stays_12_seconds() {
        let mut with_action = news(Cause::Update);
        with_action.actions[0] = Some("status");
        let mut queue = queue([with_action]);
        assert_eq!(shown(&mut queue, 11), Some(Cause::Update));
        assert_eq!(shown(&mut queue, 12), None);
    }

    #[test]
    fn a_longer_reading_time_of_the_system_counts_and_a_shorter_one_does_not() {
        let mut queue = queue([news(Cause::WinV)]);
        queue.set_reading_time(secs(1));
        assert_eq!(queue.wait(at(0)), Some(secs(6)));
        queue.set_reading_time(secs(30));
        assert_eq!(queue.wait(at(0)), Some(secs(30)));
    }

    #[test]
    fn a_waiting_notice_gets_its_whole_time_after_the_one_before() {
        let mut queue = queue([news(Cause::WinV), news(Cause::LoginEntry)]);
        assert_eq!(shown(&mut queue, 6), Some(Cause::LoginEntry));
        assert_eq!(queue.wait(at(6)), Some(secs(6)));
    }

    #[test]
    fn a_repeat_of_news_starts_its_time_again() {
        let mut queue = queue([news(Cause::WinV)]);
        assert!(queue.put(news(Cause::WinV), at(4)));
        assert_eq!(queue.wait(at(4)), Some(secs(6)));
    }

    #[test]
    fn time_does_not_run_while_the_pointer_or_focus_is_on_it() {
        let mut queue = queue([news(Cause::WinV)]);
        queue.set_held(true, at(4));
        assert_eq!(queue.wait(at(100)), None);
        assert_eq!(shown(&mut queue, 100), Some(Cause::WinV));
        queue.set_held(false, at(100));
        assert_eq!(queue.wait(at(100)), Some(secs(2)));
    }

    #[test]
    fn nothing_runs_in_a_hidden_window() {
        let mut queue = queue([news(Cause::WinV), undo(600)]);
        assert_eq!(queue.wait(at(0)), Some(secs(6)));
        queue.set_visible(false, at(0));
        assert_eq!(queue.wait(at(0)), None);
    }

    #[test]
    fn a_window_hidden_while_held_counts_again_when_it_comes_back() {
        let mut queue = queue([news(Cause::WinV)]);
        queue.set_held(true, at(0));
        queue.set_visible(false, at(0));
        queue.set_visible(true, at(0));
        assert_eq!(queue.wait(at(0)), Some(secs(6)));
    }

    #[test]
    fn states_stay_until_their_cause_ends_and_need_no_timer() {
        let mut queue = queue([paused()]);
        assert_eq!(queue.wait(at(9999)), None);
        assert_eq!(shown(&mut queue, 9999), Some(Cause::Paused));
        queue.end(Cause::Paused, at(9999));
        assert_eq!(shown(&mut queue, 9999), None);
    }

    #[test]
    fn a_standing_notice_comes_last_and_stays_until_its_cause_ends() {
        let cut = notice(Cause::SearchCutShort, Kind::Standing, "Not everything.");
        let mut queue = queue([cut, paused()]);
        assert_eq!(shown(&mut queue, 0), Some(Cause::Paused));
        queue.end(Cause::Paused, at(0));
        assert_eq!(queue.wait(at(9999)), None);
        assert_eq!(shown(&mut queue, 9999), Some(Cause::SearchCutShort));
        queue.end(Cause::SearchCutShort, at(9999));
        assert_eq!(shown(&mut queue, 9999), None);
    }

    #[test]
    fn news_comes_before_a_pause_an_undo_and_a_standing_notice() {
        let cut = notice(Cause::SearchCutShort, Kind::Standing, "Not everything.");
        let mut queue = queue([cut, undo(600), paused(), news(Cause::WinV)]);
        assert_eq!(shown(&mut queue, 0), Some(Cause::WinV));
        assert_eq!(shown(&mut queue, 6), Some(Cause::Paused));
    }

    #[test]
    fn the_hold_ends_when_no_notice_is_left() {
        let mut queue = queue([news(Cause::WinV)]);
        queue.set_held(true, at(0));
        queue.end(Cause::WinV, at(0));
        assert!(queue.put(news(Cause::LoginEntry), at(1)));
        assert_eq!(queue.wait(at(1)), Some(secs(6)));
    }

    #[test]
    fn reading_time_runs_only_while_the_window_is_visible() {
        let mut queue = queue([news(Cause::WinV)]);
        queue.set_visible(false, at(5));
        queue.set_visible(true, at(100));
        assert_eq!(queue.wait(at(100)), Some(secs(1)));
    }

    #[test]
    fn a_failure_is_never_read_away() {
        let mut queue = queue([failure()]);
        assert_eq!(shown(&mut queue, 9999), Some(Cause::BrokenRule));
    }

    #[test]
    fn the_next_one_keeps_its_whole_time_when_the_one_before_is_ended() {
        let mut queue = queue([news(Cause::WinV), news(Cause::LoginEntry)]);
        queue.end(Cause::WinV, at(5));
        assert_eq!(queue.wait(at(5)), Some(secs(6)));
    }

    #[test]
    fn a_stepped_to_notice_that_ran_out_is_not_returned_to() {
        let mut queue = queue([failure(), news(Cause::WinV)]);
        queue.step(at(0));
        assert_eq!(shown(&mut queue, 6), Some(Cause::BrokenRule));
        assert!(queue.put(news(Cause::WinV), at(7)));
        assert_eq!(shown(&mut queue, 7), Some(Cause::BrokenRule));
    }

    #[test]
    fn stepping_long_after_goes_on_from_what_is_there_now() {
        let causes = [Cause::WinV, Cause::LoginEntry, Cause::CommandLine];
        let mut queue = queue(causes.map(news));
        queue.step(at(100));
        assert_eq!(shown(&mut queue, 100), Some(Cause::CommandLine));
    }

    #[test]
    fn an_action_gets_the_longer_time_of_the_system_too() {
        let mut with_action = news(Cause::Update);
        with_action.actions[0] = Some("status");
        let mut queue = queue([with_action]);
        queue.set_reading_time(secs(30));
        assert_eq!(queue.wait(at(0)), Some(secs(30)));
    }

    #[test]
    fn time_asleep_is_not_reading_time() {
        let mut queue = queue([news(Cause::WinV)]);
        queue.woke(at(3600));
        assert_eq!(queue.wait(at(3600)), Some(secs(6)));
    }

    #[test]
    fn undo_goes_at_its_deadline_also_while_held_hidden_or_waiting() {
        let mut held = queue([undo(600)]);
        held.set_held(true, at(0));
        assert_eq!(held.wait(at(0)), Some(secs(600)));
        assert_eq!(shown(&mut held, 599), Some(Cause::Deleted));
        assert_eq!(shown(&mut held, 600), None);

        let mut hidden = queue([undo(600)]);
        hidden.set_visible(false, at(0));
        assert_eq!(shown(&mut hidden, 599), Some(Cause::Deleted));
        assert_eq!(shown(&mut hidden, 600), None);

        let mut behind = queue([undo(600), paused()]);
        assert_eq!(behind.wait(at(0)), Some(secs(600)));
        assert_eq!(more(&mut behind), (1, true));
        assert_eq!(behind.show(at(600)).unwrap().more, 0);
    }

    #[test]
    fn a_new_deletion_replaces_the_undo_and_its_deadline() {
        let mut queue = queue([undo(600)]);
        assert!(queue.put(undo(700), at(100)));
        assert_eq!(shown(&mut queue, 699), Some(Cause::Deleted));
        assert_eq!(queue.show(at(699)).unwrap().more, 0);
        assert_eq!(shown(&mut queue, 700), None);
    }

    #[test]
    fn a_clock_set_back_neither_holds_news_nor_stretches_an_undo() {
        let mut news = queue([news(Cause::WinV)]);
        assert_eq!(news.show(at(0) - secs(3600)).map(|s| s.more), Some(0));
        assert_eq!(news.wait(at(0) - secs(3599)), Some(secs(5)));

        // The store takes a step this far back, and no further.
        let mut undone = queue([undo(600)]);
        assert!(undone.show(at(0) - secs(1)).is_some());
        assert!(undone.show(at(0) - secs(600)).is_some());
        assert!(undone.show(at(0) - secs(601)).is_none());
    }
}
