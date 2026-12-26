//! What the thread of the clipboard does for a command that pastes, copies or types clips.

use super::{Aim, Chosen, Done, LATEST, Turn, lock};
use crate::lang::Lang;
use crate::paste_run::{
    self, Filled, JoinError, Outcome, Queue, System, Then, Typing, Why, as_chosen, fill, questions,
    takes_clipboard, text_of,
};
use crate::settings::Settings;
use crate::view::only_copied;
use crate::worker::{Job, Wipe, now_ms};
use hoardling_core::template::{MAX_FILLED, Values};
use hoardling_core::{ClipId, Format, Source, Wanted};
use hoardling_sys::keystroke::Keystroke;
use hoardling_sys::type_text::Typed;
use hoardling_sys::{Blocked, Error, Fields, Pasted, Target, utc_offset_minutes};
use std::cell::{Cell, RefCell};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// How often a wait or the typing looks for a copy that the person has made meanwhile.
const LOOK: Duration = Duration::from_millis(50);

/// What the person wants, as it was at the moment of the command.
#[derive(Clone)]
pub struct Order {
    /// In the order in which they were picked.
    pub clips: Vec<ClipId>,
    pub what: What,
    /// The names that the templates among them ask for, each with its answer.
    pub answers: Vec<(String, String)>,
    pub settings: Settings,
    pub lang: Arc<Lang>,
    /// See `paste_run::Target::new`.
    pub own_keys: bool,
}

#[derive(Clone)]
pub enum What {
    /// Each clip in its own format, one after another. Enter comes once, at the end.
    Paste {
        plain: bool,
        enter: bool,
    },
    /// One clip goes on the clipboard, and no key is sent.
    Copy,
    Joined,
    Paths,
    Names,
    /// A text that is no clip.
    Text(String),
    /// The next one of a line.
    Next(Arc<Mutex<Line>>),
    /// One clip, as keystrokes.
    Type {
        agreed: bool,
    },
}

impl Order {
    /// Says that nothing came of it.
    pub fn not_done(&self, why: &str) -> String {
        let key = match self.what {
            What::Copy => "not-copied",
            What::Type { .. } => "not-typed",
            _ => "not-pasted",
        };
        self.lang.say(&format!("paste.{key}"), &[("why", why)])
    }

    /// The part of a sentence after its colon.
    pub fn why(&self, key: &str) -> String {
        self.lang.say(&format!("paste.why.{key}"), &[])
    }
}

/// Clips that are pasted one for each press of a key.
pub struct Line {
    queue: Queue,
    answers: Vec<(String, String)>,
    /// When the last press was dealt with. The one after it may have waited for that.
    last: Instant,
}

impl Line {
    /// Setting `ended` ends it, also for a press that is still waiting.
    pub fn new(clips: Vec<ClipId>, answers: Vec<(String, String)>, ended: Arc<AtomicBool>) -> Line {
        Line {
            queue: Queue::new(clips, ended),
            answers,
            last: Instant::now(),
        }
    }
}

/// A clip as the history has it. Without formats when it is gone.
pub struct Stored {
    pub formats: Vec<Format>,
    pub template: bool,
    /// For a clip that goes after one paste.
    pub wipe: Option<Wipe>,
}

/// Everything that one order reaches from this thread.
struct Desk<'a, F> {
    turn: &'a Turn<F>,
    aim: &'a Aim,
    order: &'a Order,
    /// Later than this the person has gone on to something else. `None` once a clip has arrived.
    until: Cell<Option<Instant>>,
    /// The key of the reason why nothing is done any more, as it was at the last write.
    over: Cell<Option<&'static str>>,
    /// A clip has arrived, so the person may be typing there by now.
    has_arrived: Cell<bool>,
    /// The text of the clipboard that goes into what is written next.
    clipboard: RefCell<Option<String>>,
    /// Those that go once they were pasted, and were not yet.
    marked: RefCell<Vec<Wipe>>,
}

impl<F: Fn(Done)> Turn<F> {
    pub(super) fn carry_out(&self, order: &Order, aim: &Aim) -> Done {
        let from = match &order.what {
            What::Next(line) => aim.at.max(lock(line).last),
            _ => aim.at,
        };
        let desk = Desk {
            turn: self,
            aim,
            order,
            until: Cell::new(Some(from + LATEST)),
            over: Cell::default(),
            has_arrived: Cell::default(),
            clipboard: RefCell::default(),
            marked: RefCell::default(),
        };
        let (Ok(done) | Err(done)) = desk.run();
        done
    }

    /// Something of ours takes the place of what is there, which belongs into the history before.
    /// `clipboard` is the text that has gone into it from there.
    pub(super) fn put(
        &self,
        formats: &[Format],
        clipboard: Option<String>,
        is_wanted: impl Fn() -> bool,
    ) -> Result<(), Error> {
        self.let_take();
        self.read_what_nobody_has(false);
        // That can hold a private copy, also one that is only marked in a moment.
        self.write(formats, clipboard.is_some(), is_wanted)?;
        // Taken before the question, or a copy made in between would never be read.
        let change = self.clipboard.number();
        if self.clipboard.holds_own_copy() {
            self.looked_at.set(change);
            (self.done)(Done::NoCopy {
                change,
                own: true,
                rule: None,
            });
            (self.done)(Done::Filled(change));
        }
        let text = clipboard.or_else(|| {
            let text = text_of(formats).unwrap_or_default();
            (text.len() <= MAX_FILLED).then(|| text.to_string())
        });
        self.text.replace(text);
        Ok(())
    }

    /// Waits until the program has had its time to take the clip before, if that is still there.
    pub(super) fn let_take(&self) {
        if let Some(taken) = self.taken.take()
            && self.clipboard.holds_own_copy()
        {
            self.pause(taken.saturating_duration_since(Instant::now()));
        }
    }

    fn pause(&self, time: Duration) {
        let until = Instant::now() + time;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            thread::sleep(left.min(LOOK));
            self.read_what_nobody_has(false);
        }
    }
}

// An error is what there is to say when something did not go as it should.
impl<F: Fn(Done)> Desk<'_, F> {
    fn run(&self) -> Result<Done, Done> {
        if let Some(why) = self.is_over() {
            return Err(self.given_up(why));
        }
        let window = self.aim.target.clone();
        let app = window
            .as_ref()
            .and_then(|window| self.turn.clipboard.app_of(window));
        let target = paste_run::Target::new(
            window,
            !self.aim.here,
            &app.unwrap_or_default(),
            &self.order.settings,
            self.order.own_keys,
        );
        match &self.order.what {
            What::Paste { plain, enter } => self.paste_each(*plain, *enter, target),
            What::Copy => self.copy(),
            What::Joined => {
                let clips = self.order.clips.iter().map(|id| self.formats(*id));
                let joined = paste_run::join(clips, &self.order.settings.paste_separator);
                let joined = joined.map_err(|e| match e {
                    JoinError::Read(done) => done,
                    JoinError::TooLarge => {
                        let e: JoinError<Error> = JoinError::TooLarge;
                        self.not_done(&e.to_string())
                    }
                })?;
                self.paste_together(joined, &target)
            }
            What::Paths => {
                let clips = self.order.clips.iter().map(|id| self.formats(*id));
                self.paste_together(paste_run::file_paths(clips)?, &target)
            }
            What::Names => {
                let clips = self.order.clips.iter().map(|id| self.formats(*id));
                self.paste_together(paste_run::file_names(clips)?, &target)
            }
            What::Text(text) => {
                let formats = vec![Format {
                    name: "text/plain".into(),
                    data: text.clone().into(),
                }];
                let all = paste_run::Combined {
                    formats,
                    left_out: 0,
                };
                self.paste_together(all, &target)
            }
            What::Next(line) => self.paste_next(&mut lock(line), &target),
            What::Type { agreed } => self.type_out(*agreed, &target),
        }
    }

    fn paste_each(
        &self,
        plain: bool,
        enter: bool,
        mut target: paste_run::Target<Target>,
    ) -> Result<Done, Done> {
        let clips = &self.order.clips;
        let mut left_out = 0;
        let mut cursor_stays = false;
        for (at, id) in clips.iter().enumerate() {
            let mut pasted = at;
            let is_only = clips.len() == 1;
            let one = self.filled(*id, &self.order.answers).and_then(|filled| {
                let filled = filled.map_err(|why| self.told(why))?;
                let chosen = as_chosen(filled.formats, plain, &self.order.settings);
                left_out += chosen.left_out;
                cursor_stays = is_only && !enter && filled.cursor_stays;
                let then = Then {
                    left: if is_only { filled.left } else { 0 },
                    enter: enter && at + 1 == clips.len(),
                };
                let outcome = paste_run::paste(&chosen.formats, then, &target, self);
                if matches!(outcome, Outcome::Pasted | Outcome::Unfinished(_)) {
                    pasted += 1;
                    self.has_arrived.set(true);
                }
                self.judge(outcome, &[*id], chosen.left_out == 0)
            });
            if let Err(done) = one {
                let is_told = pasted > 0 && !is_only;
                let how_far = is_told.then(|| self.how_far(pasted, clips.len()));
                return Err(self.after(&how_far.unwrap_or_default(), done));
            }
            self.until.set(None);
            target.is_in_front_now();
        }
        if cursor_stays {
            self.remark(self.say("cursor-stays", &[]));
        }
        Ok(self.pasted(left_out))
    }

    fn paste_together(
        &self,
        all: paste_run::Combined,
        target: &paste_run::Target<Target>,
    ) -> Result<Done, Done> {
        let outcome = paste_run::paste(&all.formats, Then::default(), target, self);
        // Nobody knows which of them were left out.
        self.judge(outcome, &self.order.clips, all.left_out == 0)?;
        Ok(self.pasted(all.left_out))
    }

    fn paste_next(
        &self,
        line: &mut Line,
        target: &paste_run::Target<Target>,
    ) -> Result<Done, Done> {
        let clip = Cell::new(None);
        let passed_over = Cell::new(0u64);
        // A clip that can never be pasted makes room for the next one.
        let read = |id| -> Result<_, Done> {
            clip.set(Some(id));
            let filled = self.filled(id, &line.answers)?;
            let formats = filled.map(|filled| filled.formats).unwrap_or_default();
            if formats.is_empty() {
                passed_over.set(passed_over.get() + 1);
                self.clipboard.take();
            }
            Ok(formats)
        };
        let turn = line.queue.next(read, target, self);
        // The next press waits for that, which does not make it late.
        let now = Instant::now();
        line.last = self.turn.taken.get().map_or(now, |taken| taken.max(now));
        let mut said = String::new();
        if passed_over.get() > 0 {
            let count = self.order.lang.number(passed_over.get());
            said += &self.say("passed-over", &[("count", &count)]);
            said += " ";
        }
        let turn = match turn {
            Ok(Some(turn)) => turn,
            Ok(None) => return Err(self.failed("no-line")),
            Err(done) => return Err(self.after(&said, done)),
        };
        let is_over = turn.progress.left == 0;
        if is_over {
            line.answers.clear();
        }
        match turn.outcome {
            Outcome::Nothing => {
                said += &self.say("line-over", &[]);
                return Err(self.told(said));
            }
            Outcome::NotCopied(e) if !matches!(e, Error::Busy) => {
                said += &self.say("missed", &[("why", &e.to_string())]);
                return Err(self.told(said));
            }
            outcome => {
                if let Err(done) = self.judge(outcome, clip.get().as_slice(), true) {
                    return Err(self.after(&said, done));
                }
            }
        }
        said += &self.how_far(turn.progress.pasted, turn.progress.total);
        if is_over {
            said += " ";
            said += &self.say("line-over", &[]);
        }
        self.remark(said);
        Ok(self.pasted(0))
    }

    fn copy(&self) -> Result<Done, Done> {
        let mut formats = Vec::new();
        for id in self.order.clips.iter().take(1) {
            formats = self.formats(*id)?;
        }
        if formats.is_empty() {
            return Err(self.not_done(&self.order.why("empty")));
        }
        match self.write_clipboard(&formats) {
            // It stays in its place in the list, where the second click of a double click may follow.
            Ok(()) => Ok(Done::Remark(self.or_stays(self.say("copied", &[])))),
            Err(e) => Err(self.not_written(&e)),
        }
    }

    fn type_out(&self, agreed: bool, target: &paste_run::Target<Target>) -> Result<Done, Done> {
        let mut formats = Vec::new();
        for id in self.order.clips.iter().take(1) {
            formats = self.formats(*id)?;
        }
        if let Some(why) = self.is_over() {
            return Err(self.given_up(why));
        }
        self.until.set(None);
        match paste_run::type_out(&formats, agreed, target, self) {
            Typing::Done => {
                self.used(&self.order.clips);
                self.wipe(&self.order.clips);
                Ok(Done::Pasted(Pasted::Sent, self.chosen()))
            }
            // Only the answers or the clipboard can have brought that into a template.
            Typing::Ask(_) => Err(self.failed("not-typed-unasked")),
            Typing::Stopped { .. } => Err(self.aside(self.say("typing-stopped", &[]))),
            Typing::Refused(e) => {
                Err(self.told(self.say("typing-refused", &[("why", &e.to_string())])))
            }
            Typing::NotTyped(why) => {
                let said = self.order.not_done(&self.reason(&why));
                Err(match why {
                    Why::Blocked(why @ Blocked::NeedsPermission) => {
                        Done::Blocked(why, said, self.chosen())
                    }
                    _ => self.told(said),
                })
            }
            Typing::Nothing => Err(self.failed("nothing-to-type")),
        }
    }

    /// The clip with its placeholders filled in. The inner error is a sentence, and the same would
    /// happen to this clip again.
    fn filled(
        &self,
        id: ClipId,
        answers: &[(String, String)],
    ) -> Result<Result<Filled, String>, Done> {
        let clip = self.stored(id)?;
        if clip.formats.is_empty() {
            return Ok(Err(self.say("gone", &[])));
        }
        if !clip.template {
            return Ok(Ok(Filled {
                formats: clip.formats,
                left: 0,
                cursor_stays: false,
            }));
        }
        let answer_to = |name: &String| {
            let given = answers.iter().find(|(asked, _)| asked == name);
            given.map(|(_, answer)| answer.clone())
        };
        let answers: Option<Vec<String>> = questions(&clip.formats).iter().map(answer_to).collect();
        let Some(answers) = answers else {
            let why = self.order.why("template-changed");
            return Ok(Err(self.order.not_done(&why)));
        };
        let mut clipboard = String::new();
        if takes_clipboard(&clip.formats) {
            clipboard = self.clipboard_text()?;
            self.clipboard.replace(Some(clipboard.clone()));
        }
        let now = now_ms();
        let values = Values {
            now,
            offset_minutes: utc_offset_minutes(now),
            clipboard: &clipboard,
            answers: &answers,
        };
        Ok(fill(clip.formats, &values).map_err(|e| self.order.not_done(&e.to_string())))
    }

    fn formats(&self, id: ClipId) -> Result<Vec<Format>, Done> {
        let filled = self.filled(id, &self.order.answers)?;
        Ok(filled.map_err(|why| self.told(why))?.formats)
    }

    fn stored(&self, id: ClipId) -> Result<Stored, Done> {
        let (to, answer) = mpsc::channel();
        let _ = self.turn.jobs.send(Job::Fetch { id, to });
        let now = Instant::now();
        let until = self.until.get().unwrap_or(now + LATEST);
        match answer.recv_timeout(until.saturating_duration_since(now)) {
            Ok(Ok(mut clip)) => {
                self.marked.borrow_mut().extend(clip.wipe.take());
                Ok(clip)
            }
            Ok(Err(why)) => Err(self.not_done(&why)),
            Err(_) => Err(self.given_up("late")),
        }
    }

    /// What `{=clipboard}` stands for. Our own copy cannot be read back, and after a template it is
    /// the text from before it, or a second paste would hold the first one. Also a copy that is marked
    /// private or that a rule leaves out, so it goes nowhere but into what is written next.
    fn clipboard_text(&self) -> Result<String, Done> {
        let turn = self.turn;
        turn.read_what_nobody_has(false);
        let not_read = || self.not_done(&self.order.why("clipboard-not-read"));
        if !turn.clipboard.holds_own_copy() {
            let only_text = |_: &Source| Wanted::Chosen {
                only: vec!["text/plain".into()],
                without: Vec::new(),
                judge: false,
            };
            let with = Fields {
                // The person asks for what is there, as with the key for a paste.
                private: true,
                max_bytes: MAX_FILLED,
                // The next copy is looked at like the last one, and a rule can need its title.
                title: lock(&turn.shared.recording).fields().title,
                ..Fields::default()
            };
            let read = turn.clipboard.read(&only_text, with);
            let copied = read.map_err(|_| not_read())?;
            let text = copied.as_ref().and_then(|copied| copied.capture.text());
            return Ok(text.unwrap_or_default().to_string());
        }
        turn.text.borrow().clone().ok_or_else(not_read)
    }

    /// The key of the reason if it took too long, or if the person has gone on to something else.
    fn is_over(&self) -> Option<&'static str> {
        if self.until.get().is_some_and(|until| Instant::now() > until) {
            return Some("late");
        }
        let copies = matches!(self.order.what, What::Copy);
        let is_moved = !copies && self.turn.clipboard.target() != self.aim.target;
        self.gone_on().or(is_moved.then_some("moved"))
    }

    /// The key of the reason if there is another copy since one of several clips has arrived. A private
    /// one would be nowhere else.
    fn is_replaced(&self) -> Option<&'static str> {
        let is_replaced = self.has_arrived.get() && !self.holds_own_copy();
        is_replaced.then_some("replaced")
    }

    fn gone_on(&self) -> Option<&'static str> {
        let copies = matches!(self.order.what, What::Copy);
        self.turn.shared.gone_on(self.aim, copies)
    }

    /// Told without our window, which would take the keyboard from whatever the person does now.
    fn given_up(&self, why: &str) -> Done {
        self.aside(self.order.not_done(&self.order.why(why)))
    }

    fn not_written(&self, e: &Error) -> Done {
        match self.over.get() {
            Some(why) => self.given_up(why),
            None => self.not_done(&e.to_string()),
        }
    }

    /// Says what went wrong, if anything did. `all` of the clips were in what was written.
    fn judge(&self, outcome: Outcome, clips: &[ClipId], all: bool) -> Result<(), Done> {
        let on_clipboard = |outcome: &Outcome| {
            use Outcome::{OnlyCopied, Pasted, Unfinished};
            matches!(outcome, Pasted | Unfinished(_) | OnlyCopied(_))
        };
        if on_clipboard(&outcome) {
            self.used(clips);
        }
        if all && matches!(outcome, Outcome::Pasted | Outcome::Unfinished(_)) {
            self.wipe(clips);
        }
        Err(match outcome {
            Outcome::Pasted => return Ok(()),
            Outcome::Unfinished(why) => {
                let enters = matches!(self.order.what, What::Paste { enter: true, .. });
                let key = if enters { "no-enter" } else { "no-cursor" };
                // The clip has arrived, so there is no need for our window.
                self.aside(self.say(key, &[("why", &self.reason(&why))]))
            }
            Outcome::OnlyCopied(Why::Blocked(why)) => {
                Done::Pasted(Pasted::OnlyCopied(why), self.chosen())
            }
            Outcome::OnlyCopied(_) if self.over.get().is_some() => {
                let why = self.order.why(self.over.get().unwrap_or_default());
                self.aside(self.say("only-copied", &[("why", &why)]))
            }
            Outcome::OnlyCopied(Why::KeysHeld) => self.failed("keys-held"),
            Outcome::OnlyCopied(why @ Why::Partly(_)) => {
                self.told(self.say("perhaps-pasted", &[("why", &self.reason(&why))]))
            }
            Outcome::OnlyCopied(why) => {
                self.told(self.say("only-copied", &[("why", &self.reason(&why))]))
            }
            Outcome::Replaced => self.failed("replaced"),
            Outcome::NotCopied(e) => self.not_written(&e),
            Outcome::Nothing => self.failed("nothing"),
        })
    }

    fn reason(&self, why: &Why) -> String {
        let key = match why {
            Why::TargetChanged | Why::Ended if self.gone_on() == Some("other-history") => {
                "other-history"
            }
            Why::Blocked(Blocked::NeedsPermission) => "needs-permission",
            Why::Blocked(Blocked::ElevatedTarget) => "elevated-target",
            Why::Blocked(Blocked::NoTarget) => "no-target",
            Why::Blocked(Blocked::NotInFront) => "not-in-front",
            Why::TargetChanged => "target-changed",
            Why::Replaced => "replaced",
            Why::Ended => "ended",
            Why::KeysHeld => "keys-held",
            Why::Keys(e) | Why::Partly(e) => return e.to_string(),
        };
        self.order.why(key)
    }

    fn used(&self, clips: &[ClipId]) {
        // In another history the numbers belong to other clips.
        if clips.is_empty() || self.gone_on() == Some("other-history") {
            return;
        }
        let _ = self.turn.jobs.send(Job::Used(clips.to_vec()));
    }

    /// After `used`, which needs the clip.
    fn wipe(&self, clips: &[ClipId]) {
        let mut marked = self.marked.borrow_mut();
        for wipe in marked.extract_if(.., |wipe| clips.contains(&wipe.id)) {
            if self.gone_on() != Some("other-history") {
                let _ = self.turn.jobs.send(Job::Pasted(wipe));
            }
        }
    }

    fn stays(&self) -> bool {
        !self.marked.borrow().is_empty()
    }

    /// Nobody knows whether the person pastes it by hand now, so it does not go after that.
    fn or_stays(&self, text: String) -> String {
        if !self.stays() {
            return text;
        }
        format!("{text} {}", self.order.lang.say("privacy.stays", &[]))
    }

    fn pasted(&self, left_out: usize) -> Done {
        if left_out > 0 {
            let count = self.order.lang.number(left_out as u64);
            self.remark(self.or_stays(self.say("left-out", &[("count", &count)])));
        }
        Done::Pasted(Pasted::Sent, self.chosen())
    }

    fn how_far(&self, done: usize, all: usize) -> String {
        let count = |n: usize| self.order.lang.number(n as u64);
        self.say("how-far", &[("done", &count(done)), ("all", &count(all))])
    }

    /// Says something first, if there is anything. Together with the rest, because a second notice
    /// would take the place of the first before anybody has read it.
    fn after(&self, first: &str, done: Done) -> Done {
        if first.is_empty() {
            return done;
        }
        let both = |then: &str| format!("{} {then}", first.trim_end());
        match done {
            Done::Failed(then, chosen) => Done::Failed(both(&then), chosen),
            Done::Pasted(Pasted::OnlyCopied(why), chosen) => {
                Done::Blocked(why, both(&only_copied(&self.order.lang, why)), chosen)
            }
            done => done,
        }
    }

    fn remark(&self, text: String) {
        (self.turn.done)(Done::Remark(text));
    }

    fn say(&self, key: &str, values: &[(&str, &str)]) -> String {
        self.order.lang.say(&format!("paste.{key}"), values)
    }

    fn failed(&self, key: &str) -> Done {
        self.told(self.say(key, &[]))
    }

    fn not_done(&self, why: &str) -> Done {
        self.told(self.order.not_done(why))
    }

    fn told(&self, text: String) -> Done {
        Done::Failed(text, self.chosen())
    }

    /// Our window comes back for what went wrong, but not once a clip has arrived.
    fn chosen(&self) -> Chosen {
        Chosen {
            at: self.aim.at,
            here: self.aim.here && !self.has_arrived.get(),
            stays: self.stays(),
        }
    }

    /// Told without our window.
    fn aside(&self, text: String) -> Done {
        let here = false;
        Done::Failed(
            text,
            Chosen {
                here,
                ..self.chosen()
            },
        )
    }
}

impl<F: Fn(Done)> System for Desk<'_, F> {
    type Window = Target;

    fn target(&self) -> Option<Target> {
        let is_over = self.over.get().or_else(|| self.gone_on()).is_some();
        self.turn.clipboard.target().filter(|_| !is_over)
    }

    fn write_clipboard(&self, formats: &[Format]) -> Result<(), Error> {
        // The person may have gone on or copied something else since, also between two tries.
        let is_wanted = || {
            self.over.set(self.is_over().or_else(|| self.is_replaced()));
            self.over.get().is_none()
        };
        self.turn.put(formats, self.clipboard.take(), is_wanted)?;
        self.over.set(self.is_over());
        Ok(())
    }

    fn holds_own_copy(&self) -> bool {
        self.turn.clipboard.holds_own_copy()
    }

    fn bring_forward(&self, window: &Target) -> Result<(), Blocked> {
        self.turn.clipboard.bring_forward(window)
    }

    fn paste_if_in_front(&self, window: &Target, keys: &[Keystroke]) -> Result<Pasted, Error> {
        self.turn.clipboard.paste_if_in_front(window, keys)
    }

    fn type_text(&self, window: &Target, text: &str, delay: Duration) -> Result<Typed, Error> {
        self.turn.let_take();
        let mut looked = Instant::now();
        // Esc and another window end it without our help.
        let mut stop = || {
            if looked.elapsed() >= LOOK {
                self.turn.read_what_nobody_has(false);
                looked = Instant::now();
            }
            self.gone_on().is_some()
        };
        let clipboard = &self.turn.clipboard;
        clipboard.type_text(window, text, delay, &mut stop)
    }

    fn wait_for_modifiers_up(&self, limit: Duration) -> bool {
        self.turn.clipboard.wait_for_modifiers_up(limit)
    }

    fn pause(&self, time: Duration) {
        self.turn.pause(time);
    }

    fn keep_clip(&self, time: Duration) {
        self.turn.taken.set(Some(Instant::now() + time));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::{Requests, spawn};
    use crate::recording::Recording;
    use crate::settings::AppKeystrokes;
    use hoardling_core::{App, Capture, Origin};
    use hoardling_sys::fake::Fake;
    use hoardling_sys::{Clipboard, Platform};
    use std::path::Path;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{Receiver, Sender};

    const PASTE: What = What::Paste {
        plain: false,
        enter: false,
    };
    const PASTE_KEYS: &str = if cfg!(target_os = "macos") {
        "Cmd+V"
    } else {
        "Ctrl+V"
    };
    const LINE_END: &str = if cfg!(windows) { "\r\n" } else { "\n" };
    const PATIENCE: Duration = Duration::from_secs(20);

    fn format(name: &str, text: &str) -> Format {
        Format {
            name: name.into(),
            data: text.into(),
        }
    }

    fn text(text: &str) -> Stored {
        Stored {
            formats: vec![format("text/plain", text)],
            template: false,
            wipe: None,
        }
    }

    fn template(written: &str) -> Stored {
        Stored {
            template: true,
            ..text(written)
        }
    }

    fn files(addresses: &str) -> Stored {
        Stored {
            formats: vec![format("text/uri-list", addresses)],
            template: false,
            wipe: None,
        }
    }

    fn gone() -> Stored {
        Stored {
            formats: Vec::new(),
            template: false,
            wipe: None,
        }
    }

    fn order(what: What, clips: &[i64]) -> Order {
        Order {
            clips: clips.iter().map(|id| ClipId(*id)).collect(),
            what,
            answers: Vec::new(),
            settings: Settings::default(),
            lang: Arc::new(Lang::new("en", &[])),
            own_keys: true,
        }
    }

    /// The clips that were used, the text of the copies that were saved, and the clips that go.
    type Told = (Sender<ClipId>, Sender<String>, Sender<ClipId>);

    /// Answers with the clips, of which the first one has the id 1.
    fn history(asked: Receiver<Job>, clips: Vec<Stored>, slow: Duration, tell: Told) {
        for job in asked {
            match job {
                Job::Fetch { id, to } => {
                    thread::sleep(slow);
                    let clip = &clips[id.0 as usize - 1];
                    let wipe = clip.wipe.as_ref();
                    let _ = to.send(Ok(Stored {
                        formats: clip.formats.clone(),
                        template: clip.template,
                        wipe: wipe.map(|wipe| Wipe { id, ..*wipe }),
                    }));
                }
                Job::Used(ids) => ids.iter().for_each(|id| tell.0.send(*id).unwrap()),
                Job::Capture(copied, ..) => {
                    let text = copied.capture.text().unwrap_or_default();
                    let _ = tell.1.send(text.to_string());
                }
                Job::Pasted(wipe) => tell.2.send(wipe.id).unwrap(),
                _ => {}
            }
        }
    }

    struct Thread {
        fake: Fake,
        requests: Requests,
        done: Receiver<Done>,
        used: Receiver<ClipId>,
        saved: Receiver<String>,
        wiped: Receiver<ClipId>,
    }

    impl Thread {
        fn new(clips: Vec<Stored>) -> Thread {
            Thread::slow(clips, Duration::ZERO)
        }

        fn slow(clips: Vec<Stored>, slow: Duration) -> Thread {
            let fake = Fake::default();
            fake.remember_target();
            let (jobs, asked) = mpsc::channel();
            let (tell_used, used) = mpsc::channel();
            let (tell_saved, saved) = mpsc::channel();
            let (tell_wiped, wiped) = mpsc::channel();
            let told = (tell_used, tell_saved, tell_wiped);
            thread::spawn(move || history(asked, clips, slow, told));
            let (tell, done) = mpsc::channel();
            let mut loaded = Settings::load(Path::new("no such folder"));
            loaded.settings.skip_apps = vec!["Vault".into()];
            loaded.settings.skip_windows = vec!["Bank".into()];
            let lang = Arc::new(Lang::new("en", &[]));
            let recording = Arc::new(Recording::new(&loaded, lang));
            let done_with = move |done| {
                let _ = tell.send(done);
            };
            let requests = spawn(fake.clipboard(), recording, jobs, done_with).unwrap();
            Thread {
                fake,
                requests,
                done,
                used,
                saved,
                wiped,
            }
        }

        fn begin(&self, order: Order) {
            let aim = self.requests.aim(Platform::target(&self.fake), true);
            self.requests.paste(order, aim);
        }

        /// Everything that is said about what has begun, in order.
        fn said(&self) -> Vec<String> {
            // A paste of long ago ends in its own words.
            let mut aim = self.requests.aim(Platform::target(&self.fake), true);
            aim.at -= Duration::from_secs(3);
            self.requests.paste(order(What::Copy, &[1]), aim);
            let mut said = Vec::new();
            loop {
                let one = match self.done.recv_timeout(PATIENCE).expect("an answer") {
                    Done::Failed(text, _) if text.starts_with("Not copied: it took too long") => {
                        return said;
                    }
                    Done::Failed(text, _) | Done::Blocked(_, text, _) => text,
                    Done::Remark(text) => text,
                    Done::Pasted(Pasted::Sent, _) => "pasted".into(),
                    Done::Pasted(Pasted::OnlyCopied(why), _) => format!("{why:?}"),
                    _ => continue,
                };
                said.push(one);
            }
        }

        fn carry_out(&self, order: Order) -> Vec<String> {
            self.begin(order);
            self.said()
        }

        /// The keys that arrived, each with the text that was on the clipboard.
        fn sent(&self) -> Vec<(Vec<Keystroke>, String)> {
            let sent = self.fake.sent().into_iter();
            let text = |formats: &[Format]| text_of(formats).unwrap_or_default().to_string();
            sent.map(|sent| (sent.keys, text(&sent.clipboard)))
                .collect()
        }

        fn copy(&self, text: &str) {
            let (capture, sources) = copy_in("Mail", text);
            self.fake.copy(capture, sources);
        }

        /// Waits for each of them, since the history does its work a moment later.
        fn used(&self, clips: &[i64]) {
            for clip in clips {
                let used = self.used.recv_timeout(PATIENCE).expect("a clip was used");
                assert_eq!(used, ClipId(*clip));
            }
            assert!(self.used.try_recv().is_err());
        }

        /// The person copies one after another. The history has each before the next one comes.
        fn copies_are_saved(&self) {
            for text in ["a", "b", "c"] {
                self.copy(text);
                let saved = self.saved.recv_timeout(PATIENCE);
                assert_eq!(saved.as_deref(), Ok(text));
            }
        }

        fn until(&self, done: impl Fn(&Fake) -> bool) {
            let end = Instant::now() + PATIENCE;
            while !done(&self.fake) {
                assert!(Instant::now() < end, "still waiting");
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    fn copy_in(program: &str, text: &str) -> (Capture, Vec<Source>) {
        let capture = Capture {
            formats: vec![format("text/plain", text)],
            source_app: None,
            at: 0,
            origin: Origin::default(),
        };
        let source = Source {
            program: Some(program.into()),
            ..Source::default()
        };
        (capture, vec![source])
    }

    fn keys(names: &str) -> Vec<Keystroke> {
        let names = names.split(' ');
        names.map(|name| Keystroke::parse(name).unwrap()).collect()
    }

    fn pasted(text: &str) -> (Vec<Keystroke>, String) {
        (keys(PASTE_KEYS), text.into())
    }

    #[test]
    fn several_clips_are_pasted_as_picked_and_enter_comes_last() {
        let thread = Thread::new(vec![text("one"), text("two"), text("three")]);
        let what = What::Paste {
            plain: false,
            enter: true,
        };
        assert_eq!(thread.carry_out(order(what, &[3, 1, 2])), ["pasted"]);
        let enter = (keys("Enter"), "two".to_string());
        let all = [pasted("three"), pasted("one"), pasted("two"), enter];
        assert_eq!(thread.sent(), all);
        thread.used(&[3, 1, 2]);
    }

    #[test]
    fn the_rest_stays_out_of_a_window_that_was_opened_meanwhile() {
        let thread = Thread::new(vec![text("one"), text("two"), text("three")]);
        let mut order = order(PASTE, &[1, 2, 3]);
        order.settings.paste_delay = 500;
        thread.begin(order);
        thread.until(|fake| !fake.sent().is_empty());
        thread.fake.put_in_front(Some(2));
        let not_in_front = "Copied, but not pasted, because that window was not in front. \
                            Paste it yourself.";
        let said = format!("Pasted 1 of 3 clips. {not_in_front}");
        assert_eq!(thread.said(), [said]);
        assert_eq!(thread.sent(), [pasted("one")]);
        assert_eq!(thread.fake.written(), text("two").formats);
    }

    /// The first one has arrived, and the next one comes in a moment.
    fn between_two_clips() -> Thread {
        let thread = Thread::new(vec![text("one"), text("two")]);
        let mut order = order(PASTE, &[1, 2]);
        order.settings.paste_delay = 400;
        thread.begin(order);
        thread.until(|fake| !fake.sent().is_empty());
        thread
    }

    #[test]
    fn a_copy_between_two_clips_stays_and_ends_the_paste() {
        let replaced = "Pasted 1 of 2 clips. Not pasted: something else was copied meanwhile.";
        for is_private in [true, false] {
            let thread = between_two_clips();
            if is_private {
                // All that is seen of it is that there is another one.
                thread.fake.set_clipboard_number(thread.fake.number() + 1);
            } else {
                thread.copy("theirs");
                let saved = thread.saved.recv_timeout(PATIENCE);
                assert_eq!(saved.as_deref(), Ok("theirs"));
            }
            assert_eq!(thread.said(), [replaced]);
            assert_eq!(thread.sent(), [pasted("one")]);
            assert_eq!(thread.fake.written(), text("one").formats);
        }
    }

    #[test]
    fn what_follows_a_paste_lets_the_program_take_the_clip_first() {
        for what in [PASTE, What::Copy, What::Type { agreed: true }] {
            let thread = Thread::new(vec![text("one"), text("two")]);
            let start = Instant::now();
            thread.carry_out(order(PASTE, &[1]));
            thread.carry_out(order(what, &[2]));
            assert!(start.elapsed() >= Duration::from_millis(100));
            assert_eq!(thread.sent()[0], pasted("one"));
        }
    }

    #[test]
    fn a_paste_under_way_ends_with_hoardling() {
        let the_end = |thread: &Thread| {
            thread.requests.stop(false);
            while thread.done.recv_timeout(PATIENCE).is_ok() {}
        };
        let thread = between_two_clips();
        the_end(&thread);
        assert_eq!(thread.sent(), [pasted("one")]);

        let long = "ab".repeat(2000);
        let thread = Thread::new(vec![text(&long)]);
        thread.begin(order(What::Type { agreed: true }, &[1]));
        thread.until(|fake| !fake.typed().is_empty());
        the_end(&thread);
        assert!(thread.fake.typed().len() < long.len());
    }

    #[test]
    fn a_clip_does_not_count_as_used_in_the_history_that_came_after_it() {
        let thread = Thread::new(vec![text("one")]);
        let what = What::Paste {
            plain: false,
            enter: true,
        };
        let mut order = order(what, &[1]);
        order.settings.paste_delay = 400;
        thread.begin(order);
        thread.until(|fake| !fake.sent().is_empty());
        thread.requests.forget();
        thread.said();
        // The history has done its work once it lets go of the other end.
        thread.requests.stop(false);
        assert!(thread.used.recv_timeout(PATIENCE).is_err());
    }

    #[test]
    fn a_history_that_does_not_answer_is_given_up_soon() {
        let thread = Thread::slow(vec![text("one")], Duration::from_secs(8));
        let start = Instant::now();
        let said = thread.carry_out(order(PASTE, &[1]));
        assert_eq!(said, ["Not pasted: it took too long. Try again."]);
        assert!(start.elapsed() < Duration::from_secs(6));
    }

    #[test]
    fn a_missing_clip_ends_a_paste_of_several_and_is_said() {
        let thread = Thread::new(vec![text("one"), gone(), text("three")]);
        let said = thread.carry_out(order(PASTE, &[1, 2, 3]));
        assert_eq!(said, ["Pasted 1 of 3 clips. That clip is no longer there."]);
        assert_eq!(thread.sent(), [pasted("one")]);
    }

    #[test]
    fn joined_clips_are_one_paste_with_the_separator() {
        let clips = vec![text("one"), text("two"), files("file:///home/a.txt")];
        let thread = Thread::new(clips);
        let mut order = order(What::Joined, &[2, 3, 1]);
        order.settings.paste_separator = ", ".into();
        let left_out = "Left out, because there was nothing in it to paste: 1.";
        assert_eq!(thread.carry_out(order), [left_out, "pasted"]);
        assert_eq!(thread.sent(), [pasted("two, one")]);
        thread.used(&[2, 3, 1]);
    }

    #[test]
    fn files_are_pasted_as_their_paths_or_names() {
        let clips = vec![
            files("file:///home/a%20b.txt\r\nfile:///home/c.txt"),
            text("one"),
        ];
        let thread = Thread::new(clips);
        thread.carry_out(order(What::Paths, &[1]));
        thread.carry_out(order(What::Names, &[1]));
        let paths = format!("/home/a b.txt{LINE_END}/home/c.txt");
        let names = format!("a b.txt{LINE_END}c.txt");
        assert_eq!(thread.sent(), [pasted(&paths), pasted(&names)]);
        // Nothing takes the place of what is on the clipboard.
        let said = thread.carry_out(order(What::Paths, &[2]));
        let nothing = "Not pasted, because there is nothing in it to paste.";
        assert_eq!(said, [nothing]);
        assert_eq!(text_of(&thread.fake.written()), Some(&*names));
    }

    #[test]
    fn a_copy_sends_no_key_and_does_not_count_as_a_paste() {
        let thread = Thread::new(vec![text("one"), gone()]);
        // Whichever window is in front by then.
        let aim = thread.requests.aim(Platform::target(&thread.fake), true);
        thread.fake.put_in_front(Some(2));
        thread.fake.remember_target();
        thread.requests.paste(order(What::Copy, &[1]), aim);
        assert_eq!(thread.said(), ["Copied."]);
        assert_eq!(thread.fake.written(), text("one").formats);
        assert!(thread.sent().is_empty());
        thread.used(&[]);
        let gone = "That clip is no longer there.";
        assert_eq!(thread.carry_out(order(What::Copy, &[2])), [gone]);
        assert_eq!(thread.fake.written(), text("one").formats);
    }

    fn line(clips: &[i64], answers: &[(&str, &str)]) -> (What, Arc<AtomicBool>) {
        let ended = Arc::new(AtomicBool::new(false));
        let clips = clips.iter().map(|id| ClipId(*id)).collect();
        let owned = |(name, answer): &(&str, &str)| (name.to_string(), answer.to_string());
        let answers = answers.iter().map(owned).collect();
        let line = Line::new(clips, answers, ended.clone());
        (What::Next(Arc::new(Mutex::new(line))), ended)
    }

    #[test]
    fn a_line_gives_one_clip_for_each_press() {
        let thread = Thread::new(vec![text("one"), gone(), text("three")]);
        let (next, _) = line(&[3, 2, 1], &[]);
        let press = || thread.carry_out(order(next.clone(), &[]));
        assert_eq!(press(), ["Pasted 1 of 3 clips.", "pasted"]);
        assert_eq!(thread.sent(), [pasted("three")]);
        let passed = "Clips that could not be pasted and were passed over: 1.";
        let last = format!("{passed} Pasted 2 of 3 clips. The line is finished.");
        assert_eq!(press(), [last.as_str(), "pasted"]);
        assert_eq!(thread.sent(), [pasted("three"), pasted("one")]);
        thread.used(&[3, 1]);
        let over = "No clip is in line. Choose some and use “Paste one after another” first.";
        assert_eq!(press(), [over]);
        assert_eq!(thread.sent().len(), 2);
    }

    #[test]
    fn a_line_ends_with_its_last_clip_even_if_that_one_is_gone() {
        let thread = Thread::new(vec![gone()]);
        let (next, _) = line(&[1], &[]);
        let passed = "Clips that could not be pasted and were passed over: 1.";
        let said = thread.carry_out(order(next, &[]));
        assert_eq!(said, [format!("{passed} The line is finished.")]);
    }

    #[test]
    fn a_line_that_was_ended_pastes_nothing_more() {
        let thread = Thread::new(vec![text("one"), text("two")]);
        let (next, ended) = line(&[1, 2], &[]);
        thread.carry_out(order(next.clone(), &[]));
        ended.store(true, Ordering::Relaxed);
        thread.carry_out(order(next, &[]));
        assert_eq!(thread.sent(), [pasted("one")]);
    }

    #[test]
    fn a_clip_in_line_comes_again_if_the_keys_were_held() {
        let thread = Thread::new(vec![text("one")]);
        let (next, _) = line(&[1], &[]);
        thread.fake.hold_modifiers(true);
        let said = thread.carry_out(order(next.clone(), &[]));
        assert!(
            said[0].contains("the keys were still held down"),
            "{said:?}"
        );
        assert!(thread.sent().is_empty());
        thread.fake.hold_modifiers(false);
        thread.carry_out(order(next, &[]));
        assert_eq!(thread.sent(), [pasted("one")]);
    }

    #[test]
    fn presses_that_waited_for_the_one_before_are_not_late() {
        let slow = Duration::from_millis(800);
        let clips = vec![text("one"), text("two"), text("three"), text("four")];
        let thread = Thread::slow(clips, slow);
        let (next, _) = line(&[1, 2, 3, 4], &[]);
        for _ in 0..4 {
            thread.begin(order(next.clone(), &[]));
        }
        thread.said();
        let all = ["one", "two", "three", "four"].map(pasted);
        assert_eq!(thread.sent(), all);
    }

    #[test]
    fn the_answers_go_into_every_template() {
        let clips = vec![
            template("Dear {=ask:Name},"),
            template("{=ask:Place}, {=ask:Name}"),
            text("{=ask:Name}"),
        ];
        let answers = [("Name", "Ada"), ("Place", "Bonn")];
        let thread = Thread::new(clips);
        let mut order = order(What::Joined, &[1, 2, 3]);
        order.answers = answers.map(|(a, b)| (a.into(), b.into())).to_vec();
        order.settings.paste_separator = "|".into();
        thread.carry_out(order);
        let joined = "Dear Ada,|Bonn, Ada|{=ask:Name}";
        assert_eq!(thread.sent(), [pasted(joined)]);
        let (next, _) = line(&[2], &answers);
        thread.carry_out(super::tests::order(next, &[]));
        assert_eq!(thread.sent()[1], pasted("Bonn, Ada"));
    }

    #[test]
    fn a_template_that_asks_for_something_else_by_now_is_not_pasted() {
        let thread = Thread::new(vec![template("{=ask:Name} {=ask:Place}")]);
        let mut one = order(PASTE, &[1]);
        one.answers = vec![("Name".into(), "Ada".into())];
        let said = thread.carry_out(one);
        assert!(said[0].contains("asks for something else"), "{said:?}");
        assert_eq!(thread.fake.written(), []);
        // In a line it makes room for the next one.
        let (next, _) = line(&[1], &[]);
        let said = thread.carry_out(order(next, &[]));
        assert!(said[0].contains("passed over: 1"), "{said:?}");
    }

    #[test]
    fn a_template_takes_the_text_that_was_copied_before_it() {
        let clips = vec![template("<{=clipboard}>"), text("ours")];
        let thread = Thread::new(clips);
        thread.carry_out(order(PASTE, &[1]));
        thread.copy("theirs");
        for _ in 0..2 {
            thread.carry_out(order(PASTE, &[1]));
        }
        // Our own copy cannot be read back.
        thread.carry_out(order(PASTE, &[2]));
        for _ in 0..2 {
            thread.carry_out(order(PASTE, &[1]));
        }
        let all = ["<>", "<theirs>", "<theirs>", "ours", "<ours>", "<ours>"];
        assert_eq!(thread.sent(), all.map(pasted));
    }

    /// The person asks for it, and the key for a paste would give the same.
    #[test]
    fn a_copy_that_nobody_may_keep_goes_into_a_template_and_nowhere_else() {
        for is_marked in [true, false] {
            let ways = [
                (PASTE, vec![1]),
                (What::Joined, vec![2, 1]),
                (What::Copy, vec![1]),
                (line(&[1], &[]).0, vec![]),
                (What::Type { agreed: true }, vec![1]),
            ];
            for (what, clips) in ways {
                let thread = Thread::new(vec![template("<{=clipboard}>"), text("ours")]);
                let (program, secret) = if is_marked {
                    ("Mail", "s3cret")
                } else {
                    ("Vault", "hunter2")
                };
                let (capture, sources) = copy_in(program, secret);
                if is_marked {
                    thread.fake.copy_private(capture, sources);
                } else {
                    thread.fake.copy(capture, sources);
                }
                let mut said = thread.carry_out(order(what.clone(), &clips));
                if !matches!(what, What::Type { .. }) {
                    let written = thread.fake.written();
                    let written = text_of(&written).unwrap_or_default();
                    assert!(written.contains(&format!("<{secret}>")), "{written}");
                    assert!(thread.fake.is_marked());
                    // The same text again, which only this thread has by now.
                    said.extend(thread.carry_out(order(PASTE, &[1])));
                    assert_eq!(thread.sent().last(), Some(&pasted(&format!("<{secret}>"))));
                    assert!(thread.fake.is_marked());
                } else {
                    assert_eq!(thread.fake.typed(), format!("<{secret}>"));
                }
                // What goes wrong is told without it.
                thread.fake.keep_busy(20);
                said.extend(thread.carry_out(order(PASTE, &[1])));
                thread.fake.keep_busy(0);
                thread.fake.block(Blocked::NoTarget);
                said.extend(thread.carry_out(order(PASTE, &[1])));
                assert!(said.iter().all(|said| !said.contains(secret)), "{said:?}");
                // The event of our own copy is still to come.
                thread.requests.read();
                thread.requests.stop(false);
                assert!(thread.saved.recv_timeout(PATIENCE).is_err());
            }
        }
    }

    #[test]
    fn a_template_leaves_the_next_copy_its_title_and_other_clips_without_a_mark() {
        let thread = Thread::new(vec![template("<{=clipboard}>"), text("ours")]);
        thread.copy("theirs");
        thread.carry_out(order(PASTE, &[1]));
        // Without it the system looks at the next copy without its title, and a rule can need that.
        assert!(thread.fake.asked().is_some_and(|asked| asked.title));
        thread.carry_out(order(PASTE, &[2]));
        assert!(!thread.fake.is_marked());
    }

    #[test]
    fn a_template_is_not_pasted_with_a_hole_for_the_clipboard() {
        let thread = Thread::new(vec![template("<{=clipboard}>")]);
        thread.copy(&"a".repeat(MAX_FILLED + 1));
        let said = thread.carry_out(order(PASTE, &[1]));
        assert!(said[0].starts_with("Not pasted: "), "{said:?}");
        thread.fake.refuse("read");
        thread.copy("theirs");
        let said = thread.carry_out(order(PASTE, &[1]));
        assert!(said[0].starts_with("Not pasted: "), "{said:?}");
        assert_eq!(thread.fake.written(), []);
    }

    #[test]
    fn the_cursor_goes_to_its_place_unless_enter_follows() {
        let thread = Thread::new(vec![template("Dear {=cursor},")]);
        thread.carry_out(order(PASTE, &[1]));
        let left = (keys("Left"), "Dear ,".to_string());
        assert_eq!(thread.sent(), [pasted("Dear ,"), left.clone()]);
        // Neither would it be right between two clips.
        thread.carry_out(order(PASTE, &[1, 1]));
        assert_eq!(
            thread.sent().iter().filter(|sent| **sent == left).count(),
            1
        );
        let what = What::Paste {
            plain: false,
            enter: true,
        };
        thread.carry_out(order(what, &[1]));
        assert_eq!(thread.sent().last().unwrap().0, keys("Enter"));
    }

    #[test]
    fn the_keys_are_those_of_the_app_unless_it_has_more_rights() {
        let thread = Thread::new(vec![text("one")]);
        thread.fake.set_app(App {
            program: Some("oldterm.exe".into()),
            ..App::default()
        });
        for (own_keys, sent) in [(true, "Shift+Insert"), (false, PASTE_KEYS)] {
            let mut order = order(PASTE, &[1]);
            order.settings.app_keystrokes = vec![AppKeystrokes {
                app: "oldterm.exe".into(),
                copy: Vec::new(),
                paste: vec!["Shift+Insert".into()],
            }];
            order.own_keys = own_keys;
            thread.carry_out(order);
            assert_eq!(thread.sent().last().unwrap().0, keys(sent));
        }
    }

    #[test]
    fn typing_leaves_the_clipboard_alone() {
        let clips = vec![text("one"), text("one\ntwo"), files("file:///home/a.txt")];
        let thread = Thread::new(clips);
        let typed = |agreed, clip| thread.carry_out(order(What::Type { agreed }, &[clip]));
        assert_eq!(typed(false, 1), ["pasted"]);
        thread.used(&[1]);
        let said = typed(false, 2);
        assert!(said[0].starts_with("Nothing was typed"), "{said:?}");
        assert_eq!(thread.fake.typed(), "one");
        assert_eq!(typed(true, 2), ["pasted"]);
        assert_eq!(thread.fake.typed(), "oneone\ntwo");
        assert_eq!(typed(true, 3), ["This clip has no text to type."]);
        assert_eq!(thread.fake.written(), []);
        assert!(thread.sent().is_empty());
    }

    #[test]
    fn a_history_that_answers_late_leaves_everything_alone() {
        let slow = LATEST + Duration::from_millis(500);
        for (what, nothing) in [
            (PASTE, "Not pasted"),
            (What::Joined, "Not pasted"),
            (What::Type { agreed: true }, "Nothing was typed"),
        ] {
            let thread = Thread::slow(vec![text("one")], slow);
            let said = format!("{nothing}: it took too long. Try again.");
            assert_eq!(thread.carry_out(order(what, &[1])), [said]);
            assert_eq!(thread.fake.written(), []);
            assert_eq!(thread.fake.typed(), "");
            thread.used(&[]);
        }
    }

    #[test]
    fn the_wait_before_a_paste_does_not_make_it_late() {
        let thread = Thread::new(vec![text("one")]);
        let mut order = order(PASTE, &[1]);
        order.settings.paste_delay = 2100;
        assert_eq!(thread.carry_out(order), ["pasted"]);
        assert_eq!(thread.sent(), [pasted("one")]);
    }

    #[test]
    fn no_key_is_sent_once_the_window_was_opened_again() {
        for (happens, why) in [
            (Requests::opened as fn(&Requests), "window was chosen"),
            (Requests::forget, "history was opened"),
        ] {
            let thread = Thread::new(vec![text("one")]);
            let mut order = order(PASTE, &[1]);
            order.settings.paste_delay = 500;
            thread.begin(order);
            thread.until(|fake| !fake.written().is_empty());
            happens(&thread.requests);
            let said = format!("Copied, but not pasted: another {why} meanwhile.");
            assert_eq!(thread.said(), [said]);
            assert!(thread.sent().is_empty());
        }
    }

    #[test]
    fn a_clip_is_not_late_because_of_the_ones_before_it() {
        let clips = vec![text("one"), text("two"), text("three")];
        let thread = Thread::slow(clips, Duration::from_millis(1200));
        assert_eq!(thread.carry_out(order(PASTE, &[1, 2, 3])), ["pasted"]);
        assert_eq!(thread.sent(), ["one", "two", "three"].map(pasted));
    }

    #[test]
    fn copies_are_saved_while_a_paste_waits() {
        let thread = Thread::new(vec![text("one")]);
        let mut order = order(PASTE, &[1]);
        order.settings.paste_delay = 2000;
        thread.begin(order);
        thread.until(|fake| !fake.written().is_empty());
        thread.copies_are_saved();
        let replaced = "Not pasted, because another program changed the clipboard meanwhile.";
        assert_eq!(thread.said(), [replaced]);
        assert!(thread.sent().is_empty());
    }

    #[test]
    fn typing_for_a_window_that_is_not_in_front_any_more_does_not_bring_ours_back() {
        let thread = Thread::slow(vec![text("one")], Duration::from_millis(600));
        thread.begin(order(What::Type { agreed: true }, &[1]));
        thread::sleep(Duration::from_millis(200));
        thread.fake.put_in_front(Some(2));
        thread.fake.remember_target();
        let Ok(Done::Failed(said, chosen)) = thread.done.recv_timeout(PATIENCE) else {
            panic!("something else was said");
        };
        let moved = "Nothing was typed: another window was chosen meanwhile. Try again.";
        assert_eq!(said, moved);
        assert!(!chosen.here);
        assert_eq!(thread.fake.typed(), "");
    }

    #[test]
    fn copies_are_saved_while_a_clip_is_typed() {
        let long = "ab".repeat(100);
        let thread = Thread::new(vec![text(&long)]);
        let type_out = || order(What::Type { agreed: true }, &[1]);
        thread.begin(type_out());
        thread.until(|fake| !fake.typed().is_empty());
        thread.copies_are_saved();
        assert_ne!(thread.fake.typed(), long);
        assert_eq!(thread.said(), ["pasted"]);
        assert_eq!(thread.fake.typed(), long);
        assert_eq!(thread.fake.reads(), 3);
        // Nothing takes the place of the last of them.
        assert_eq!(thread.fake.written(), []);

        thread.begin(type_out());
        thread.until(|fake| fake.typed().len() > long.len());
        thread.requests.opened();
        let stopped = "Typing was stopped, so not all of the text is there.";
        assert_eq!(thread.said(), [stopped]);
    }

    #[test]
    fn a_clip_counts_as_pasted_when_only_enter_fails() {
        let thread = Thread::new(vec![text("one"), text("two")]);
        let what = What::Paste {
            plain: false,
            enter: true,
        };
        let mut order = order(what, &[1, 2]);
        order.settings.paste_delay = 300;
        thread.begin(order);
        thread.until(|fake| fake.sent().len() == 2);
        thread.fake.put_in_front(Some(2));
        let no_enter = "Pasted 2 of 2 clips. Pasted, but Enter was not pressed: that window was \
                        not in front.";
        assert_eq!(thread.said(), [no_enter]);
    }

    #[test]
    fn the_clips_that_were_passed_over_are_told_when_the_next_one_fails() {
        let passed = "Clips that could not be pasted and were passed over: 1.";
        let thread = Thread::new(vec![gone(), text("two")]);
        thread.fake.hold_modifiers(true);
        let said = thread.carry_out(order(line(&[1, 2], &[]).0, &[]));
        assert!(said[0].starts_with(passed), "{said:?}");
        assert!(said[0].contains("still held down"), "{said:?}");

        let slow = Duration::from_millis(1200);
        let thread = Thread::slow(vec![gone(), text("two")], slow);
        let said = thread.carry_out(order(line(&[1, 2], &[]).0, &[]));
        let late = format!("{passed} Not pasted: it took too long. Try again.");
        assert_eq!(said, [late]);
    }

    #[test]
    fn a_template_that_was_passed_over_leaves_nothing_for_the_next_one() {
        let clips = vec![
            template("{=clipboard}"),
            text("ours"),
            template("<{=clipboard}>"),
        ];
        let thread = Thread::new(clips);
        thread.carry_out(order(line(&[1, 2], &[]).0, &[]));
        thread.carry_out(order(PASTE, &[3]));
        assert_eq!(thread.sent(), ["ours", "<ours>"].map(pasted));
    }

    #[test]
    fn a_copy_and_typing_have_their_own_words() {
        let clips = vec![template("{=clipboard}"), template("{=ask:Name}")];
        let thread = Thread::new(clips);
        let nothing = "Not copied: there is nothing in it.";
        assert_eq!(thread.carry_out(order(What::Copy, &[1])), [nothing]);
        let changed = "the template asks for something else by now. Try again.";
        let said = thread.carry_out(order(What::Copy, &[2]));
        assert_eq!(said, [format!("Not copied: {changed}")]);
        let what = What::Type { agreed: false };
        let said = thread.carry_out(order(what, &[2]));
        assert_eq!(said, [format!("Nothing was typed: {changed}")]);
    }

    #[test]
    fn the_text_of_a_paste_is_not_kept_for_longer_than_it_is_needed() {
        let clips = vec![text("ours"), template("<{=clipboard}>")];
        let thread = Thread::new(clips);
        thread.carry_out(order(PASTE, &[1]));
        thread.requests.forget();
        let said = thread.carry_out(order(PASTE, &[2]));
        assert!(said[0].contains("could not be read"), "{said:?}");
        // It goes with the next copy, too.
        thread.carry_out(order(PASTE, &[1]));
        thread.copy("theirs");
        thread.requests.read();
        assert_eq!(thread.saved.recv_timeout(PATIENCE).as_deref(), Ok("theirs"));
        // Ours again, without a word to the thread.
        thread.fake.write(&text("ours").formats).unwrap();
        let said = thread.carry_out(order(PASTE, &[2]));
        assert!(said[0].contains("could not be read"), "{said:?}");
        // The answers go with the last clip.
        let line = Line::new(vec![ClipId(1)], vec![("Name".into(), "Ada".into())], {
            Arc::new(AtomicBool::new(false))
        });
        let line = Arc::new(Mutex::new(line));
        thread.carry_out(order(What::Next(line.clone()), &[]));
        assert!(lock(&line).answers.is_empty());
    }

    /// One that goes after a paste.
    fn marked(clip: Stored) -> Stored {
        let (id, hash) = (ClipId(0), [0; 32]);
        let wipe = Some(Wipe { id, hash });
        Stored { wipe, ..clip }
    }

    const STAYS: &str = "The clip stays in the history until Hoardling has pasted it.";

    #[test]
    fn a_marked_clip_goes_once_it_was_pasted_or_typed() {
        let clips = vec![marked(text("one")), text("two"), marked(text("three"))];
        let thread = Thread::new(clips);
        let ways = [
            (PASTE, vec![1, 2, 3], vec![1, 3]),
            (What::Joined, vec![3, 1], vec![3, 1]),
            (line(&[2, 1], &[]).0, vec![], vec![]),
            (What::Type { agreed: true }, vec![1], vec![1]),
        ];
        for (what, clips, gone) in ways {
            thread.carry_out(order(what, &clips));
            for id in gone {
                assert_eq!(thread.wiped.recv_timeout(PATIENCE), Ok(ClipId(id)));
            }
        }
        thread.requests.stop(false);
        assert!(thread.wiped.recv_timeout(PATIENCE).is_err());
    }

    #[test]
    fn a_marked_clip_that_was_not_pasted_stays_and_that_is_said() {
        let clips = vec![marked(text("one")), marked(files("file:///home/a.txt"))];
        let thread = Thread::new(clips);
        let copied = format!("Copied. {STAYS}");
        assert_eq!(thread.carry_out(order(What::Copy, &[1])), [copied]);
        // Nobody knows which of them was left out.
        let said = thread.carry_out(order(What::Joined, &[1, 2]));
        assert!(said[0].ends_with(STAYS), "{said:?}");
        thread.fake.block(Blocked::NoTarget);
        thread.begin(order(PASTE, &[1]));
        let stays = loop {
            let done = thread.done.recv_timeout(PATIENCE).expect("an answer");
            if let Done::Pasted(Pasted::OnlyCopied(_), chosen) = done {
                break chosen.stays;
            }
        };
        assert!(stays);
        thread.requests.stop(false);
        assert!(thread.wiped.recv_timeout(PATIENCE).is_err());
    }
}
