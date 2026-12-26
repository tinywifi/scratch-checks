mod orders;

pub use orders::{Line, Order, Stored, What};

use crate::recording::Recording;
use crate::view::Call;
use crate::worker::{Job, MARK_WAIT};
use hoardling_core::{Format, Source, Wanted};
use hoardling_sys::{Blocked, Clipboard, Error, Pasted, Target, may_be_same_program};
use std::cell::{Cell, RefCell};
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};
use std::{io, thread};

const TRIES: u32 = 5;
const PAUSE: Duration = Duration::from_millis(10);
// The longest wait for a copy that may be unfinished: .NET on Windows promises it first and delivers
// it 1 to 15 ms later, or after about 90 ms if it is a large picture or the first one. A read after
// that still waits until the program answers before it opens the clipboard.
const SETTLE: Duration = Duration::from_millis(50);
// A call that took this long has waited for the other program itself.
const LONG: Duration = Duration::from_secs(1);

// After this long the person has gone on to something else.
const LATEST: Duration = Duration::from_secs(2);

/// When a clip was chosen, and whether that was in our window, which hides for it.
#[derive(Debug, Clone, Copy)]
pub struct Chosen {
    pub at: Instant,
    pub here: bool,
    /// One that goes after a paste is still in the history.
    pub stays: bool,
}

/// The app that a clip was chosen for, and when.
#[derive(Clone)]
pub struct Aim {
    pub target: Option<Target>,
    pub at: Instant,
    /// Our window was in front. Otherwise the app itself was, and it is not brought back there.
    pub here: bool,
    /// `Shared::openings` by then.
    opening: u64,
    /// `Shared::histories` by then.
    history: u64,
}

/// Makes the answer out of what came of a request.
type Then<T> = Box<dyn FnOnce(Result<T, Error>) -> Call + Send>;

enum Request {
    /// With `Shared::pauses` at that time.
    Read(u64),
    Paste(Box<Order>, Aim),
    Forget,
    /// Makes a text of our own and puts it there.
    Write(Box<dyn FnOnce() -> String + Send>),
    Copy(Vec<Format>, Then<()>),
    /// With the most bytes that are of use.
    Text(usize, Then<Option<String>>),
    /// Empties the clipboard if it still holds what it held at this number.
    Clear(i64),
    /// Whether the main thread waits for it.
    Stop(bool),
}

pub enum Done {
    Pasted(Pasted, Chosen),
    /// Nothing was pasted or typed for this reason. With a sentence for the person that says more than
    /// the reason.
    Blocked(Blocked, String, Chosen),
    /// Not everything went as it should, for another reason. With a sentence for the person.
    Failed(String, Chosen),
    /// All went well, and this is worth a word.
    Remark(String),
    /// What came of `Requests::write`.
    Written(Result<(), Error>),
    NotRead(Error),
    /// Something new is on the clipboard, with its number. It can be ours, or a copy that is not
    /// recorded.
    Filled(i64),
    /// What was to go from the clipboard is still there.
    NotCleared(Error),
    /// The copy that `Requests::skip_next` was for has come.
    Skipped,
    /// A copy went to the worker, or had gone there before.
    Copied {
        change: i64,
        /// The lists whose rules did nothing for it, for want of a permission.
        not_working: Vec<&'static str>,
    },
    /// A change was looked at, and no copy came out of it.
    NoCopy {
        /// Its number, from before the read.
        change: i64,
        /// It is what we wrote ourselves.
        own: bool,
        /// What to say if a rule kept the copy from being read.
        rule: Option<String>,
    },
    /// What `copy` and `text` came to.
    Then(Call),
}

/// The thread that reads and writes the system clipboard. It is apart from the history, so that
/// a copy made during a long import is not lost, and a program that is slow to hand over its
/// copy does not hold up a search.
pub struct Requests {
    queue: Sender<Request>,
    shared: Arc<Shared>,
}

struct Shared {
    read_waits: AtomicBool,
    /// How often a pause has begun or ended, so an odd number means that recording is paused.
    pauses: AtomicU64,
    /// How often the window has been opened.
    openings: AtomicU64,
    /// How often another history has taken the place of the one before.
    histories: AtomicU64,
    recording: Mutex<Arc<Recording>>,
    /// The number of the last copy that is done with. Two reads can find the same one, and only the
    /// first of them counts.
    handled: Mutex<i64>,
    /// The number of the last copy that a rule or a pause has left out.
    left_out: AtomicI64,
    skip: Mutex<Option<Skip>>,
}

/// The person does not want the next copy.
struct Skip {
    until: SystemTime,
    /// The number of what was there when they said so.
    before: i64,
}

impl Shared {
    /// The key of the reason if what was chosen is not wanted there any more. A copy still is when
    /// the window has been opened again.
    fn gone_on(&self, aim: &Aim, copies: bool) -> Option<&'static str> {
        if self.histories.load(Ordering::SeqCst) != aim.history {
            Some("other-history")
        } else if !copies && self.openings.load(Ordering::SeqCst) != aim.opening {
            Some("moved")
        } else {
            None
        }
    }
}

impl Requests {
    /// One read is enough for several changes, since it sees what is there by then. During a pause
    /// it does nothing.
    pub fn read(&self) {
        let pauses = self.shared.pauses.load(Ordering::SeqCst);
        if !pauses.is_multiple_of(2) {
            return;
        }
        if !self.shared.read_waits.swap(true, Ordering::SeqCst) {
            let _ = self.queue.send(Request::Read(pauses));
        }
    }

    /// Comes when the recording stops. What has not been read to its end by now is dropped, since
    /// the clipboard can already hold something that was copied during the pause.
    pub fn pause(&self) {
        self.shared.pauses.fetch_or(1, Ordering::SeqCst);
        // The one that waits is worthless, so the next copy asks again.
        self.shared.read_waits.store(false, Ordering::SeqCst);
    }

    /// Comes when the recording goes on. `number` is that of the last change during the pause, which
    /// no later read may take for a new copy.
    pub fn resume(&self, number: i64, recording: Arc<Recording>) {
        *lock(&self.shared.recording) = recording;
        let mut handled = lock(&self.shared.handled);
        // Only the UI thread changes it.
        let pauses = self.shared.pauses.load(Ordering::SeqCst);
        if pauses % 2 == 1 {
            if mem::replace(&mut *handled, number) != number {
                self.shared.left_out.store(number, Ordering::SeqCst);
            }
            self.shared.pauses.store(pauses + 1, Ordering::SeqCst);
        }
    }

    pub(crate) fn recording(&self) -> Arc<Recording> {
        lock(&self.shared.recording).clone()
    }

    /// Also for a read that is under way.
    pub fn set_recording(&self, recording: Arc<Recording>) {
        *lock(&self.shared.recording) = recording;
    }

    /// Leaves out the copy that takes the place of the one with the number `before`, if it comes until
    /// then.
    pub fn skip_next(&self, before: i64, until: SystemTime) {
        let mut skip = lock(&self.shared.skip);
        // A copy that nobody has looked at yet can have come since they asked the last time.
        let running = skip.take_if(|skip| SystemTime::now() < skip.until);
        let before = running.map_or(before, |skip| skip.before);
        *skip = Some(Skip { until, before });
    }

    pub fn stop_skipping(&self) {
        lock(&self.shared.skip).take();
    }

    pub fn is_skipping(&self) -> bool {
        lock(&self.shared.skip).is_some()
    }

    /// Comes when the window opens. A paste that is still on its way would take the keyboard from
    /// it, so it is only told of.
    pub fn opened(&self) {
        self.shared.openings.fetch_add(1, Ordering::SeqCst);
    }

    /// Comes when another history takes the place of this one, before anything is read from it. The
    /// orders that are under way have the numbers of clips, which are other clips there.
    pub fn forget(&self) {
        self.shared.histories.fetch_add(1, Ordering::SeqCst);
        let _ = self.queue.send(Request::Forget);
    }

    /// For a clip that is chosen now.
    pub fn aim(&self, target: Option<Target>, here: bool) -> Aim {
        Aim {
            target,
            at: Instant::now(),
            here,
            opening: self.shared.openings.load(Ordering::SeqCst),
            history: self.shared.histories.load(Ordering::SeqCst),
        }
    }

    /// The window was opened to ask something about this clip.
    pub fn opened_for(&self, aim: &mut Aim) {
        aim.opening = self.shared.openings.load(Ordering::SeqCst);
    }

    /// The key of the reason if the window was opened again since, or another history.
    pub fn gone_on(&self, aim: &Aim) -> Option<&'static str> {
        self.shared.gone_on(aim, false)
    }

    pub fn paste(&self, order: Order, aim: Aim) {
        let _ = self.queue.send(Request::Paste(Box::new(order), aim));
    }

    /// `text` is called on this thread, so it may ask the drive.
    pub fn write(&self, text: impl FnOnce() -> String + Send + 'static) {
        let _ = self.queue.send(Request::Write(Box::new(text)));
    }

    /// For a field of ours. It counts as our own copy, so it is not recorded. `then` is not called any more
    /// once this thread has ended.
    pub fn copy(
        &self,
        text: String,
        then: impl FnOnce(Result<(), Error>) -> Call + Send + 'static,
    ) {
        let text = Format {
            name: "text/plain".into(),
            data: text.into(),
        };
        let _ = self.queue.send(Request::Copy(vec![text], Box::new(then)));
    }

    /// What somebody pastes into a field of ours, up to that many bytes. See `Clipboard::text`.
    pub fn text(
        &self,
        most: usize,
        then: impl FnOnce(Result<Option<String>, Error>) -> Call + Send + 'static,
    ) {
        let _ = self.queue.send(Request::Text(most, Box::new(then)));
    }

    /// Not during a pause. Then it comes back as `Done::Filled`.
    pub fn clear(&self, number: i64) {
        let _ = self.queue.send(Request::Clear(number));
    }

    /// Ends this thread and then the worker, once both have done what they were given before. Only a
    /// paste ends on its way, since it can take minutes and types into another program.
    /// `main_waits` says that the main thread does nothing else until then.
    pub fn stop(&self, main_waits: bool) {
        self.opened();
        let _ = self.queue.send(Request::Stop(main_waits));
    }
}

/// Copies go to the worker as jobs. `done` is called on the new thread.
pub fn spawn(
    clipboard: Box<dyn Clipboard>,
    recording: Arc<Recording>,
    jobs: Sender<Job>,
    done: impl Fn(Done) + Send + 'static,
) -> io::Result<Requests> {
    let (send, queue) = mpsc::channel();
    let shared = Arc::new(Shared {
        read_waits: AtomicBool::default(),
        pauses: AtomicU64::default(),
        openings: AtomicU64::default(),
        histories: AtomicU64::default(),
        recording: Mutex::new(recording),
        handled: Mutex::default(),
        left_out: AtomicI64::default(),
        skip: Mutex::default(),
    });
    let turn = Turn {
        clipboard,
        shared: shared.clone(),
        jobs,
        done,
        looked_at: Cell::default(),
        text: RefCell::default(),
        taken: Cell::default(),
        incomplete: Cell::default(),
        skipped: RefCell::default(),
    };
    thread::Builder::new()
        .name("clipboard".into())
        .spawn(move || turn.run(&queue))?;
    Ok(Requests {
        queue: send,
        shared,
    })
}

/// What the thread needs for each request.
struct Turn<F> {
    clipboard: Box<dyn Clipboard>,
    shared: Arc<Shared>,
    jobs: Sender<Job>,
    done: F,
    /// The number of a change that has been looked at without getting a copy out of it, or that we
    /// made ourselves. An event can still come for it.
    looked_at: Cell<i64>,
    /// The number of a copy that could not be read, or not as a whole. If its program delivers it
    /// later, that is a second chance.
    incomplete: Cell<i64>,
    /// What a template puts in for the clipboard while that holds our own copy. `None` when there is
    /// too much of it.
    text: RefCell<Option<String>>,
    /// When the program that got the last paste has had its time to take it.
    taken: Cell<Option<Instant>>,
    /// When a copy was skipped last, and an app that can have made it.
    skipped: RefCell<Option<(Instant, Source)>>,
}

impl<F: Fn(Done)> Turn<F> {
    fn run(self, queue: &Receiver<Request>) {
        // What was there before us is not ours to record.
        self.looked_at.set(self.clipboard.number());
        for request in queue {
            match request {
                Request::Read(pauses) => {
                    self.settle();
                    self.shared.read_waits.store(false, Ordering::SeqCst);
                    self.read(pauses, false);
                }
                Request::Paste(order, aim) => {
                    let done = self.carry_out(&order, &aim);
                    (self.done)(done);
                }
                Request::Forget => {
                    self.text.take();
                }
                Request::Write(text) => {
                    let text = Format {
                        name: "text/plain".into(),
                        data: text().into(),
                    };
                    let written = self.put(&[text], None, || true);
                    (self.done)(Done::Written(written));
                }
                Request::Copy(formats, then) => {
                    let copied = self.put(&formats, None, || true);
                    (self.done)(Done::Then(then(copied)));
                }
                Request::Text(most, then) => {
                    let text = patiently(|| self.clipboard.text(most));
                    (self.done)(Done::Then(then(text)));
                }
                Request::Clear(number) => self.clear(number),
                Request::Stop(main_waits) => {
                    self.read_what_nobody_has(main_waits);
                    break;
                }
            }
        }
        let _ = self.jobs.send(Job::Stop);
    }

    fn settle(&self) {
        let start = Instant::now();
        while self.clipboard.may_be_unfinished() && start.elapsed() < SETTLE {
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// `pauses` is `Shared::pauses` when the read was asked for.
    fn read(&self, pauses: u64, main_waits: bool) {
        let change = self.clipboard.number();
        if self.stays_left_out() || self.is_only_delivered() {
            return self.no_copy(change, None);
        }
        let paused_since = || self.shared.pauses.load(Ordering::SeqCst) != pauses;
        if paused_since() {
            return;
        }
        // The program may take its time to answer, and the mark was there before that.
        let began = Instant::now();
        let recording = lock(&self.shared.recording).clone();
        let refused = RefCell::new(None);
        let is_filled = Cell::new(false);
        let skipped = RefCell::new(None);
        // A read goes on to a newer copy if there is one, so this can be about another copy than at
        // first, and one that was made during a pause.
        let want = |source: &Source| {
            is_filled.set(true);
            let skips = self.skips(source);
            if skips {
                skipped.replace(Some(source.clone()));
            }
            if source.private {
                refused.take();
                // On macOS a mark does not raise the number, so it belongs to what we have seen already.
                let seen = self.looked_at.get().max(*lock(&self.shared.handled));
                let number = (seen != 0 && self.clipboard.number() == seen).then_some(seen);
                let marked = Job::MarkedPrivate(Box::new(source.clone()), began, number);
                let _ = self.jobs.send(marked);
                let rule = String::new();
                return Wanted::Nothing { rule };
            }
            let is_paused = paused_since() || recording.is_paused();
            let wanted = if is_paused || skips {
                let rule = String::new();
                Wanted::Nothing { rule }
            } else {
                recording.rules().before_reading(source)
            };
            refused.replace(match &wanted {
                Wanted::Nothing { rule } if !is_paused && !skips => {
                    Some(recording.left_out(rule, source))
                }
                _ => None,
            });
            wanted
        };
        let number = self.clipboard.number();
        let read = if main_waits {
            self.clipboard.read_last(&want, recording.fields())
        } else {
            self.clipboard.read(&want, recording.fields())
        };
        // Somebody else has copied since our last paste.
        if !self.clipboard.holds_own_copy() {
            self.text.take();
        }
        // `resume` waits for it, so the pause cannot come to its end in between.
        let mut handled = lock(&self.shared.handled);
        if paused_since() {
            return;
        }
        // The copy can be one that was made after the rules had changed.
        if !Arc::ptr_eq(&recording, &lock(&self.shared.recording)) {
            drop(handled);
            return self.read(pauses, main_waits);
        }
        match read {
            Ok(Some(copied)) => {
                let (change, not_working) = (copied.number, recording.not_working(&copied.source));
                if change == 0 || mem::replace(&mut *handled, change) != change {
                    // Its number can come again if the system starts over.
                    self.shared.left_out.store(0, Ordering::SeqCst);
                    // What is only for programs of the same maker often never comes.
                    if copied.missing.iter().any(|name| !name.starts_with("win:")) {
                        self.incomplete.set(change);
                    }
                    let copy = Job::Capture(Box::new(copied), recording, Instant::now());
                    let _ = self.jobs.send(copy);
                    (self.done)(Done::Filled(change));
                }
                (self.done)(Done::Copied {
                    change,
                    not_working,
                });
            }
            Ok(None) => {
                self.looked_at.set(number);
                let rule = refused.take();
                let skipped = skipped.take();
                if rule.is_some() || skipped.is_some() {
                    self.shared.left_out.store(number, Ordering::SeqCst);
                    self.incomplete.set(0);
                }
                let used = skipped.filter(|_| lock(&self.shared.skip).take().is_some());
                if let Some(source) = used {
                    self.skipped.replace(Some((began, source)));
                    (self.done)(Done::Skipped);
                }
                if is_filled.get() {
                    (self.done)(Done::Filled(number));
                }
                self.no_copy(number, rule);
            }
            Err(e) => {
                self.looked_at.set(number);
                self.incomplete.set(number);
                (self.done)(Done::Filled(number));
                (self.done)(Done::NotRead(e));
            }
        }
    }

    fn no_copy(&self, change: i64, rule: Option<String>) {
        (self.done)(Done::NoCopy {
            change,
            own: self.clipboard.holds_own_copy(),
            rule,
        });
    }

    /// Whether what a rule or a pause has left out last is still there. In doubt it is, for whoever
    /// wants to keep something out is hurt more by a copy too many than by one too few.
    fn stays_left_out(&self) -> bool {
        self.is_there(self.shared.left_out.load(Ordering::SeqCst))
            && !self.is_there(self.incomplete.get())
    }

    /// Whether the person does not want this copy. Some programs write one twice, and the second time
    /// it is still the same.
    fn skips(&self, source: &Source) -> bool {
        let is_again = |(at, by): &(Instant, Source)| {
            at.elapsed() <= MARK_WAIT && may_be_same_program(by, source)
        };
        let is_meant = |skip: &Skip| SystemTime::now() < skip.until && !self.is_there(skip.before);
        self.skipped.borrow().as_ref().is_some_and(is_again)
            || lock(&self.shared.skip).as_ref().is_some_and(is_meant)
    }

    /// Whether the clipboard still holds the copy with this number.
    fn is_there(&self, number: i64) -> bool {
        let same = self.clipboard.same_since()..=self.clipboard.number();
        number != 0 && same.contains(&number)
    }

    /// Whether the last change only was the delivery of a copy that is done with. Many programs on
    /// Windows deliver when they are closed, and what a rule or a pause has kept out would be read
    /// then, without the program and the title that it came from.
    fn is_only_delivered(&self) -> bool {
        let Some((before, now)) = self.clipboard.delivered() else {
            return false;
        };
        let numbers = [before, now];
        let handled = *lock(&self.shared.handled);
        let is_done_with = |number| [handled, self.looked_at.get()].contains(&number);
        !numbers.contains(&self.incomplete.get()) && numbers.into_iter().any(is_done_with)
    }

    /// Saves a copy whose event has not come yet, before it is gone. Another program that takes the
    /// copy does not raise the number, even if it was only promised until then.
    fn read_what_nobody_has(&self, main_waits: bool) {
        let pauses = self.shared.pauses.load(Ordering::SeqCst);
        let is_new = |number| {
            number != 0 && number != self.looked_at.get() && number != *lock(&self.shared.handled)
        };
        if pauses.is_multiple_of(2) && is_new(self.clipboard.number()) {
            self.settle();
            self.read(pauses, main_waits);
        }
    }

    fn clear(&self, number: i64) {
        self.let_take();
        // The pause can have begun while this waited.
        if self.shared.pauses.load(Ordering::SeqCst) % 2 == 1 {
            if self.is_there(number) {
                (self.done)(Done::Filled(number));
            }
            return;
        }
        match patiently(|| self.clipboard.clear(number)) {
            Ok(true) => {
                let change = self.clipboard.number();
                self.looked_at.set(change);
                self.text.replace(Some(String::new()));
                (self.done)(Done::NoCopy {
                    change,
                    own: true,
                    rule: None,
                });
            }
            Ok(false) => {}
            Err(e) => (self.done)(Done::NotCleared(e)),
        }
    }

    /// `is_wanted` is asked right before each try.
    fn write(
        &self,
        formats: &[Format],
        is_private: bool,
        is_wanted: impl Fn() -> bool,
    ) -> Result<(), Error> {
        for _ in 0..=TRIES {
            if !is_wanted() {
                return Err(Error::Busy);
            }
            let started = Instant::now();
            let written = match is_private {
                true => self.clipboard.write_private(formats),
                false => self.clipboard.write(formats),
            };
            match written {
                Err(Error::Busy) if started.elapsed() < LONG => thread::sleep(PAUSE),
                result => return result,
            }
            // Whoever kept the clipboard busy may have put a copy there.
            self.read_what_nobody_has(false);
        }
        Err(Error::Busy)
    }
}

/// Tries again while another program has the clipboard open.
fn patiently<T>(work: impl Fn() -> Result<T, Error>) -> Result<T, Error> {
    for _ in 0..TRIES {
        let started = Instant::now();
        match work() {
            Err(Error::Busy) if started.elapsed() < LONG => thread::sleep(PAUSE),
            result => return result,
        }
    }
    work()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn is_late(chosen: Instant) -> bool {
    chosen.elapsed() > LATEST
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::Lang;
    use crate::settings::Settings;
    use hoardling_core::{App, Capture, ClipId, Origin};
    use hoardling_sys::fake::Fake;
    use hoardling_sys::keystroke::Keystroke;
    use hoardling_sys::type_text::Typed;
    use hoardling_sys::{Copied, Fields, Platform};
    use std::path::Path;

    const PASTE: What = What::Paste {
        plain: false,
        enter: false,
    };
    const PATIENCE: Duration = Duration::from_secs(20);

    fn clip(text: &str) -> [Format; 1] {
        [Format {
            name: "text/plain".into(),
            data: text.into(),
        }]
    }

    fn capture(text: &str) -> Capture {
        Capture {
            formats: clip(text).to_vec(),
            source_app: None,
            at: 0,
            origin: Origin::default(),
        }
    }

    fn copy(fake: &Fake, text: &str, program: &str) {
        let source = Source {
            program: Some(program.into()),
            ..Source::default()
        };
        fake.copy(capture(text), vec![source]);
    }

    /// Leaves out what the program Vault copies.
    fn recording() -> Arc<Recording> {
        let mut loaded = Settings::load(Path::new("no such folder"));
        loaded.settings.skip_apps = vec!["Vault".into()];
        Arc::new(Recording::new(&loaded, Arc::new(Lang::new("en", &[]))))
    }

    fn order(what: What) -> Order {
        Order {
            clips: vec![ClipId(1)],
            what,
            answers: Vec::new(),
            settings: Settings::default(),
            lang: Arc::new(Lang::new("en", &[])),
            own_keys: true,
        }
    }

    /// A history with one clip, which passes on everything else that it is asked.
    fn history(asked: Receiver<Job>) -> Receiver<Job> {
        let (pass_on, jobs) = mpsc::channel();
        thread::spawn(move || {
            for job in asked {
                let _ = match job {
                    Job::Fetch { to, .. } => {
                        let formats = clip("ours").to_vec();
                        let _ = to.send(Ok(Stored {
                            formats,
                            template: false,
                            wipe: None,
                        }));
                        continue;
                    }
                    Job::Used(_) => continue,
                    job => pass_on.send(job),
                };
            }
        });
        jobs
    }

    /// What is said without our window.
    fn aside(done: Done) -> String {
        match done {
            Done::Failed(text, chosen) if !chosen.here => text,
            _ => panic!("something else was said"),
        }
    }

    const TOO_LATE: &str = "Not pasted: it took too long. Try again.";
    const MOVED: &str = "Not pasted: another window was chosen meanwhile. Try again.";

    struct Desk {
        fake: Fake,
        requests: Requests,
        jobs: Receiver<Job>,
        done: Receiver<Done>,
        /// The numbers of `Done::Filled`.
        filled: Receiver<i64>,
    }

    impl Desk {
        /// The thread has begun, so that what is copied from now on is new to it.
        fn new(fake: Fake, clipboard: Box<dyn Clipboard>) -> Desk {
            fake.remember_target();
            let (send, asked) = mpsc::channel();
            let jobs = history(asked);
            let (tell, done) = mpsc::channel();
            let (fill, filled) = mpsc::channel();
            let done_with = move |done| {
                let _ = match done {
                    Done::Filled(number) => fill.send(number).is_ok(),
                    done => tell.send(done).is_ok(),
                };
            };
            let requests = spawn(clipboard, recording(), send, done_with).unwrap();
            let desk = Desk {
                fake,
                requests,
                jobs,
                done,
                filled,
            };
            assert_eq!(aside(desk.paste_from(3)), TOO_LATE);
            desk
        }

        fn paste_from(&self, seconds: u64) -> Done {
            let mut aim = self.requests.aim(Platform::target(&self.fake), true);
            aim.at -= Duration::from_secs(seconds);
            self.requests.paste(order(PASTE), aim);
            self.next()
        }

        /// Leaves out the copies, which `saved` tells, and what we wrote ourselves.
        fn next(&self) -> Done {
            loop {
                match self.next_of_all() {
                    Done::Copied { .. } | Done::NoCopy { own: true, .. } => {}
                    done => return done,
                }
            }
        }

        fn next_of_all(&self) -> Done {
            let done = self.done.recv_timeout(PATIENCE);
            done.expect("an answer")
        }

        /// Nothing that a person hears of.
        fn is_silent(&self) -> bool {
            let quiet =
                |done| matches!(done, Done::Copied { .. } | Done::NoCopy { rule: None, .. });
            self.done.try_iter().all(quiet)
        }

        /// What an event leads to, if it is a copy.
        fn read(&self) -> Option<String> {
            self.requests.read();
            self.saved()
        }

        fn saved(&self) -> Option<String> {
            // On a busy machine the thread can take a while.
            loop {
                match self.jobs.recv_timeout(Duration::from_secs(1)) {
                    Ok(Job::Capture(copied, ..)) => {
                        return copied.capture.text().map(str::to_string);
                    }
                    Ok(Job::MarkedPrivate(..)) => {}
                    _ => return None,
                }
            }
        }
    }

    fn wait_for_a_read(fake: &Fake) {
        let start = Instant::now();
        while fake.reads() == 0 {
            assert!(start.elapsed() < PATIENCE, "nothing has been read");
            thread::yield_now();
        }
    }

    fn desk() -> Desk {
        let fake = Fake::default();
        Desk::new(fake.clone(), fake.clipboard())
    }

    #[test]
    fn nothing_is_read_during_a_pause() {
        let desk = desk();
        copy(&desk.fake, "one", "Mail");
        assert_eq!(desk.read().as_deref(), Some("one"));
        for _ in 0..2 {
            desk.requests.pause();
            copy(&desk.fake, "secret", "Mail");
            assert_eq!(desk.read(), None);
        }
        for _ in 0..2 {
            let number = desk.fake.number();
            desk.requests.resume(number, recording());
            // Something else can ask for it, too.
            assert_eq!(desk.read(), None);
        }
        copy(&desk.fake, "two", "Mail");
        assert_eq!(desk.read().as_deref(), Some("two"));
    }

    #[test]
    fn a_finished_copy_is_read_at_once() {
        let desk = desk();
        // The machine can be busy with something else now and then.
        let mut tries = 0..10;
        assert!(tries.any(|_| {
            copy(&desk.fake, "one", "Mail");
            let start = Instant::now();
            assert_eq!(desk.read().as_deref(), Some("one"));
            start.elapsed() < SETTLE
        }));
        assert!(tries.any(|_| {
            copy(&desk.fake, "two", "Mail");
            let start = Instant::now();
            assert!(matches!(desk.paste_from(0), Done::Pasted(..)));
            assert_eq!(desk.saved().as_deref(), Some("two"));
            start.elapsed() < SETTLE
        }));
    }

    #[test]
    fn a_copy_that_gets_finished_is_read_at_once_and_as_a_whole() {
        let desk = desk();
        assert!((0..10).any(|_| {
            desk.fake.set_unfinished(true);
            copy(&desk.fake, "half", "Mail");
            let start = Instant::now();
            desk.requests.read();
            thread::sleep(Duration::from_millis(5));
            copy(&desk.fake, "whole", "Mail");
            desk.fake.set_unfinished(false);
            desk.saved().as_deref() == Some("whole") && start.elapsed() < SETTLE
        }));
    }

    #[test]
    fn an_unfinished_copy_has_a_moment_to_settle() {
        let desk = desk();
        desk.fake.set_unfinished(true);
        let start = Instant::now();
        for text in ["one", "two"] {
            copy(&desk.fake, text, "Mail");
            desk.requests.read();
        }
        assert_eq!(desk.saved().as_deref(), Some("two"));
        assert!(start.elapsed() >= SETTLE);
        assert_eq!(desk.saved(), None);
        copy(&desk.fake, "three", "Mail");
        let start = Instant::now();
        assert!(matches!(desk.paste_from(0), Done::Pasted(..)));
        assert!(start.elapsed() >= SETTLE);
        assert_eq!(desk.saved().as_deref(), Some("three"));
    }

    #[test]
    fn a_copy_that_is_read_twice_counts_once() {
        let desk = desk();
        copy(&desk.fake, "one", "Mail");
        assert_eq!(desk.read().as_deref(), Some("one"));
        assert_eq!(desk.read(), None);
        copy(&desk.fake, "one", "Mail");
        assert_eq!(desk.read().as_deref(), Some("one"));
        // The system does not say which it is.
        desk.fake.set_clipboard_number(0);
        for _ in 0..2 {
            assert_eq!(desk.read().as_deref(), Some("one"));
        }
    }

    #[test]
    fn what_a_rule_keeps_out_is_told_and_not_read() {
        let desk = desk();
        copy(&desk.fake, "secret", "Vault");
        assert_eq!(desk.read(), None);
        let Done::NoCopy { rule, .. } = desk.next() else {
            panic!("something else was said");
        };
        let why = "A copy was left out by the rule \"Vault\".";
        assert_eq!(rule.as_deref(), Some(why));
    }

    #[test]
    fn a_read_without_a_copy_is_told_with_its_change() {
        let desk = desk();
        // Emptied by another program, as after a password.
        for formats in [&[][..], &clip("ours")] {
            desk.fake.write(formats).unwrap();
            assert_eq!(desk.read(), None);
            let Done::NoCopy { change, own, rule } = desk.next_of_all() else {
                panic!("something else was said");
            };
            assert_eq!(change, desk.fake.number());
            assert_eq!(own, !formats.is_empty());
            assert_eq!(rule, None);
        }
    }

    #[test]
    fn every_change_that_was_dealt_with_is_told() {
        let desk = desk();
        copy(&desk.fake, "one", "Mail");
        // The second one finds nothing new, and the change was not missed all the same.
        for _ in 0..2 {
            desk.requests.read();
            let Done::Copied {
                change,
                not_working,
            } = desk.next_of_all()
            else {
                panic!("something else was said");
            };
            assert_eq!((change, not_working), (desk.fake.number(), Vec::new()));
        }
        // Nobody may take what a paste puts there for a copy that was missed.
        assert!(matches!(desk.paste_from(0), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(desk.saved().as_deref(), Some("one"));
        desk.requests.write(|| "the facts".into());
        let Done::NoCopy { change, own, .. } = desk.next_of_all() else {
            panic!("something else was said");
        };
        assert_eq!((change, own), (desk.fake.number(), true));
        assert!(matches!(desk.next_of_all(), Done::Written(Ok(()))));
        assert_eq!(desk.fake.written(), clip("the facts"));
    }

    #[test]
    fn a_copy_without_its_event_is_saved_before_our_own_text_takes_its_place() {
        let desk = desk();
        copy(&desk.fake, "one", "Mail");
        desk.requests.write(|| "the facts".into());
        assert!(matches!(desk.next(), Done::Written(Ok(()))));
        assert_eq!(desk.saved().as_deref(), Some("one"));
    }

    #[test]
    fn of_a_private_copy_only_its_program_is_passed_on() {
        let desk = desk();
        let vault = Source {
            program: Some("Vault".into()),
            ..Source::default()
        };
        let is_passed_on = || {
            let job = desk.jobs.recv_timeout(Duration::from_secs(20));
            matches!(job, Ok(Job::MarkedPrivate(source, ..)) if source.program == vault.program)
        };
        desk.fake.mark_private(vec![vault.clone()]);
        desk.requests.read();
        assert!(is_passed_on());
        // The rule about this program has nothing to say to it.
        assert!(matches!(desk.next(), Done::NoCopy { rule: None, .. }));
        // Its event has not come yet.
        desk.fake.mark_private(vec![vault.clone()]);
        let first = desk.paste_from(0);
        assert!(matches!(first, Done::NoCopy { rule: None, .. }));
        assert!(matches!(desk.next(), Done::Pasted(Pasted::Sent, _)));
        assert!(is_passed_on());
        assert!(desk.done.try_recv().is_err());
        assert!(desk.jobs.try_recv().is_err());
    }

    #[test]
    fn a_copy_without_its_event_is_saved_before_a_paste_takes_its_place() {
        let desk = desk();
        copy(&desk.fake, "one", "Mail");
        assert!(matches!(desk.paste_from(0), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(desk.saved().as_deref(), Some("one"));
        assert_eq!(desk.fake.written(), clip("ours"));
        // What we wrote ourselves, what has been looked at and what comes during a pause.
        let reads = desk.fake.reads();
        assert!(matches!(desk.paste_from(0), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(desk.fake.reads(), reads);
        copy(&desk.fake, "secret", "Vault");
        assert_eq!(desk.read(), None);
        assert!(matches!(desk.next(), Done::NoCopy { .. }));
        assert!(matches!(desk.paste_from(0), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(desk.fake.reads(), reads + 1);
        desk.requests.pause();
        copy(&desk.fake, "secret", "Mail");
        assert!(matches!(desk.paste_from(0), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(desk.fake.reads(), reads + 1);
        assert_eq!(desk.saved(), None);
    }

    #[test]
    fn a_copy_right_after_a_pause_is_saved_before_a_paste_and_one_from_it_is_not() {
        let desk = desk();
        let pause = || {
            desk.requests.pause();
            copy(&desk.fake, "secret", "Mail");
            desk.requests.resume(desk.fake.number(), recording());
        };
        pause();
        assert!(matches!(desk.paste_from(0), Done::Pasted(Pasted::Sent, _)));
        assert_eq!((desk.saved(), desk.fake.reads()), (None, 0));
        pause();
        copy(&desk.fake, "one", "Mail");
        assert!(matches!(desk.paste_from(0), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(desk.saved().as_deref(), Some("one"));
    }

    #[test]
    fn a_delivery_is_no_new_copy() {
        let desk = desk();
        let deliver = || {
            let reads = desk.fake.reads();
            desk.fake.deliver();
            for _ in 0..2 {
                assert_eq!(desk.read(), None);
            }
            assert_eq!(desk.fake.reads(), reads);
            assert!(desk.is_silent());
        };
        copy(&desk.fake, "one", "Mail");
        assert_eq!(desk.read().as_deref(), Some("one"));
        deliver();
        copy(&desk.fake, "secret", "Vault");
        assert_eq!(desk.read(), None);
        assert!(matches!(desk.next(), Done::NoCopy { rule: Some(_), .. }));
        deliver();
        desk.requests.pause();
        copy(&desk.fake, "secret", "Mail");
        desk.requests.resume(desk.fake.number(), recording());
        deliver();

        copy(&desk.fake, "two", "Mail");
        assert_eq!(desk.read().as_deref(), Some("two"));
        // The event of the delivery is still on its way.
        desk.fake.deliver();
        let first = desk.paste_from(0);
        assert!(matches!(first, Done::NoCopy { rule: None, .. }));
        assert!(matches!(desk.next(), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(desk.saved(), None);
    }

    #[test]
    fn a_copy_that_was_left_out_stays_out() {
        let desk = desk();
        let deliver = || {
            let reads = desk.fake.reads();
            // At once, or when the program ends, and then with nothing left to deliver.
            for deliver in [Fake::deliver, Fake::deliver_again, Fake::deliver_again] {
                deliver(&desk.fake);
                assert_eq!(desk.read(), None);
            }
            assert_eq!(desk.fake.reads(), reads);
            assert!(desk.is_silent(), "it was told again");
        };
        copy(&desk.fake, "secret", "Vault");
        assert_eq!(desk.read(), None);
        assert!(matches!(desk.next(), Done::NoCopy { rule: Some(_), .. }));
        deliver();
        desk.requests.pause();
        copy(&desk.fake, "secret", "Mail");
        desk.requests.resume(desk.fake.number(), recording());
        deliver();
        // The system layer does not take a mark as private for the same copy, so it is heard. And
        // the number is 0 when the system does not tell it. Then it starts over here.
        for number in [desk.fake.number() + 1, 0] {
            let reads = desk.fake.reads();
            desk.fake.set_clipboard_number(number);
            desk.read();
            assert_eq!(desk.fake.reads(), reads + 1);
        }

        copy(&desk.fake, "one", "Mail");
        assert_eq!(desk.read().as_deref(), Some("one"));
        desk.fake.deliver_again();
        assert_eq!(desk.read().as_deref(), Some("one"));
        // Nothing new was copied during this pause.
        desk.requests.pause();
        desk.requests.resume(desk.fake.number(), recording());
        desk.fake.deliver_again();
        assert_eq!(desk.read().as_deref(), Some("one"));
    }

    #[test]
    fn a_delivery_before_the_first_read_is_saved_once() {
        let desk = desk();
        copy(&desk.fake, "one", "Mail");
        desk.fake.deliver();
        assert_eq!(desk.read().as_deref(), Some("one"));
        assert_eq!(desk.read(), None);
        assert!(desk.is_silent());
        copy(&desk.fake, "two", "Mail");
        desk.fake.deliver();
        assert!(matches!(desk.paste_from(0), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(desk.saved().as_deref(), Some("two"));
    }

    #[test]
    fn a_delivery_is_the_second_chance_for_a_copy_that_could_not_be_read() {
        let desk = desk();
        for has_pause in [false, true] {
            desk.fake.refuse("read");
            copy(&desk.fake, "one", "Mail");
            assert_eq!(desk.read(), None);
            assert!(matches!(desk.next(), Done::NotRead(_)));
            desk.fake.refuse_nothing();
            if has_pause {
                desk.requests.pause();
                desk.requests.resume(desk.fake.number(), recording());
            }
            desk.fake.deliver();
            assert_eq!(desk.read().as_deref(), Some("one"));
        }

        let html = |name: &str| Format {
            name: name.into(),
            data: b"<b>two</b>".to_vec(),
        };
        for (name, is_read_again) in [("text/html", true), ("win:Other", false)] {
            let mut capture = capture("two");
            capture.formats.push(html(name));
            let source = Source {
                program: Some("Mail".into()),
                ..Source::default()
            };
            desk.fake.copy(capture, vec![source]);
            desk.fake.lose(name);
            assert_eq!(desk.read().as_deref(), Some("two"));
            desk.fake.deliver();
            assert_eq!(desk.read().is_some(), is_read_again, "{name}");
        }
    }

    #[test]
    fn a_copy_without_its_event_is_saved_before_the_end() {
        for main_waits in [false, true] {
            let desk = desk();
            copy(&desk.fake, "one", "Mail");
            desk.requests.stop(main_waits);
            assert_eq!(desk.saved().as_deref(), Some("one"));
            assert!(matches!(desk.jobs.recv_timeout(PATIENCE), Ok(Job::Stop)));
            assert_eq!(desk.fake.calls().contains(&"read_last"), main_waits);
        }
    }

    #[test]
    fn a_field_of_ours_copies_and_pastes_without_a_new_clip() {
        let desk = desk();
        let next = || match desk.next() {
            Done::Then(_) => {}
            _ => panic!("something else was said"),
        };
        let (tell, told) = mpsc::channel();
        let ask = |most| {
            let tell = tell.clone();
            desk.requests.text(most, move |text| {
                let _ = tell.send(text.map_err(|e| e.to_string()));
                Box::new(|_| {})
            });
            next();
            told.recv().unwrap()
        };
        copy(&desk.fake, "one", "Mail");
        assert_eq!(ask(3).unwrap().as_deref(), Some("one"));
        assert!(ask(2).is_err());
        assert_eq!(desk.saved(), None);

        // The copy that nobody has seen yet is saved, and ours never is.
        desk.fake.keep_busy(1);
        desk.requests.copy("ours".into(), |copied| {
            copied.unwrap();
            Box::new(|_| {})
        });
        next();
        assert_eq!(desk.saved().as_deref(), Some("one"));
        assert_eq!(desk.fake.written(), clip("ours"));
        assert_eq!(ask(9).unwrap().as_deref(), Some("ours"));
        let reads = desk.fake.reads();
        assert!(matches!(desk.paste_from(0), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(desk.fake.reads(), reads);
    }

    #[test]
    fn what_was_there_at_the_start_is_not_saved() {
        let fake = Fake::default();
        copy(&fake, "old", "Mail");
        let desk = Desk::new(fake.clone(), fake.clipboard());
        assert!(matches!(desk.paste_from(0), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(desk.saved(), None);
    }

    #[test]
    fn a_late_paste_leaves_the_clipboard_alone() {
        let desk = desk();
        assert!(matches!(desk.paste_from(1), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(aside(desk.paste_from(3)), TOO_LATE);
        assert_eq!(desk.fake.calls(), ["remember_target", "write", "paste"]);
    }

    #[test]
    fn a_paste_that_is_not_wanted_any_more_after_the_last_read_leaves_the_clipboard_alone() {
        type Happens = fn(&Desk);
        let another_app = |desk: &Desk| {
            desk.fake.put_in_front(Some(2));
            desk.fake.remember_target();
        };
        let another_history = "Not pasted: another history was opened meanwhile.";
        let cases: [(Happens, &str); 3] = [
            (another_app, MOVED),
            (|desk| desk.requests.opened(), MOVED),
            (|desk| desk.requests.forget(), another_history),
        ];
        for (happens, said) in cases {
            let desk = desk();
            copy(&desk.fake, "one", "Mail");
            let held = desk.fake.hold_reads();
            let aim = desk.requests.aim(Platform::target(&desk.fake), true);
            desk.requests.paste(order(PASTE), aim);
            wait_for_a_read(&desk.fake);
            happens(&desk);
            drop(held);
            assert_eq!(aside(desk.next()), said);
            assert_eq!(desk.fake.written(), []);
        }
    }

    #[test]
    fn a_copy_is_dropped_with_its_history_and_not_when_the_window_opens() {
        let desk = desk();
        let paste = |happens: &dyn Fn()| {
            let aim = desk.requests.aim(Platform::target(&desk.fake), true);
            happens();
            desk.requests.paste(order(What::Copy), aim);
            desk.next()
        };
        let done = paste(&|| desk.requests.forget());
        let said = "Not copied: another history was opened meanwhile.";
        assert_eq!(aside(done), said);
        assert_eq!(desk.fake.written(), []);
        assert!(matches!(paste(&|| desk.requests.opened()), Done::Remark(_)));
        assert_eq!(desk.fake.written(), clip("ours"));
    }

    type Happens = fn(&Fake) -> Result<(), Error>;

    /// Something happens before each write, which can also fail for it. Also tells what the reads are
    /// allowed.
    struct Restless(Fake, Sender<Wanted>, Happens);

    impl Restless {
        fn desk(happens: Happens) -> Desk {
            let fake = Fake::default();
            let restless = Restless(fake.clone(), mpsc::channel().0, happens);
            Desk::new(fake, Box::new(restless))
        }
    }

    impl Clipboard for Restless {
        fn read(
            &self,
            want: &dyn Fn(&Source) -> Wanted,
            with: Fields,
        ) -> Result<Option<Copied>, Error> {
            let asked = |source: &Source| {
                let wanted = want(source);
                let _ = self.1.send(wanted.clone());
                wanted
            };
            self.0.read(&asked, with)
        }

        fn text(&self, most: usize) -> Result<Option<String>, Error> {
            self.0.text(most)
        }

        fn write(&self, formats: &[Format]) -> Result<(), Error> {
            self.2(&self.0)?;
            self.0.write(formats)
        }

        fn write_private(&self, formats: &[Format]) -> Result<(), Error> {
            self.2(&self.0)?;
            self.0.write_private(formats)
        }

        fn number(&self) -> i64 {
            self.0.number()
        }

        fn clear(&self, number: i64) -> Result<bool, Error> {
            self.0.clear(number)
        }

        fn holds_own_copy(&self) -> bool {
            self.0.holds_own_copy()
        }

        fn target(&self) -> Option<Target> {
            Clipboard::target(&self.0)
        }

        fn app_of(&self, target: &Target) -> Option<App> {
            self.0.app_of(target)
        }

        fn bring_forward(&self, target: &Target) -> Result<(), Blocked> {
            self.0.bring_forward(target)
        }

        fn paste_if_in_front(&self, target: &Target, keys: &[Keystroke]) -> Result<Pasted, Error> {
            self.0.paste_if_in_front(target, keys)
        }

        fn type_text(
            &self,
            target: &Target,
            text: &str,
            delay: Duration,
            stop: &mut dyn FnMut() -> bool,
        ) -> Result<Typed, Error> {
            self.0.type_text(target, text, delay, stop)
        }

        fn wait_for_modifiers_up(&self, limit: Duration) -> bool {
            self.0.wait_for_modifiers_up(limit)
        }
    }

    #[test]
    fn a_paste_that_gets_late_during_the_write_is_only_copied() {
        let another_app = |fake: &Fake| {
            fake.put_in_front(Some(2));
            fake.remember_target();
            Ok(())
        };
        let slow = |_: &Fake| {
            thread::sleep(LATEST + Duration::from_millis(100));
            Ok(())
        };
        let cases: [(Happens, &str); 2] = [
            (another_app, "another window was chosen meanwhile"),
            (slow, "it took too long"),
        ];
        for (happens, why) in cases {
            let desk = Restless::desk(happens);
            let said = format!("Copied, but not pasted: {why}. Try again.");
            assert_eq!(aside(desk.paste_from(0)), said);
            assert_eq!(desk.fake.written(), clip("ours"));
            assert!(!desk.fake.calls().contains(&"paste"));
        }
    }

    #[test]
    fn a_copy_that_keeps_the_clipboard_busy_is_saved_before_the_next_try() {
        let desk = Restless::desk(|fake| {
            if fake.number() > 0 {
                return Ok(());
            }
            copy(fake, "theirs", "Mail");
            Err(Error::Busy)
        });
        assert!(matches!(desk.paste_from(0), Done::Pasted(Pasted::Sent, _)));
        assert_eq!(desk.saved().as_deref(), Some("theirs"));
        assert_eq!(desk.fake.written(), clip("ours"));
    }

    #[test]
    fn a_private_copy_between_two_tries_to_write_the_next_clip_stays() {
        let desk = Restless::desk(|fake| {
            if fake.sent().is_empty() {
                return Ok(());
            }
            fake.set_clipboard_number(fake.number() + 1);
            Err(Error::Busy)
        });
        let mut order = order(PASTE);
        order.clips.push(ClipId(1));
        let aim = desk.requests.aim(Platform::target(&desk.fake), true);
        desk.requests.paste(order, aim);
        let said = loop {
            if let Done::Failed(text, _) = desk.next() {
                break text;
            }
        };
        let replaced = "Pasted 1 of 2 clips. Not pasted: something else was copied meanwhile.";
        assert_eq!(said, replaced);
        let calls = desk.fake.calls();
        assert_eq!(calls.iter().filter(|call| **call == "write").count(), 1);
    }

    #[test]
    fn a_read_that_is_under_way_takes_nothing_of_what_comes_during_a_pause() {
        let fake = Fake::default();
        let (send, asked) = mpsc::channel();
        let restless = Restless(fake.clone(), send, |_| Ok(()));
        let desk = Desk::new(fake.clone(), Box::new(restless));
        let held = fake.hold_reads();
        copy(&fake, "one", "Mail");
        desk.requests.read();
        wait_for_a_read(&fake);
        desk.requests.pause();
        copy(&fake, "secret", "Mail");
        drop(held);
        let wanted = asked.recv_timeout(PATIENCE).unwrap();
        assert!(matches!(wanted, Wanted::Nothing { rule } if rule.is_empty()));
        assert_eq!(desk.saved(), None);
        assert!(desk.done.try_recv().is_err());
    }

    #[test]
    fn a_mark_without_a_new_number_names_the_copy_it_was_added_to() {
        let desk = desk();
        let marked = || match desk.jobs.recv_timeout(Duration::from_secs(20)) {
            Ok(Job::MarkedPrivate(_, _, number)) => number,
            _ => panic!("no mark"),
        };
        copy(&desk.fake, "secret", "Safe");
        assert_eq!(desk.read().as_deref(), Some("secret"));
        desk.fake.add_mark(safe());
        desk.requests.read();
        assert_eq!(marked(), Some(desk.fake.number()));
        // It must not take another clip because this copy never became one.
        copy(&desk.fake, "left out", "Vault");
        assert_eq!(desk.read(), None);
        desk.fake.add_mark(safe());
        desk.requests.read();
        let wait = Duration::from_millis(300);
        assert!(desk.jobs.recv_timeout(wait).is_err());
        // Emptied and put there again.
        copy(&desk.fake, "secret", "Safe");
        assert_eq!(desk.read().as_deref(), Some("secret"));
        desk.fake.mark_private(safe());
        desk.requests.read();
        assert_eq!(marked(), None);
    }

    fn safe() -> Vec<Source> {
        vec![Source {
            program: Some("Safe".into()),
            ..Source::default()
        }]
    }

    /// Its program does not answer for a moment.
    #[test]
    fn a_mark_counts_from_when_its_read_began() {
        let desk = desk();
        copy(&desk.fake, "secret", "Safe");
        assert_eq!(desk.read().as_deref(), Some("secret"));
        let held = desk.fake.hold_reads();
        desk.fake.mark_private(safe());
        let asked = Instant::now();
        desk.requests.read();
        thread::sleep(Duration::from_millis(700));
        drop(held);
        let Ok(Job::MarkedPrivate(_, at, _)) = desk.jobs.recv() else {
            panic!("no mark");
        };
        assert!(at.saturating_duration_since(asked) < Duration::from_millis(500));
    }

    #[test]
    fn the_time_for_a_mark_begins_when_the_copy_has_been_read() {
        let desk = desk();
        let held = desk.fake.hold_reads();
        copy(&desk.fake, "secret", "Safe");
        desk.requests.read();
        while desk.fake.reads() == 0 {
            thread::yield_now();
        }
        let answered = Instant::now();
        drop(held);
        let Ok(Job::Capture(_, _, at)) = desk.jobs.recv() else {
            panic!("no copy");
        };
        assert!(at >= answered);
    }

    #[test]
    fn a_pause_during_its_read_does_not_hide_a_mark() {
        let desk = desk();
        copy(&desk.fake, "secret", "Safe");
        assert_eq!(desk.read().as_deref(), Some("secret"));
        let reads = desk.fake.reads();
        let held = desk.fake.hold_reads();
        desk.fake.mark_private(safe());
        desk.requests.read();
        while desk.fake.reads() == reads {
            thread::yield_now();
        }
        desk.requests.pause();
        drop(held);
        let told = desk.jobs.recv_timeout(Duration::from_secs(20));
        assert!(matches!(told, Ok(Job::MarkedPrivate(..))));
    }

    #[test]
    fn an_unfinished_copy_is_not_waited_for_much_longer() {
        let desk = desk();
        desk.fake.set_unfinished(true);
        // The machine can be busy with something else now and then.
        assert!((0..10).any(|_| {
            copy(&desk.fake, "one", "Mail");
            let start = Instant::now();
            assert_eq!(desk.read().as_deref(), Some("one"));
            start.elapsed() < 2 * SETTLE
        }));
    }

    #[test]
    fn a_number_that_comes_again_is_a_new_copy() {
        let desk = desk();
        copy(&desk.fake, "secret", "Vault");
        assert_eq!(desk.read(), None);
        let left_out = desk.fake.number();
        copy(&desk.fake, "one", "Mail");
        assert_eq!(desk.read().as_deref(), Some("one"));
        desk.fake.set_clipboard_number(left_out - 1);
        copy(&desk.fake, "two", "Mail");
        assert_eq!(desk.fake.number(), left_out);
        assert_eq!(desk.read().as_deref(), Some("two"));
    }

    #[test]
    fn what_a_new_rule_leaves_out_on_the_second_chance_is_told_once() {
        let desk = desk();
        desk.fake.refuse("read");
        copy(&desk.fake, "secret", "Mail");
        assert_eq!(desk.read(), None);
        assert!(matches!(desk.next(), Done::NotRead(_)));
        desk.fake.refuse_nothing();
        let mut loaded = Settings::load(Path::new("no such folder"));
        loaded.settings.skip_apps = vec!["Mail".into()];
        let strict = Recording::new(&loaded, Arc::new(Lang::new("en", &[])));
        desk.requests.set_recording(Arc::new(strict));
        desk.fake.deliver();
        assert_eq!(desk.read(), None);
        assert!(matches!(desk.next(), Done::NoCopy { rule: Some(_), .. }));
        let reads = desk.fake.reads();
        desk.fake.deliver_again();
        assert_eq!(desk.read(), None);
        assert_eq!(desk.fake.reads(), reads);
    }

    #[test]
    fn everything_new_on_the_clipboard_is_told_with_its_number() {
        let desk = desk();
        let next = || desk.filled.recv_timeout(PATIENCE);
        copy(&desk.fake, "one", "Mail");
        assert_eq!(desk.read().as_deref(), Some("one"));
        assert_eq!(next(), Ok(desk.fake.number()));
        // A rule leaves this one out.
        copy(&desk.fake, "secret", "Vault");
        desk.requests.read();
        assert_eq!(next(), Ok(desk.fake.number()));
        desk.fake.mark_private(vec![Source::default()]);
        desk.requests.read();
        assert_eq!(next(), Ok(desk.fake.number()));
        desk.fake.refuse("read");
        copy(&desk.fake, "two", "Mail");
        desk.requests.read();
        assert_eq!(next(), Ok(desk.fake.number()));
        desk.fake.refuse_nothing();
        desk.fake.deliver();
        assert_eq!(desk.read().as_deref(), Some("two"));
        assert_eq!(next(), Ok(desk.fake.number()));
        // The one refused read and the two copies that nobody wanted.
        let told = desk.done.try_iter();
        assert_eq!(
            told.filter(|done| !matches!(done, Done::Copied { .. }))
                .count(),
            3
        );
        assert!(matches!(desk.paste_from(0), Done::Pasted(..)));
        assert_eq!(next(), Ok(desk.fake.number()));

        // Neither what is there already nor an empty clipboard is new.
        desk.requests.read();
        desk.requests.clear(desk.fake.number());
        desk.requests.read();
        assert!(
            desk.filled
                .recv_timeout(Duration::from_millis(300))
                .is_err()
        );
    }

    #[test]
    fn the_clipboard_is_emptied_only_if_nothing_else_was_copied() {
        let desk = desk();
        copy(&desk.fake, "one", "Mail");
        let old = desk.fake.number();
        copy(&desk.fake, "two", "Mail");
        desk.requests.clear(old);
        assert_eq!(desk.read().as_deref(), Some("two"));
        let number = desk.fake.number();
        desk.fake.keep_busy(3);
        desk.requests.clear(number);
        let emptied = loop {
            if let Done::NoCopy {
                own: true, change, ..
            } = desk.next_of_all()
            {
                break change;
            }
        };
        assert_eq!(emptied, number + 1);
        copy(&desk.fake, "three", "Mail");
        desk.fake.keep_busy(100);
        desk.requests.clear(number + 2);
        assert!(matches!(desk.next(), Done::NotCleared(_)));
        assert_eq!(desk.fake.number(), number + 2);
    }

    #[test]
    fn a_clearing_that_comes_during_a_pause_waits_for_its_end() {
        let desk = desk();
        copy(&desk.fake, "one", "Mail");
        desk.read();
        let number = desk.fake.number();
        assert_eq!(desk.filled.recv_timeout(PATIENCE), Ok(number));
        desk.requests.pause();
        desk.requests.clear(number);
        assert_eq!(desk.filled.recv_timeout(PATIENCE), Ok(number));
        assert_eq!(desk.fake.number(), number);
        // It is gone, so it does not take the place of a newer one.
        copy(&desk.fake, "two", "Mail");
        desk.requests.clear(number);
        assert!(
            desk.filled
                .recv_timeout(Duration::from_millis(300))
                .is_err()
        );
    }

    const MINUTE: Duration = Duration::from_secs(60);

    fn skip(desk: &Desk) {
        let until = SystemTime::now() + MINUTE;
        desk.requests.skip_next(desk.fake.number(), until);
    }

    fn was_skipped(desk: &Desk) -> bool {
        let done: Vec<Done> = desk.done.try_iter().collect();
        done.iter().any(|done| matches!(done, Done::Skipped))
    }

    #[test]
    fn skip_next_skips_one() {
        let desk = desk();
        // Its event comes only after the person has asked.
        copy(&desk.fake, "one", "Mail");
        skip(&desk);
        assert_eq!(desk.read().as_deref(), Some("one"));
        // The same copy once more, however its number changes, and our own.
        assert_eq!(desk.read(), None);
        desk.fake.deliver();
        assert_eq!(desk.read(), None);
        assert!(!was_skipped(&desk) && desk.requests.is_skipping());

        copy(&desk.fake, "secret", "Mail");
        assert_eq!(desk.read(), None);
        assert!(was_skipped(&desk) && !desk.requests.is_skipping());
        // Its program has only delivered it now.
        desk.fake.deliver();
        assert_eq!(desk.read(), None);
        copy(&desk.fake, "two", "Notes");
        assert_eq!(desk.read().as_deref(), Some("two"));
    }

    #[test]
    fn our_own_copy_uses_up_no_skip() {
        let desk = desk();
        skip(&desk);
        assert!(matches!(desk.paste_from(0), Done::Pasted(..)));
        assert_eq!(desk.read(), None);
        assert!(desk.requests.is_skipping());
        copy(&desk.fake, "secret", "Mail");
        assert_eq!(desk.read(), None);
        assert!(was_skipped(&desk));
    }

    #[test]
    fn a_copy_that_is_written_twice_is_skipped_as_one() {
        let desk = desk();
        skip(&desk);
        copy(&desk.fake, "secret", "Mail");
        desk.requests.read();
        assert!(matches!(desk.next(), Done::Skipped));
        assert!(matches!(desk.next(), Done::NoCopy { .. }));
        copy(&desk.fake, "secret", "Mail");
        desk.requests.read();
        assert!(matches!(desk.next(), Done::NoCopy { rule: None, .. }));
        // Another program does not take part in it.
        copy(&desk.fake, "one", "Notes");
        assert_eq!(desk.read().as_deref(), Some("one"));
    }

    #[test]
    fn a_copy_that_is_left_out_anyway_uses_up_the_skip() {
        let vault = Source {
            program: Some("Vault".into()),
            ..Source::default()
        };
        let private = |desk: &Desk| desk.fake.mark_private(vec![vault.clone()]);
        let by_a_rule = |desk: &Desk| copy(&desk.fake, "secret", "Vault");
        let ways: [&dyn Fn(&Desk); 2] = [&private, &by_a_rule];
        for copies in ways {
            let desk = desk();
            skip(&desk);
            copies(&desk);
            desk.requests.read();
            assert!(matches!(desk.next(), Done::Skipped));
            assert!(matches!(desk.next(), Done::NoCopy { rule: None, .. }));
            copy(&desk.fake, "one", "Mail");
            assert_eq!(desk.read().as_deref(), Some("one"));
        }
    }

    #[test]
    fn a_skip_is_over_after_its_time_even_if_nobody_has_ended_it() {
        let desk = desk();
        desk.requests.skip_next(0, SystemTime::now());
        copy(&desk.fake, "one", "Mail");
        assert_eq!(desk.read().as_deref(), Some("one"));
        skip(&desk);
        desk.requests.stop_skipping();
        copy(&desk.fake, "two", "Mail");
        assert_eq!(desk.read().as_deref(), Some("two"));
    }

    #[test]
    fn asking_again_does_not_let_a_copy_in_that_is_on_its_way() {
        let desk = desk();
        skip(&desk);
        copy(&desk.fake, "secret", "Mail");
        skip(&desk);
        assert_eq!(desk.read(), None);
        assert!(was_skipped(&desk) && !desk.requests.is_skipping());
        // Over is over, whatever was copied since.
        desk.requests
            .skip_next(desk.fake.number(), SystemTime::now());
        copy(&desk.fake, "one", "Notes");
        assert_eq!(desk.read().as_deref(), Some("one"));
        skip(&desk);
        assert_eq!(desk.read(), None);
        assert!(desk.requests.is_skipping());
    }
}
