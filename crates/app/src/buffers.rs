//! Copy to and paste from three buffers beside the system clipboard. The
//! contents are kept by the store, on disk.

use hoardling_core::Format;
use hoardling_sys::keystroke::Copied;
use hoardling_sys::{Blocked, Error, Pasted};
use std::time::{Duration, Instant};

/// How long a change from the same program still belongs to a buffer copy.
pub const LATE: Duration = Duration::from_secs(1);
const TRIES: u32 = 10;
const TAKE_TRIES: u32 = 5;
const RETRY_AFTER: Duration = Duration::from_millis(50);
// The number rests for two looks, 100 ms, or we stop at half a second.
const QUIET_LOOKS: u32 = 2;
const LOOKS: u32 = 10;

const NO_BUFFER: &str = "There is no such buffer. Use buffer 1, 2 or 3.";
const NO_TARGET: &str = "There is no window to work in. Click into one and press the keys again.";
const NEEDS_PERMISSION: &str = "Hoardling may not send keys yet. Allow it in the system settings.";
const ELEVATED: &str =
    "That window runs as administrator, so Hoardling cannot send keys to it. Nothing was changed.";
const NOT_IN_FRONT: &str = "That window is not in front any more, so nothing was done. Try again.";
const BUSY: &str = "Another program is using the clipboard, so nothing was done. Try again.";
const CANNOT_KEEP: &str = "What is on the clipboard is private or could not be put back exactly, so nothing was copied. Copy something else first.";
const NOTHING: &str = "Nothing was copied. Select something and try again.";
const UNREADABLE: &str = "The selection could not be read, so the buffer was not changed.";
const INTERRUPTED: &str = "Something else changed the clipboard at the same time, so it was left as it is and the buffer was not changed.";
const FILLED: &str = "The selection is in the buffer. Something else changed the clipboard at the same time, so it was left as it is.";
const OWN_WINDOW: &str =
    "A Hoardling window is in front. Click into the window to copy from and try again.";
const TOO_BIG: &str =
    "The selection is larger than a buffer may be, so the buffer was not changed.";
const PRIVATE: &str = "This copy is private or your rules leave it out. Buffers are saved to disk, so it was not put into one.";
const NOT_SAVED: &str = "The buffer could not be saved, so it was not changed.";
const NOT_LOADED: &str = "The buffer could not be read, so nothing was pasted.";
const NOT_PUT_BACK: &str = "Your clipboard could not be put back yet. Hoardling still has it. If it does not come back by itself, close the program that is using the clipboard and press a buffer key again.";
const NOT_PUT_BACK_UNCHANGED: &str = "The buffer was not changed, and your clipboard could not be put back yet. Hoardling still has it. If it does not come back by itself, press a buffer key again.";
const LOST_AT_QUIT: &str = "Your clipboard could not be put back before Hoardling closed.";
const LATE_ANSWER: &str = "The app answered late or copied again. That is in the buffer now and the clipboard is as it was.";
const NOT_PASTED: &str = "The buffer is on the clipboard but was not pasted. Paste it yourself.";
const PASTE_BROKEN: &str =
    "The buffer could not be put on the clipboard, and what was there may be gone. Try again.";

pub struct Taken {
    pub content: Content,
    /// The program that owns the clipboard, named also when the content is not
    /// given.
    pub program: Option<String>,
}

pub enum Content {
    Formats(Vec<Format>),
    /// The history would not take it either: marked private, or left out by a rule.
    Private,
    /// Empty, or nothing in it that can be read.
    Nothing,
    /// Part of it is over the limit for reading.
    TooLarge,
}

/// Where the person was when they pressed the keys for a buffer copy.
pub enum Front<T> {
    Window(T),
    Hoardling,
    Nowhere,
}

/// Where the contents are: `set_buffer` and `buffer` of the store.
pub trait Slots {
    /// Slots are 1 to 3. No formats at all empties one.
    fn set_buffer(&mut self, slot: u8, formats: &[Format]) -> Result<(), Refused>;
    fn buffer(&self, slot: u8) -> Result<Vec<Format>, Refused>;
}

/// Why the store did not do it.
pub enum Refused {
    TooLarge,
    Failed,
}

/// What the buffers need from the system. All calls come from one thread.
///
/// `Error::Busy` from a write means that nothing was touched. A write that fails
/// later must give another error.
pub trait System {
    /// Everything that is on the clipboard, marks included.
    type Kept;
    /// The window of one key press.
    type Target;

    /// The system's count of clipboard changes, or 0 if it cannot be asked.
    fn number(&self) -> i64;
    /// Whether the clipboard still holds the copy it held at that number. The
    /// number can rise without a new copy, when promised data is delivered.
    fn same(&self, number: i64) -> bool;
    /// Whether Hoardling wrote what is on the clipboard now.
    fn holds_own_copy(&self) -> bool;
    fn now(&self) -> Instant;
    /// `None` if it has a foreign private mark or not all of it can be put back.
    fn keep(&self) -> Result<Option<Self::Kept>, Error>;
    /// Gives the number that the write left behind, as `write` does. After an error
    /// other than `Busy` the content can still arrive later.
    fn put_back(&self, kept: &Self::Kept) -> Result<i64, Error>;
    fn take(&self) -> Result<Taken, Error>;
    fn write(&self, formats: &[Format]) -> Result<i64, Error>;
    fn program(&self, target: &Self::Target) -> Option<String>;
    fn copy(&self, target: &Self::Target) -> Result<Copied, Error>;
    fn bring_forward(&self, target: &Self::Target) -> Result<(), Blocked>;
    fn paste(&self, target: &Self::Target) -> Result<Pasted, Error>;
    fn pause(&self, time: Duration);
}

/// What the recording does with a clipboard change.
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Record,
    Skip,
    /// Skip it, and show the sentence.
    Late(&'static str),
}

/// A copy whose app may still write: it answers late, or writes twice.
struct Waiting<K> {
    slot: u8,
    kept: K,
    program: String,
    /// The clipboard as we left it.
    number: i64,
    until: Instant,
    /// How many more changes are taken for this program's.
    left: u32,
    /// Whether the buffer already has a version of the copy.
    answered: bool,
}

pub struct Buffers<K> {
    /// The clipboard number that a buffer copy or paste left behind.
    ours: Option<i64>,
    /// What could not be put back, and the number at which it still may be.
    owed: Option<(i64, K)>,
    waiting: Option<Waiting<K>>,
}

impl<K> Default for Buffers<K> {
    fn default() -> Self {
        Buffers {
            ours: None,
            owed: None,
            waiting: None,
        }
    }
}

impl<K> Buffers<K> {
    /// Copies the selection into buffer 1, 2 or 3 and puts the clipboard back.
    /// Both sides of the result are sentences for the person.
    pub fn copy<S: System<Kept = K>>(
        &mut self,
        system: &S,
        slots: &mut impl Slots,
        slot: u8,
        front: Front<S::Target>,
    ) -> Result<Option<&'static str>, &'static str> {
        need_slot(slot)?;
        let notice = self.settle(system, slots)?;
        let target = match front {
            Front::Window(target) => target,
            Front::Hoardling => return Err(OWN_WINDOW),
            Front::Nowhere => return Err(NO_TARGET),
        };
        // An answer that could not be read is not the person's clipboard.
        if self
            .waiting
            .as_ref()
            .is_some_and(|w| !system.same(w.number))
            && !self.ours.is_some_and(|n| system.same(n))
        {
            return Err(BUSY);
        }
        let kept = match system.keep() {
            Ok(Some(kept)) => kept,
            Err(Error::Busy) => return Err(BUSY),
            _ => return Err(CANNOT_KEEP),
        };
        let before = system.number();
        let program = system.program(&target);
        match system.copy(&target) {
            Ok(Copied::NotSent(why)) => return Err(blocked(why)),
            Ok(Copied::Nothing) | Err(_) if system.same(before) => {
                self.watch(system, slot, kept, program, before, false);
                return Err(NOTHING);
            }
            // The clipboard changed, even if the system calls that nothing:
            // a private copy is one it cannot read.
            _ => {}
        }
        rest(system);
        let taken = take(system);
        // After the read: on Windows, promised data can raise it on delivery.
        let seen = system.number();
        let stored = match taken {
            Ok(taken) => {
                if program.is_some() && taken.program != program {
                    // It may be the newest thing the person has: leave it there,
                    // also when an older answer is still due.
                    self.waiting = None;
                    return Err(INTERRUPTED);
                }
                store(slots, slot, taken.content)
            }
            Err(_) => Err(UNREADABLE),
        };
        self.give_back(system, slot, program, kept, seen, stored)?;
        Ok(notice)
    }

    /// Pastes what buffer 1, 2 or 3 holds. Afterwards the clipboard holds it too.
    pub fn paste<S: System<Kept = K>>(
        &mut self,
        system: &S,
        slots: &mut impl Slots,
        slot: u8,
        target: Option<S::Target>,
    ) -> Result<Option<&'static str>, &'static str> {
        need_slot(slot)?;
        let notice = self.settle(system, slots)?;
        let formats = slots.buffer(slot).map_err(|_| NOT_LOADED)?;
        if formats.is_empty() {
            return Err([
                "Buffer 1 is empty. Use Copy to buffer 1 first.",
                "Buffer 2 is empty. Use Copy to buffer 2 first.",
                "Buffer 3 is empty. Use Copy to buffer 3 first.",
            ][usize::from(slot - 1)]);
        }
        let target = target.ok_or(NO_TARGET)?;
        system.bring_forward(&target).map_err(blocked)?;
        match system.write(&formats) {
            Ok(number) => self.ours = Some(number),
            Err(Error::Busy) => return Err(BUSY),
            Err(_) => {
                // Half a buffer is not to be recorded.
                self.ours = Some(system.number());
                return Err(PASTE_BROKEN);
            }
        }
        // A late answer must now give the buffer back, not what was there before.
        if let Some(waiting) = &mut self.waiting {
            match (system.keep(), self.ours) {
                (Ok(Some(kept)), Some(number)) => (waiting.kept, waiting.number) = (kept, number),
                _ => self.waiting = None,
            }
        }
        match system.paste(&target) {
            Ok(Pasted::Sent) => Ok(notice),
            _ => Err(NOT_PASTED),
        }
    }

    /// Ask this for every clipboard change before the recording reads it.
    pub fn changed<S: System<Kept = K>>(&mut self, system: &S, slots: &mut impl Slots) -> Change {
        self.expire(system.now());
        if self.ours.is_some_and(|n| n != 0 && system.same(n)) {
            return Change::Skip;
        }
        self.owed.take_if(|(number, _)| !system.same(*number));
        if self.waiting.as_ref().is_none_or(|w| system.same(w.number)) {
            return Change::Record;
        }
        rest(system);
        // Unread, the wait goes on.
        let Ok(taken) = take(system) else {
            return Change::Record;
        };
        let seen = system.number();
        let Some(mut waiting) = self
            .waiting
            .take_if(|w| taken.program.as_deref() == Some(&w.program))
        else {
            // Another program's copy is the newest: nothing older goes over it.
            self.waiting = None;
            return Change::Record;
        };
        // An app that writes the same thing twice is nothing to tell.
        let repeated = waiting.answered
            && matches!(&taken.content, Content::Formats(new)
                if slots.buffer(waiting.slot).is_ok_and(|old| old == *new));
        let stored = store(slots, waiting.slot, taken.content);
        waiting.left -= 1;
        let given = self.restore(system, waiting.kept, seen);
        let result = match given {
            Ok((kept, number)) => {
                if waiting.left > 0 {
                    self.waiting = Some(Waiting {
                        kept,
                        number,
                        until: system.now() + LATE,
                        answered: true,
                        ..waiting
                    });
                }
                stored
            }
            Err(why) => Err(not_put_back(why, stored)),
        };
        match result {
            Ok(()) if repeated => Change::Skip,
            Ok(()) => Change::Late(LATE_ANSWER),
            Err(sentence) => Change::Late(sentence),
        }
    }

    /// Call before Hoardling ends, to give back what is still due.
    pub fn quit<S: System<Kept = K>>(
        &mut self,
        system: &S,
        slots: &mut impl Slots,
    ) -> Result<(), &'static str> {
        let given_back = self.settle(system, slots).map(drop);
        given_back.map_err(|why| {
            if why == NOT_PUT_BACK {
                LOST_AT_QUIT
            } else {
                why
            }
        })
    }

    /// When to call `expire`, so that old clipboard content is not held on to.
    pub fn deadline(&self) -> Option<Instant> {
        self.waiting.as_ref().map(|w| w.until)
    }

    pub fn expire(&mut self, now: Instant) {
        self.waiting.take_if(|w| now >= w.until);
    }

    /// What every buffer key does first: an answer that is already there, then
    /// what is still owed to the clipboard.
    fn settle<S: System<Kept = K>>(
        &mut self,
        system: &S,
        slots: &mut impl Slots,
    ) -> Result<Option<&'static str>, &'static str> {
        let notice = match self.changed(system, slots) {
            Change::Late(sentence) => Some(sentence),
            _ => None,
        };
        if let Some((number, kept)) = self.owed.take()
            && system.same(number)
        {
            self.restore(system, kept, number)?;
        }
        Ok(notice)
    }

    /// Puts the clipboard back after a copy and watches for the app's next write.
    fn give_back<S: System<Kept = K>>(
        &mut self,
        system: &S,
        slot: u8,
        program: Option<String>,
        kept: K,
        seen: i64,
        stored: Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        match self.restore(system, kept, seen) {
            Ok((kept, number)) => {
                self.watch(system, slot, kept, program, number, true);
                stored
            }
            Err(why) => Err(not_put_back(why, stored)),
        }
    }

    fn watch<S: System<Kept = K>>(
        &mut self,
        system: &S,
        slot: u8,
        kept: K,
        program: Option<String>,
        number: i64,
        answered: bool,
    ) {
        let Some(program) = program else { return };
        // A wait that is still open has an answer of its own to come.
        let open = self.waiting.as_ref();
        let open = open.filter(|w| !w.answered && w.program == program);
        let left = 1 + open.map_or(0, |w| w.left);
        self.waiting = Some(Waiting {
            slot,
            kept,
            program,
            number,
            until: system.now() + LATE,
            left,
            answered,
        });
    }

    /// Puts `kept` back, unless there is another copy than at `seen`. Gives it
    /// back with the number of the write.
    fn restore<S: System<Kept = K>>(
        &mut self,
        system: &S,
        kept: K,
        mut seen: i64,
    ) -> Result<(K, i64), &'static str> {
        for _ in 0..TRIES {
            if !system.same(seen) {
                // It can be an earlier try that has come through after all.
                let number = system.number();
                if !system.holds_own_copy() {
                    return Err(INTERRUPTED);
                }
                self.ours = Some(number);
                return Ok((kept, number));
            }
            match system.put_back(&kept) {
                Ok(number) => {
                    self.ours = Some(number);
                    return Ok((kept, number));
                }
                Err(Error::Busy) => {}
                // A write that failed half way has changed the clipboard itself.
                Err(_) => seen = system.number(),
            }
            system.pause(RETRY_AFTER);
        }
        // What is there now is not to be recorded either.
        self.ours = Some(seen);
        self.owed = Some((seen, kept));
        Err(NOT_PUT_BACK)
    }
}

fn need_slot(slot: u8) -> Result<(), &'static str> {
    (1..=3).contains(&slot).then_some(()).ok_or(NO_BUFFER)
}

/// Waits until the app has stopped writing.
fn rest(system: &impl System) {
    let (mut last, mut quiet) = (system.number(), 0);
    for _ in 0..LOOKS {
        system.pause(RETRY_AFTER);
        let number = system.number();
        quiet = if number == last { quiet + 1 } else { 0 };
        if quiet == QUIET_LOOKS {
            break;
        }
        last = number;
    }
}

fn take(system: &impl System) -> Result<Taken, Error> {
    for _ in 1..TAKE_TRIES {
        match system.take() {
            Err(Error::Busy) => system.pause(RETRY_AFTER),
            other => return other,
        }
    }
    system.take()
}

fn store(slots: &mut impl Slots, slot: u8, content: Content) -> Result<(), &'static str> {
    let formats = match content {
        // Setting no formats would empty the buffer.
        Content::Formats(formats) if !formats.is_empty() => formats,
        Content::Formats(_) | Content::Nothing => return Err(UNREADABLE),
        Content::Private => return Err(PRIVATE),
        Content::TooLarge => return Err(TOO_BIG),
    };
    slots.set_buffer(slot, &formats).map_err(|e| match e {
        Refused::TooLarge => TOO_BIG,
        Refused::Failed => NOT_SAVED,
    })
}

/// Says also what became of the buffer.
fn not_put_back(why: &'static str, stored: Result<(), &'static str>) -> &'static str {
    match (why, stored) {
        (NOT_PUT_BACK, Err(_)) => NOT_PUT_BACK_UNCHANGED,
        (INTERRUPTED, Ok(())) => FILLED,
        _ => why,
    }
}

fn blocked(why: Blocked) -> &'static str {
    match why {
        Blocked::NeedsPermission => NEEDS_PERMISSION,
        Blocked::ElevatedTarget => ELEVATED,
        Blocked::NoTarget => NO_TARGET,
        Blocked::NotInFront => NOT_IN_FRONT,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    const MS: Duration = Duration::from_millis(1);

    #[derive(Clone, PartialEq, Debug)]
    struct Clipboard {
        formats: Vec<Format>,
        program: Option<String>,
    }

    fn clip(text: &str, program: &str) -> Clipboard {
        Clipboard {
            formats: vec![Format {
                name: "text/plain".into(),
                data: text.as_bytes().to_vec(),
            }],
            program: Some(program.into()),
        }
    }

    fn ours(clipboard: Clipboard) -> Clipboard {
        Clipboard {
            program: Some("hoardling".into()),
            ..clipboard
        }
    }

    /// What the app does when it gets the copy keys.
    enum Answer {
        Copies(Clipboard),
        /// Nothing now; the app writes this after that long.
        Slowly(Duration, Clipboard),
        /// Writes the first at once and the second after that long.
        Twice(Clipboard, Duration, Clipboard),
        /// Copies, but `copy_with` cannot read it and says nothing came.
        Unreadable(Clipboard),
        /// The same for a copy that is marked private.
        Private(Clipboard),
        NotSent(Blocked),
    }

    struct Fake {
        clipboard: RefCell<Clipboard>,
        number: Cell<i64>,
        /// The number at which the present content arrived.
        copied_at: Cell<i64>,
        clock: Cell<Instant>,
        /// Writes that are still to come.
        later: RefCell<Vec<(Instant, Clipboard)>>,
        answers: RefCell<VecDeque<Answer>>,
        /// How long `copy` itself takes.
        copy_takes: Cell<Duration>,
        /// How many of the next put backs or writes find the clipboard busy.
        busy: Cell<u32>,
        /// How many of them empty the clipboard and then fail.
        half: Cell<u32>,
        /// The next put back fails after 3 seconds and arrives after this long.
        late: Cell<Option<Duration>>,
        take_busy: Cell<u32>,
        /// Promised data is delivered: the number rises without a new copy.
        promised: Cell<bool>,
        keep_fails: Cell<bool>,
        unkeepable: Cell<bool>,
        /// Another program's copy that arrives right after the answer.
        interrupt: RefCell<Option<Clipboard>>,
        front: Cell<Result<(), Blocked>>,
        keys: Cell<u32>,
        pasted: RefCell<Vec<Vec<Format>>>,
        writes: Cell<u32>,
        private: Cell<bool>,
    }

    /// The store, with its limit on one clip.
    #[derive(Default)]
    struct Disk {
        buffers: [Vec<Format>; 3],
        broken: bool,
    }

    const MAX: usize = 1000;

    impl Slots for Disk {
        fn set_buffer(&mut self, slot: u8, formats: &[Format]) -> Result<(), Refused> {
            if self.broken {
                return Err(Refused::Failed);
            }
            if formats.iter().map(|f| f.data.len()).sum::<usize>() > MAX {
                return Err(Refused::TooLarge);
            }
            self.buffers[usize::from(slot - 1)] = formats.to_vec();
            Ok(())
        }

        fn buffer(&self, slot: u8) -> Result<Vec<Format>, Refused> {
            Ok(self.buffers[usize::from(slot - 1)].clone())
        }
    }

    impl Fake {
        fn new(on_clipboard: &str) -> Fake {
            Fake {
                clipboard: RefCell::new(clip(on_clipboard, "editor")),
                number: Cell::new(1),
                copied_at: Cell::new(1),
                clock: Cell::new(Instant::now()),
                later: RefCell::default(),
                answers: RefCell::default(),
                copy_takes: Cell::default(),
                busy: Cell::new(0),
                half: Cell::new(0),
                late: Cell::new(None),
                take_busy: Cell::new(0),
                promised: Cell::new(false),
                keep_fails: Cell::new(false),
                unkeepable: Cell::new(false),
                interrupt: RefCell::new(None),
                front: Cell::new(Ok(())),
                keys: Cell::new(0),
                pasted: RefCell::default(),
                writes: Cell::new(0),
                private: Cell::new(false),
            }
        }

        fn selects(self, text: &str) -> Fake {
            self.answer(Answer::Copies(clip(text, "word")));
            self
        }

        fn answer(&self, answer: Answer) {
            self.answers.borrow_mut().push_back(answer);
        }

        fn replace(&self, with: Clipboard) {
            *self.clipboard.borrow_mut() = with;
            self.number.set(self.number.get() + 1);
            self.copied_at.set(self.number.get());
        }

        fn after(&self, time: Duration, write: Clipboard) {
            let at = self.clock.get() + time;
            self.later.borrow_mut().push((at, write));
        }

        fn wait(&self, time: Duration) {
            self.clock.set(self.clock.get() + time);
            loop {
                let mut later = self.later.borrow_mut();
                let Some(due) = later.iter().position(|(at, _)| *at <= self.clock.get()) else {
                    break;
                };
                let (_, write) = later.remove(due);
                drop(later);
                self.replace(write);
            }
        }

        fn text(&self) -> String {
            let formats = &self.clipboard.borrow().formats;
            formats
                .first()
                .map(|f| String::from_utf8_lossy(&f.data).into_owned())
                .unwrap_or_default()
        }

        fn written(&self, with: Clipboard) -> Result<i64, Error> {
            if self.busy.get() > 0 {
                self.busy.set(self.busy.get() - 1);
                return Err(Error::Busy);
            }
            if self.half.get() > 0 {
                self.half.set(self.half.get() - 1);
                self.replace(Clipboard {
                    formats: Vec::new(),
                    program: None,
                });
                return Err(Error::Os("half".into()));
            }
            self.writes.set(self.writes.get() + 1);
            self.replace(ours(with));
            Ok(self.number.get())
        }
    }

    impl System for Fake {
        type Kept = Clipboard;
        type Target = u32;

        fn number(&self) -> i64 {
            let number = self.number.get();
            if self.promised.get() {
                // Somebody asks for promised data right after.
                self.number.set(number + 1);
            }
            number
        }

        fn same(&self, number: i64) -> bool {
            number >= self.copied_at.get()
        }

        fn holds_own_copy(&self) -> bool {
            self.clipboard.borrow().program.as_deref() == Some("hoardling")
        }

        fn now(&self) -> Instant {
            self.clock.get()
        }

        fn keep(&self) -> Result<Option<Clipboard>, Error> {
            if self.keep_fails.get() {
                return Err(Error::Busy);
            }
            Ok((!self.unkeepable.get()).then(|| self.clipboard.borrow().clone()))
        }

        fn put_back(&self, kept: &Clipboard) -> Result<i64, Error> {
            if let Some(after) = self.late.take() {
                self.after(after, ours(kept.clone()));
                self.busy.set(TRIES);
                self.wait(Duration::from_secs(3));
                return Err(Error::Os("late".into()));
            }
            self.written(kept.clone())
        }

        fn take(&self) -> Result<Taken, Error> {
            if self.take_busy.get() > 0 {
                self.take_busy.set(self.take_busy.get() - 1);
                return Err(Error::Busy);
            }
            let clipboard = self.clipboard.borrow().clone();
            let content = if self.private.get() {
                Content::Private
            } else if clipboard.formats.is_empty() {
                Content::Nothing
            } else {
                Content::Formats(clipboard.formats)
            };
            Ok(Taken {
                content,
                program: clipboard.program,
            })
        }

        fn write(&self, formats: &[Format]) -> Result<i64, Error> {
            self.written(Clipboard {
                formats: formats.to_vec(),
                program: None,
            })
        }

        fn program(&self, _: &u32) -> Option<String> {
            Some("word".into())
        }

        fn copy(&self, _: &u32) -> Result<Copied, Error> {
            self.keys.set(self.keys.get() + 1);
            self.wait(self.copy_takes.get());
            let answer = self.answers.borrow_mut().pop_front();
            Ok(match answer {
                Some(Answer::Copies(new)) => {
                    self.replace(new);
                    if let Some(other) = self.interrupt.borrow_mut().take() {
                        self.replace(other);
                    }
                    Copied::Changed
                }
                Some(Answer::Twice(first, gap, second)) => {
                    self.replace(first);
                    self.after(gap, second);
                    Copied::Changed
                }
                Some(Answer::Slowly(after, new)) => {
                    self.after(after, new);
                    Copied::Nothing
                }
                Some(Answer::NotSent(why)) => Copied::NotSent(why),
                Some(Answer::Private(new)) => {
                    self.private.set(true);
                    self.replace(new);
                    Copied::Nothing
                }
                Some(Answer::Unreadable(new)) => {
                    self.replace(new);
                    Copied::Nothing
                }
                None => Copied::Nothing,
            })
        }

        fn bring_forward(&self, _: &u32) -> Result<(), Blocked> {
            self.front.get()
        }

        fn paste(&self, _: &u32) -> Result<Pasted, Error> {
            let formats = self.clipboard.borrow().formats.clone();
            self.pasted.borrow_mut().push(formats);
            Ok(Pasted::Sent)
        }

        fn pause(&self, time: Duration) {
            self.wait(time);
        }
    }

    fn copy(
        buffers: &mut Buffers<Clipboard>,
        fake: &Fake,
        disk: &mut Disk,
        slot: u8,
    ) -> Result<Option<&'static str>, &'static str> {
        buffers.copy(fake, disk, slot, Front::Window(7))
    }

    fn paste(
        buffers: &mut Buffers<Clipboard>,
        fake: &Fake,
        disk: &mut Disk,
        slot: u8,
    ) -> Result<Option<&'static str>, &'static str> {
        buffers.paste(fake, disk, slot, Some(7))
    }

    fn pasted_text(fake: &Fake) -> String {
        String::from_utf8(fake.pasted.borrow().last().unwrap()[0].data.clone()).unwrap()
    }

    #[test]
    fn copy_fills_the_buffer_and_puts_the_clipboard_back() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        let mut buffers = Buffers::default();
        copy(&mut buffers, &fake, &mut disk, 2).unwrap();
        assert_eq!(fake.text(), "old");
        paste(&mut buffers, &fake, &mut disk, 2).unwrap();
        assert_eq!(pasted_text(&fake), "picked");
        assert_eq!(fake.text(), "picked");
    }

    #[test]
    fn buffer_copy_leaves_no_clip() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        let mut buffers = Buffers::default();
        copy(&mut buffers, &fake, &mut disk, 1).unwrap();
        // The events of both writes are looked at after the copy.
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Skip);
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Skip);
        fake.wait(LATE + MS);
        fake.replace(clip("typed later", "word"));
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Record);
    }

    #[test]
    fn empty_buffer_says_so() {
        let mut disk = Disk::default();
        let fake = Fake::new("old");
        let mut buffers = Buffers::default();
        let said = paste(&mut buffers, &fake, &mut disk, 3).unwrap_err();
        assert_eq!(said, "Buffer 3 is empty. Use Copy to buffer 3 first.");
        assert_eq!((fake.writes.get(), fake.pasted.borrow().len()), (0, 0));
        assert_eq!(paste(&mut buffers, &fake, &mut disk, 0), Err(NO_BUFFER));
        assert_eq!(paste(&mut buffers, &fake, &mut disk, 4), Err(NO_BUFFER));
    }

    #[test]
    fn nothing_selected_leaves_the_clipboard_alone() {
        let mut disk = Disk::default();
        let fake = Fake::new("old");
        let mut buffers = Buffers::default();
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(NOTHING));
        assert_eq!((fake.text(), fake.writes.get()), ("old".into(), 0));
        assert!(paste(&mut buffers, &fake, &mut disk, 1).is_err());
    }

    #[test]
    fn copy_that_only_the_buffers_can_read_still_gives_the_clipboard_back() {
        let fake = Fake::new("old");
        fake.answer(Answer::Unreadable(clip("secret", "word")));
        let mut buffers = Buffers::default();
        let mut disk = Disk::default();
        copy(&mut buffers, &fake, &mut disk, 1).unwrap();
        assert_eq!(fake.text(), "old");
        paste(&mut buffers, &fake, &mut disk, 1).unwrap();
        assert_eq!(pasted_text(&fake), "secret");
    }

    #[test]
    fn keys_that_cannot_be_sent_change_nothing() {
        let mut disk = Disk::default();
        let fake = Fake::new("old");
        fake.answer(Answer::NotSent(Blocked::ElevatedTarget));
        let mut buffers = Buffers::default();
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(ELEVATED));
        assert_eq!(fake.writes.get(), 0);
        let said = buffers.copy(&fake, &mut disk, 1, Front::Nowhere);
        assert_eq!(said, Err(NO_TARGET));
        let said = buffers.copy(&fake, &mut disk, 1, Front::Hoardling);
        assert_eq!(said, Err(OWN_WINDOW));
        assert_eq!(fake.keys.get(), 1);
    }

    #[test]
    fn late_answer_goes_to_the_buffer_and_the_old_content_returns() {
        let mut disk = Disk::default();
        let fake = Fake::new("old");
        // The window counts from the end of the copy, however long that took.
        fake.copy_takes.set(LATE);
        fake.answer(Answer::Slowly(900 * MS, clip("slow", "word")));
        let mut buffers = Buffers::default();
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(NOTHING));
        fake.wait(900 * MS);
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Late(LATE_ANSWER));
        assert_eq!(fake.text(), "old");
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Skip);
        assert_eq!(disk.buffers[0][0].data, b"slow");
    }

    #[test]
    fn copy_after_the_wait_or_from_elsewhere_is_an_ordinary_copy() {
        let mut disk = Disk::default();
        for (program, after) in [("word", LATE + MS), ("browser", MS)] {
            let fake = Fake::new("old");
            let mut buffers = Buffers::default();
            assert!(copy(&mut buffers, &fake, &mut disk, 1).is_err());
            fake.wait(after);
            fake.replace(clip("mine", program));
            assert_eq!(buffers.changed(&fake, &mut disk), Change::Record);
            assert_eq!(fake.text(), "mine");
        }
    }

    #[test]
    fn the_wait_is_over_at_its_deadline() {
        let mut disk = Disk::default();
        let fake = Fake::new("old");
        let mut buffers = Buffers::default();
        assert!(copy(&mut buffers, &fake, &mut disk, 1).is_err());
        assert_eq!(buffers.deadline(), Some(fake.now() + LATE));
        // A timer that fires exactly on time.
        buffers.expire(fake.now() + LATE);
        assert!(buffers.waiting.is_none());
    }

    #[test]
    fn a_key_takes_the_late_answer_that_is_already_there() {
        let mut disk = Disk::default();
        let fake = Fake::new("old");
        let mut buffers = Buffers::default();
        assert!(copy(&mut buffers, &fake, &mut disk, 1).is_err());
        // Its event is still queued behind the job of the next key.
        fake.replace(clip("slow", "word"));
        fake.answer(Answer::Copies(clip("next", "word")));
        assert_eq!(
            copy(&mut buffers, &fake, &mut disk, 2),
            Ok(Some(LATE_ANSWER))
        );
        assert_eq!(fake.text(), "old");
        assert_eq!(disk.buffers[0][0].data, b"slow");
        assert_eq!(disk.buffers[1][0].data, b"next");
    }

    #[test]
    fn a_key_that_fails_does_not_drop_the_wait() {
        let mut disk = Disk::default();
        let fake = Fake::new("old");
        let mut buffers = Buffers::default();
        assert!(copy(&mut buffers, &fake, &mut disk, 1).is_err());
        assert!(paste(&mut buffers, &fake, &mut disk, 3).is_err());
        fake.keep_fails.set(true);
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 2), Err(BUSY));
        fake.replace(clip("slow", "word"));
        fake.take_busy.set(TAKE_TRIES - 1);
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Late(LATE_ANSWER));
        assert_eq!(fake.text(), "old");
    }

    #[test]
    fn a_second_press_gets_the_clipboard_back_after_both_answers() {
        for second in [
            Answer::Copies(clip("picked", "word")),
            Answer::Private(clip("x", "word")),
        ] {
            let mut disk = Disk::default();
            let fake = Fake::new("old");
            let mut buffers = Buffers::default();
            assert!(copy(&mut buffers, &fake, &mut disk, 1).is_err());
            fake.answer(second);
            let _ = copy(&mut buffers, &fake, &mut disk, 1);
            fake.replace(clip("picked", "word"));
            assert_ne!(buffers.changed(&fake, &mut disk), Change::Record);
            assert_eq!(fake.text(), "old");
        }
    }

    #[test]
    fn two_presses_that_both_bring_nothing_wait_for_two_answers() {
        let mut disk = Disk::default();
        let fake = Fake::new("old");
        let mut buffers = Buffers::default();
        assert!(copy(&mut buffers, &fake, &mut disk, 1).is_err());
        assert!(copy(&mut buffers, &fake, &mut disk, 1).is_err());
        for _ in 0..2 {
            fake.replace(clip("slow", "word"));
            assert_ne!(buffers.changed(&fake, &mut disk), Change::Record);
            assert_eq!(fake.text(), "old");
        }
    }

    #[test]
    fn app_that_writes_twice_while_we_wait_is_read_once_it_rests() {
        let mut disk = Disk::default();
        let fake = Fake::new("old");
        fake.answer(Answer::Twice(
            clip("half", "word"),
            60 * MS,
            clip("whole", "word"),
        ));
        let mut buffers = Buffers::default();
        copy(&mut buffers, &fake, &mut disk, 1).unwrap();
        assert_eq!(fake.text(), "old");
        assert_eq!(disk.buffers[0][0].data, b"whole");
    }

    #[test]
    fn second_write_after_the_put_back_belongs_to_the_same_copy() {
        for (second, said) in [("whole", Change::Late(LATE_ANSWER)), ("half", Change::Skip)] {
            let mut disk = Disk::default();
            let fake = Fake::new("old");
            fake.answer(Answer::Twice(
                clip("half", "word"),
                400 * MS,
                clip(second, "word"),
            ));
            let mut buffers = Buffers::default();
            copy(&mut buffers, &fake, &mut disk, 1).unwrap();
            fake.wait(400 * MS);
            assert_eq!(buffers.changed(&fake, &mut disk), said);
            assert_eq!(fake.text(), "old");
            assert_eq!(disk.buffers[0][0].data, second.as_bytes());
            // Only one more: the next copy is the person's.
            fake.replace(clip("mine", "word"));
            assert_eq!(buffers.changed(&fake, &mut disk), Change::Record);
        }
    }

    #[test]
    fn delivery_of_promised_data_is_not_a_new_copy() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        fake.promised.set(true);
        let mut buffers = Buffers::default();
        copy(&mut buffers, &fake, &mut disk, 1).unwrap();
        assert_eq!(fake.text(), "old");
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Skip);
    }

    #[test]
    fn put_back_that_empties_and_fails_is_tried_again() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        fake.half.set(2);
        copy(&mut Buffers::default(), &fake, &mut disk, 1).unwrap();
        assert_eq!(fake.text(), "old");
    }

    #[test]
    fn put_back_that_comes_late_is_our_own() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        fake.late.set(Some(3200 * MS));
        let mut buffers = Buffers::default();
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Ok(None));
        assert_eq!(fake.text(), "old");
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Skip);
        // The second write of the app is still caught.
        fake.busy.set(0);
        fake.replace(clip("picked again", "word"));
        assert!(matches!(
            buffers.changed(&fake, &mut disk),
            Change::Skip | Change::Late(_)
        ));
        assert_eq!(fake.text(), "old");
    }

    #[test]
    fn put_back_that_comes_after_all_tries_leaves_nothing_due() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked").selects("more");
        fake.late.set(Some(Duration::from_secs(5)));
        let mut buffers = Buffers::default();
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(NOT_PUT_BACK));
        fake.wait(Duration::from_secs(2));
        assert_eq!(fake.text(), "old");
        fake.busy.set(0);
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 2), Ok(None));
        assert_eq!(fake.text(), "old");
    }

    #[test]
    fn paste_says_the_truth_about_a_failed_write() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        let mut buffers = Buffers::default();
        copy(&mut buffers, &fake, &mut disk, 1).unwrap();
        fake.busy.set(1);
        assert_eq!(paste(&mut buffers, &fake, &mut disk, 1), Err(BUSY));
        assert_eq!(fake.text(), "old");
        fake.half.set(1);
        assert_eq!(paste(&mut buffers, &fake, &mut disk, 1), Err(PASTE_BROKEN));
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Skip);
        assert!(fake.pasted.borrow().is_empty());
    }

    #[test]
    fn unnamed_owner_leaves_the_clipboard_alone() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        let mut theirs = clip("theirs", "word");
        theirs.program = None;
        *fake.interrupt.borrow_mut() = Some(theirs);
        let mut buffers = Buffers::default();
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(INTERRUPTED));
        assert_eq!(fake.text(), "theirs");
    }

    #[test]
    fn another_program_copying_in_the_middle_keeps_its_copy() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        *fake.interrupt.borrow_mut() = Some(clip("theirs", "browser"));
        let mut buffers = Buffers::default();
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(INTERRUPTED));
        assert_eq!(fake.text(), "theirs");
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Record);
        assert!(paste(&mut buffers, &fake, &mut disk, 1).is_err());
    }

    #[test]
    fn busy_clipboard_is_tried_again() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        fake.busy.set(TRIES - 1);
        copy(&mut Buffers::default(), &fake, &mut disk, 1).unwrap();
        assert_eq!(fake.text(), "old");
    }

    #[test]
    fn what_cannot_be_put_back_is_told_and_put_back_before_anything_else() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        fake.busy.set(TRIES * 2);
        let mut buffers = Buffers::default();
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(NOT_PUT_BACK));
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Skip);
        // Still busy: nothing else replaces the clipboard.
        assert_eq!(paste(&mut buffers, &fake, &mut disk, 3), Err(NOT_PUT_BACK));
        assert_eq!((fake.writes.get(), fake.text()), (0, "picked".into()));
        paste(&mut buffers, &fake, &mut disk, 1).unwrap();
        assert_eq!(fake.writes.get(), 2);
        assert_eq!(pasted_text(&fake), "picked");
    }

    #[test]
    fn a_new_copy_ends_the_debt() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        fake.busy.set(TRIES);
        let mut buffers = Buffers::default();
        assert!(copy(&mut buffers, &fake, &mut disk, 1).is_err());
        fake.replace(clip("newer", "browser"));
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Record);
        assert!(buffers.owed.is_none());
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 2), Err(NOTHING));
        assert_eq!(fake.text(), "newer");
    }

    #[test]
    fn clipboard_that_cannot_be_kept_is_not_touched() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        let mut buffers = Buffers::default();
        fake.unkeepable.set(true);
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(CANNOT_KEEP));
        fake.unkeepable.set(false);
        fake.keep_fails.set(true);
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(BUSY));
        assert_eq!((fake.keys.get(), fake.writes.get()), (0, 0));
    }

    #[test]
    fn refused_by_the_store_keeps_the_buffer_and_the_clipboard() {
        let fake = Fake::new("old").selects("first");
        let mut buffers = Buffers::default();
        let mut disk = Disk::default();
        copy(&mut buffers, &fake, &mut disk, 1).unwrap();
        fake.answer(Answer::Copies(clip(&"x".repeat(MAX + 1), "word")));
        let said = copy(&mut buffers, &fake, &mut disk, 1);
        assert_eq!((said, fake.text()), (Err(TOO_BIG), "old".into()));
        disk.broken = true;
        fake.answer(Answer::Copies(clip("second", "word")));
        let said = copy(&mut buffers, &fake, &mut disk, 1);
        assert_eq!((said, fake.text()), (Err(NOT_SAVED), "old".into()));
        paste(&mut buffers, &fake, &mut disk, 1).unwrap();
        assert_eq!(pasted_text(&fake), "first");
    }

    #[test]
    fn private_copy_is_not_saved_and_the_clipboard_returns() {
        let fake = Fake::new("old");
        fake.answer(Answer::Private(clip("secret", "word")));
        let mut buffers = Buffers::default();
        let mut disk = Disk::default();
        let said = copy(&mut buffers, &fake, &mut disk, 1);
        assert_eq!((said, fake.text()), (Err(PRIVATE), "old".into()));
        assert!(disk.buffers.iter().all(Vec::is_empty));
    }

    #[test]
    fn two_keys_in_a_row_fill_two_buffers() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("first").selects("second");
        let mut buffers = Buffers::default();
        copy(&mut buffers, &fake, &mut disk, 1).unwrap();
        copy(&mut buffers, &fake, &mut disk, 2).unwrap();
        assert_eq!(fake.text(), "old");
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Skip);
        paste(&mut buffers, &fake, &mut disk, 1).unwrap();
        assert_eq!(pasted_text(&fake), "first");
        paste(&mut buffers, &fake, &mut disk, 2).unwrap();
        assert_eq!(pasted_text(&fake), "second");
    }

    #[test]
    fn paste_into_a_window_that_is_not_in_front_does_nothing() {
        let mut disk = Disk::default();
        let fake = Fake::new("old").selects("picked");
        let mut buffers = Buffers::default();
        copy(&mut buffers, &fake, &mut disk, 1).unwrap();
        fake.front.set(Err(Blocked::NotInFront));
        assert_eq!(paste(&mut buffers, &fake, &mut disk, 1), Err(NOT_IN_FRONT));
        assert_eq!((fake.text(), fake.pasted.borrow().len()), ("old".into(), 0));
    }

    /// A buffer copy that brought nothing, so its answer is still due.
    fn unanswered() -> (Fake, Disk, Buffers<Clipboard>) {
        let (fake, mut disk) = (Fake::new("old"), Disk::default());
        let mut buffers = Buffers::default();
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(NOTHING));
        (fake, disk, buffers)
    }

    #[test]
    fn another_programs_copy_ends_the_wait() {
        let cleared = Clipboard {
            formats: Vec::new(),
            program: Some("keeper".into()),
        };
        for theirs in [clip("theirs", "browser"), cleared] {
            let (fake, mut disk, mut buffers) = unanswered();
            fake.replace(theirs);
            assert_eq!(buffers.changed(&fake, &mut disk), Change::Record);
            fake.replace(clip("slow", "word"));
            assert_eq!(buffers.changed(&fake, &mut disk), Change::Record);
            assert_eq!((fake.text(), fake.writes.get()), ("slow".into(), 0));
        }
    }

    #[test]
    fn another_programs_copy_during_the_next_key_ends_the_wait() {
        let (fake, mut disk, mut buffers) = unanswered();
        fake.answer(Answer::Copies(clip("picked", "word")));
        *fake.interrupt.borrow_mut() = Some(clip("theirs", "browser"));
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 2), Err(INTERRUPTED));
        fake.replace(clip("slow", "word"));
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Record);
        assert_eq!(fake.text(), "slow");
    }

    #[test]
    fn late_answer_after_a_paste_leaves_the_pasted_buffer() {
        let (fake, mut disk, mut buffers) = unanswered();
        disk.buffers[1] = clip("second", "word").formats;
        paste(&mut buffers, &fake, &mut disk, 2).unwrap();
        fake.replace(clip("slow", "word"));
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Late(LATE_ANSWER));
        assert_eq!(fake.text(), "second");
        assert_eq!(disk.buffers[0][0].data, b"slow");
    }

    #[test]
    fn late_second_write_after_a_paste_leaves_the_pasted_buffer() {
        let (fake, mut disk) = (Fake::new("old"), Disk::default());
        fake.answer(Answer::Twice(
            clip("half", "word"),
            600 * MS,
            clip("whole", "word"),
        ));
        disk.buffers[1] = clip("second", "word").formats;
        let mut buffers = Buffers::default();
        copy(&mut buffers, &fake, &mut disk, 1).unwrap();
        paste(&mut buffers, &fake, &mut disk, 2).unwrap();
        fake.wait(600 * MS);
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Late(LATE_ANSWER));
        assert_eq!(fake.text(), "second");
    }

    #[test]
    fn unread_late_answer_is_not_kept_as_the_clipboard() {
        let (fake, mut disk, mut buffers) = unanswered();
        fake.replace(clip("slow", "word"));
        fake.take_busy.set(TAKE_TRIES * 2);
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Record);
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 2), Err(BUSY));
        assert_eq!(fake.keys.get(), 1);
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Late(LATE_ANSWER));
        assert_eq!(fake.text(), "old");
    }

    #[test]
    fn an_answered_wait_does_not_add_to_the_next() {
        let (fake, mut disk) = (Fake::new("old").selects("a").selects("b"), Disk::default());
        let mut buffers = Buffers::default();
        copy(&mut buffers, &fake, &mut disk, 1).unwrap();
        copy(&mut buffers, &fake, &mut disk, 2).unwrap();
        fake.replace(clip("again", "word"));
        assert_ne!(buffers.changed(&fake, &mut disk), Change::Record);
        fake.replace(clip("mine", "word"));
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Record);
    }

    #[test]
    fn a_late_put_back_opens_the_window_again() {
        let (fake, mut disk, mut buffers) = unanswered();
        assert!(copy(&mut buffers, &fake, &mut disk, 1).is_err());
        for after in [900 * MS, 200 * MS] {
            fake.wait(after);
            fake.replace(clip("slow", "word"));
            assert_ne!(buffers.changed(&fake, &mut disk), Change::Record);
            assert_eq!(fake.text(), "old");
        }
    }

    #[test]
    fn a_filled_buffer_is_not_called_unchanged() {
        let (fake, mut disk) = (Fake::new("old").selects("picked"), Disk::default());
        // The first put back is busy, and the other copy lands before the next.
        fake.busy.set(1);
        fake.after(150 * MS, clip("theirs", "browser"));
        let mut buffers = Buffers::default();
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(FILLED));
        assert_eq!(disk.buffers[0][0].data, b"picked");
        assert_eq!(fake.text(), "theirs");

        let (fake, mut disk, mut buffers) = unanswered();
        fake.replace(clip("slow", "word"));
        fake.busy.set(1);
        fake.after(150 * MS, clip("theirs", "browser"));
        assert_eq!(buffers.changed(&fake, &mut disk), Change::Late(FILLED));
    }

    #[test]
    fn quitting_gives_back_what_is_still_due() {
        let (fake, mut disk) = (Fake::new("old").selects("picked"), Disk::default());
        fake.busy.set(TRIES);
        let mut buffers = Buffers::default();
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(NOT_PUT_BACK));
        buffers.quit(&fake, &mut disk).unwrap();
        assert_eq!(fake.text(), "old");

        let (fake, mut disk) = (Fake::new("old").selects("picked"), Disk::default());
        fake.busy.set(TRIES * 2);
        assert_eq!(copy(&mut buffers, &fake, &mut disk, 1), Err(NOT_PUT_BACK));
        assert_eq!(buffers.quit(&fake, &mut disk), Err(LOST_AT_QUIT));

        let (fake, mut disk, mut buffers) = unanswered();
        fake.replace(clip("slow", "word"));
        buffers.quit(&fake, &mut disk).unwrap();
        assert_eq!(fake.text(), "old");
    }
}
