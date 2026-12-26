//! What of the queue of notices is in the window, the one timer that it needs, and what a button
//! of the drawn notice stands for.

use crate::cues;
use crate::keymap::Keymap;
use crate::lang::Lang;
use crate::notice_queue::{Cause, Kind, Notice, NoticeQueue};
use crate::{Clips, KeyHint, MainWindow, help};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::time::{Duration, SystemTime};

/// The kind and the button follow from the cause. A question and an Undo are put as they are.
pub fn notice(cause: Cause, text: &str) -> Notice {
    use Cause::*;
    let kind = match cause {
        Paused | Skipping => Kind::Pause,
        UnreadSettings | BrokenRule | RecordingNotResumed | NotSaved | SettingsNotSaved
        | EditNotSaved | NewHistory | HistoryClosed | HistoryDamaged | PrivateNotRemoved => {
            Kind::Failure
        }
        CopyNotSaved | HistoryTrouble | NotDone | NotPasted | Hotkey(_) | WinVNotChanged
        | EditedFile | LoginNotChecked | SearchFailed | Backup => Kind::FailedOperation,
        SearchCutShort | Reading | ThemeFile => Kind::Standing,
        _ => Kind::News,
    };
    let action = match cause {
        Paused => Some("pause"),
        UnreadSettings | BrokenRule | RecordingNotResumed | NotSaved | SettingsNotSaved
        | NewHistory | NotPasted | Hotkey(_) | SessionNotWatched | SettingsProblem | Started
        | OpenFolder | CommandLine | Backup => Some("status"),
        LoginEntry | HeldLimit => Some("settings"),
        PrivateNotRemoved => Some("dismiss"),
        _ => None,
    };
    Notice {
        cause,
        kind,
        sentence: text.to_string(),
        actions: [action, None],
    }
}

/// The notice as it was last put into the window. A click is for this one, whatever the queue
/// would show by now.
#[derive(Clone, PartialEq)]
struct Drawn {
    cause: Cause,
    question: bool,
    sentence: SharedString,
    answers: Vec<KeyHint>,
}

#[derive(Default)]
pub(crate) struct NoticeView {
    queue: RefCell<NoticeQueue>,
    drawn: RefCell<Option<Drawn>>,
    timer: Timer,
    /// Runs while a question has only just appeared.
    fresh: Timer,
    /// The names of the questions that were taken.
    asked: RefCell<Vec<&'static str>>,
    due: Cell<Option<Duration>>,
}

impl NoticeView {
    pub(crate) fn put(&self, notice: Notice) -> bool {
        let cause = notice.cause;
        let taken = self.queue.borrow_mut().put(notice, SystemTime::now());
        if let Cause::Question(name) = cause
            && taken
        {
            self.asked.borrow_mut().push(name);
        }
        taken
    }

    pub(crate) fn end(&self, cause: Cause) {
        self.queue.borrow_mut().end(cause, SystemTime::now());
    }

    pub(crate) fn step(&self) {
        self.queue.borrow_mut().step(SystemTime::now());
    }

    pub(crate) fn bring(&self, cause: Cause) {
        self.queue.borrow_mut().bring(cause, SystemTime::now());
    }

    pub(crate) fn woke(&self) {
        self.queue.borrow_mut().woke(SystemTime::now());
    }

    /// The history is locked or about to be another one: its Undo and questions are over, and what
    /// failed is still so.
    pub(crate) fn lock(&self) {
        self.end(Cause::Deleted);
        for name in self.asked.take() {
            self.end(Cause::Question(name));
        }
    }

    /// How long the timer was last set for.
    pub(crate) fn due(&self) -> Option<Duration> {
        self.due.get()
    }

    /// The cause and the button that stand at `index` in the window. `None` for a question that
    /// has only just come: the rest of a double click or a held Enter was not meant for it.
    pub(crate) fn answered(&self, index: i32, visible: bool) -> Option<(Cause, SharedString)> {
        let drawn = self.drawn.borrow();
        let drawn = drawn.as_ref()?;
        if drawn.question && visible && self.fresh.running() {
            return None;
        }
        let answer = drawn.answers.get(usize::try_from(index).ok()?)?;
        Some((drawn.cause, answer.id.clone()))
    }

    /// Brings `window` up to date, `None` while it is hidden, and sets the timer for the next
    /// change. `frozen` while a hand is on the rows: what is in the window stays.
    pub(crate) fn draw(
        &self,
        window: Option<&MainWindow>,
        frozen: bool,
        lang: &Lang,
        keys: &Keymap,
        settling: Duration,
        again: impl FnMut() + 'static,
    ) {
        let now = SystemTime::now();
        let mut queue = self.queue.borrow_mut();
        queue.set_visible(window.is_some(), now);
        let Some(window) = window else {
            self.timer.stop();
            self.due.set(None);
            self.drawn.take();
            return;
        };
        let clips = window.global::<Clips>();
        queue.set_held(clips.get_reading(), now);
        let new = queue.show(now).map(|shown| {
            let notice = shown.notice;
            let label = |id: &str| match id {
                "status" => lang.say("notices.status", &[]),
                "settings" => lang.say("notices.settings", &[]),
                "pause" => lang.say("notices.resume", &[]),
                "undo-delete" => lang.say("notices.undo", &[]),
                "cancel" => lang.say("notices.cancel", &[]),
                "dismiss" => lang.say("notices.dismiss", &[]),
                id => help::entry(id)
                    .map_or(id, |entry| lang.label(entry))
                    .to_string(),
            };
            let actions = notice.actions.iter().flatten();
            let mut answers: Vec<KeyHint> = actions
                .map(|id| cues::key_hint(id, &label(id), keys))
                .collect();
            if shown.can_step {
                let more = lang.count("notices.more", shown.more as u64, &[]);
                answers.push(cues::key_hint("more", &more, keys));
            }
            Drawn {
                cause: notice.cause,
                question: notice.kind == Kind::Question,
                sentence: lang.english(&notice.sentence).as_ref().into(),
                answers,
            }
        });
        let wait = queue.wait(now);
        drop(queue);
        self.due.set(wait);
        match wait {
            Some(wait) => self.timer.start(TimerMode::SingleShot, wait, again),
            None => self.timer.stop(),
        }
        if frozen || *self.drawn.borrow() == new {
            return;
        }
        let old = self.drawn.replace(new.clone());
        let (sentence, answers, question) = new.map_or_else(Default::default, |new| {
            (new.sentence, new.answers, new.question)
        });
        let count = answers.len() as i32;
        if question && old.is_none_or(|old| !old.question || old.sentence != sentence) {
            self.fresh.start(TimerMode::SingleShot, settling, || {});
        }
        if sentence.is_empty() {
            // What is taken out of a window does not report that the pointer left it.
            clips.set_notice_pointed(false);
        }
        window.set_notice(sentence);
        clips.set_answers(ModelRc::new(VecModel::from(answers)));
        clips.set_question(question);
        if question {
            clips.set_answer(0);
        } else if clips.get_answer() >= count {
            clips.set_answer(-1);
        }
    }

    /// Takes the sentence out of a window that is hidden, since it can name a rule, and that can
    /// be a password. The queue keeps it for the next time.
    pub(crate) fn clear_window(&self, window: &MainWindow) {
        self.drawn.take();
        let clips = window.global::<Clips>();
        window.set_notice(SharedString::new());
        clips.set_answers(ModelRc::default());
        clips.set_question(false);
        clips.set_answer(-1);
        clips.set_notice_pointed(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_ends_the_questions_and_the_undo_and_keeps_what_failed() {
        let notices = NoticeView::default();
        let until = SystemTime::now() + Duration::from_secs(600);
        let mut undo = notice(Cause::Deleted, "Deleted.");
        undo.kind = Kind::Undo { until };
        let mut question = notice(Cause::Question("limits"), "Delete 3 clips?");
        question.kind = Kind::Question;
        assert!(notices.put(undo));
        assert!(notices.put(question));
        assert!(notices.put(notice(Cause::BrokenRule, "A rule is broken.")));
        notices.lock();
        let mut queue = notices.queue.borrow_mut();
        let left = queue.show(SystemTime::now()).unwrap();
        assert_eq!((left.notice.cause, left.more), (Cause::BrokenRule, 0));
    }
}
