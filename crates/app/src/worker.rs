use crate::clipboard::Stored;
use crate::groups_view::Groups;
use crate::health::NotSaved;
use crate::listing::{Head, Listing, Rest, Sought, Wanted, list};
use crate::log;
use crate::notice_queue::Cause;
use crate::preview::{Picture, Preview, hidden_line};
use crate::recording::{Judged, Recording};
use crate::settings::Settings;
use crate::tidy::{self, Chore, Tidy};
use crate::view::Call;
use hoardling_core::{
    Added, Capture, CleanUp, ClipId, Error, Format, GroupId, Kind, Limits, Origin, Source, Store,
};
use hoardling_sys::{Copied, may_be_same_program};
use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};
use std::{io, mem};

/// The worker tidies up after this long without a job.
const IDLE: Duration = Duration::from_secs(30);
// The most that one step of the store gives back.
const PAGES_AT_ONCE: u32 = 256;
/// A copy is kept this long while another program locks the history.
const KEEP_TRYING: Duration = Duration::from_secs(60);
const TRY_AGAIN: Duration = Duration::from_millis(250);
/// What may be kept meanwhile, which is as much as the largest copy that Windows hands over.
/// Less in tests, where a build without optimisation needs many seconds to hash so much.
const MOST_UNSAVED: usize = if cfg!(test) { 2 << 20 } else { 128 << 20 };
/// How often the worker looks whether the work on the closed history is done.
const LOOK_AGAIN: Duration = Duration::from_millis(20);
/// The end of the session leaves 4 seconds for everything.
const CLEAR_WITHIN: Duration = Duration::from_secs(2);
const STEP_PAUSE: Duration = Duration::from_millis(5);
const NOT_OPEN: &str = "the history is not open";
const LOCKED: &str = "This was not done, because another program locks the history. Try it again.";
pub(crate) const GONE: &str = "That clip is no longer there.";
/// For the log, since nobody can be told any more.
pub const ENDED_EARLY: &str = "Hoardling ended while work on the history was still going on. The last copies and changes may be lost.";

/// Nobody but the worker has the history open while this runs. It gives the history to go on with,
/// or none when that one has to stay closed. A panic in it ends the released Hoardling at once, and so
/// can the computer: at every moment it has to leave a history that opens at the next start.
pub type Reopening = Box<dyn FnOnce() -> (Option<Store>, Call) + Send>;

/// The work of `Job::Group`. It also says whether it has changed the history.
pub type GroupWork = Box<dyn FnOnce(&mut Store, &mut Option<GroupId>) -> (Call, bool) + Send>;

/// It gets `None` while the history is not open.
pub type Look = Box<dyn FnOnce(Option<&Store>) -> Call + Send>;

/// How long after its copy a program can copy it once more and mark it as private then.
pub(crate) const MARK_WAIT: Duration = Duration::from_millis(500);
/// The mark itself can come later than that, since the clipboard may have to be read once more for it.
const SETTLED: Duration = Duration::from_millis(1500);

/// What a clip held when it was read for a paste after which it goes for good.
pub struct Wipe {
    pub(crate) id: ClipId,
    pub(crate) hash: [u8; 32],
}

pub enum Job {
    /// With the rules that it was read with, and when that was.
    Capture(Box<Copied>, Arc<Recording>, Instant),
    /// A program has marked what is on the clipboard now as private. With that program, and when we
    /// saw it. New clips from right before that can be the same copy, so they are removed. With a
    /// number it is only the clip of the copy with that number, however old it is.
    MarkedPrivate(Box<Source>, Instant, Option<i64>),
    /// Only the newest list that is waiting is made. The answer carries its ticket.
    List {
        wanted: Wanted,
        ticket: u64,
    },
    Preview {
        id: ClipId,
        /// What an image can fill, in pixels.
        room: (u32, u32),
        sought: Option<Arc<Sought>>,
    },
    /// For a row of the list. Every other job goes before it, and it is left out once nobody holds
    /// `wanted` any more.
    Picture {
        id: ClipId,
        scale: f32,
        wanted: Weak<()>,
    },
    /// For the thread of the clipboard, which waits for the clip.
    Fetch {
        id: ClipId,
        to: Sender<Result<Stored, String>>,
    },
    /// These were pasted or typed, in this order.
    Used(Vec<ClipId>),
    /// A clip that goes after one paste was pasted.
    Pasted(Wipe),
    Delete(Vec<ClipId>),
    /// New clips of texts that a tool made from the clip `from`, the first one on top.
    Make {
        from: ClipId,
        texts: Vec<String>,
        recording: Arc<Recording>,
    },
    /// Applies the limits now instead of at the next idle moment.
    Expire,
    /// Gets what no undo can bring back out of the file now. Follows work that called
    /// `Store::delete_now` or `Store::end_undo`, or the text stays in the file for a while.
    Purge,
    /// Gets what is deleted for good out of the file now and gives its space back to the disk. What it
    /// looks up afterwards is only done if the file could be cleaned up. Otherwise the reason is told.
    Compact(Look),
    /// Work that one part of the app brings along. What it gives back is called on the UI thread. It
    /// holds up every other job, copies too, and nothing limits what waits behind it. So work of more than
    /// a second belongs into `Reopen` or into steps that send the next one. A panic in it ends the released
    /// Hoardling at once.
    With(Box<dyn FnOnce(&mut Store) -> Call + Send>),
    /// `With` for the groups. It can also read and change the group that new copies go into.
    Group(GroupWork),
    /// Work that only looks, for a page that wants to know something. Unlike `With` it does not count as a
    /// change: a page that asks again after each `Changed` would never come to rest.
    Read(Look),
    /// The job in it, for a page that waits until it is done. If the job was refused, mostly because the
    /// history is not open, the reason is told and then this is called on the UI thread.
    OrElse(Box<Job>, Call),
    /// Closes the history, does the work on a thread of its own and goes on with the history that
    /// comes out of it. Copies wait for that one.
    Reopen(Reopening),
    /// The job in it, once no copy waits to be saved or removed and the last new one is too old to be
    /// marked as private. For work that writes the clips into another file, where nobody would find such
    /// a copy again. Other jobs go first meanwhile. After a minute it is refused, a `Read` with `None`.
    /// It goes around `OrElse`, not into it.
    Settled(Box<Job>),
    /// The person has changed them.
    Settings(Box<Settings>),
    /// The person quits or the session ends. Without it before `Stop` another copy of Hoardling goes on
    /// with this history, so nothing in it is cleared.
    Quitting,
    /// Whatever was sent before this is still done.
    Stop,
}

pub enum Reply {
    Rows {
        ticket: u64,
        listing: Listing,
    },
    /// Of the rows from this one on, for a list that came without them.
    Heads {
        ticket: u64,
        from: usize,
        heads: Vec<Option<Head>>,
    },
    /// The list with this ticket could not be made.
    NoRows {
        ticket: u64,
        why: String,
    },
    Preview(ClipId, Preview),
    /// `None` when the clip is no image after all.
    Picture(ClipId, Option<Picture>),
    /// The history is not what the last rows showed.
    Changed,
    /// The same, because a copy was saved.
    Saved,
    /// What `Store::is_damaged` says of the history now. Only news: it is not damaged until then.
    Damaged(bool),
    /// What `With` and `Reopen` came to.
    Then(Call),
    /// Something else to say, mostly that it went wrong. One plain sentence without anything out of
    /// a clip, like the other one. It can name a rule, so it never goes into the log.
    Problem(Cause, String),
    /// Every private copy that could not be removed is gone after all.
    PrivateRemoved,
    /// The same, for copies that are lost.
    NotSaved(NotSaved, String),
    /// A copy is lost, because the history is closed and nothing is at work on it.
    NoHistory,
    /// The database is closed and nothing follows.
    Stopped,
}

/// Starts the thread that owns the database. `reply` is called on that thread.
pub fn spawn(
    store: Store,
    settings: &Settings,
    reply: impl Fn(Reply) + Send + 'static,
) -> io::Result<Sender<Job>> {
    spawn_with(store, settings, Pace::default(), reply)
}

/// How long the worker waits for what. Only tests change it.
struct Pace {
    idle: Duration,
    keep_trying: Duration,
    undo: Duration,
}

impl Default for Pace {
    fn default() -> Pace {
        Pace {
            idle: IDLE,
            keep_trying: KEEP_TRYING,
            undo: tidy::UNDO,
        }
    }
}

fn spawn_with(
    store: Store,
    settings: &Settings,
    pace: Pace,
    reply: impl Fn(Reply) + Send + 'static,
) -> io::Result<Sender<Job>> {
    let mut worker = Worker {
        store: None,
        at_work: None,
        reply,
        tidy: new_tidy(&pace, settings),
        compacted: None,
        told_of_damage: false,
        damaged: false,
        undo_ended: None,
        expired_until: i64::MIN,
        unsaved: VecDeque::new(),
        not_kept: 0,
        fresh: Vec::new(),
        unwanted: Vec::new(),
        returned: Vec::new(),
        stuck: Vec::new(),
        pasted: Vec::new(),
        at_closing: Vec::new(),
        try_at: None,
        rest: None,
        pictures: Vec::new(),
        pace,
        settings: settings.clone(),
        collects: None,
        quits: false,
    };
    let (jobs, queue) = mpsc::channel();
    thread::Builder::new()
        .name("history".into())
        .spawn(move || {
            worker.go_on_with(store);
            worker.run(&queue);
        })?;
    Ok(jobs)
}

fn new_tidy(pace: &Pace, settings: &Settings) -> Tidy {
    Tidy::new(
        pace.idle,
        pace.undo,
        has_age_limit(settings),
        Instant::now(),
    )
}

struct Work {
    done: JoinHandle<(Option<Store>, Call)>,
    /// The history was open before it. If it was locked, nothing is recorded, and a password that
    /// was copied to open it must not be the first clip in it.
    keeps_copies: bool,
}

struct Worker<F> {
    /// `None` while there is work on it, and while it is locked or cannot be opened.
    store: Option<Store>,
    at_work: Option<Work>,
    reply: F,
    tidy: Tidy,
    /// What somebody wants to know once the file is cleaned up.
    compacted: Option<Look>,
    told_of_damage: bool,
    /// What the last `Reply::Damaged` said.
    damaged: bool,
    /// What the history before had given up for good. `None` for the first one of a run.
    undo_ended: Option<i64>,
    /// The time of the last expiry by the clock.
    expired_until: i64,
    /// The copies that are not in the history yet.
    unsaved: VecDeque<Unsaved>,
    /// How many there was no room for while the history was closed.
    not_kept: usize,
    /// The new clips that can still be marked as private.
    fresh: Vec<Fresh>,
    /// Those that were, until they are removed.
    unwanted: Vec<ClipId>,
    /// Those that were, but that the person had deleted before the copy brought them back. They are
    /// deleted again, so an undo still finds them.
    returned: Vec<ClipId>,
    /// Private copies that could not be removed and are still stored.
    stuck: Vec<ClipId>,
    /// Those that go because they were pasted, until they are removed.
    pasted: Vec<Wipe>,
    /// When the new clips were last used, as the history was closed. In another history the same
    /// numbers stand for other clips.
    at_closing: Vec<(ClipId, i64)>,
    try_at: Option<Instant>,
    /// What the newest list came without.
    rest: Option<Rest>,
    pictures: Vec<WaitingPicture>,
    pace: Pace,
    settings: Settings,
    /// New copies go into this group. It is kept by id, because two groups can have one path.
    collects: Option<GroupId>,
    /// See `Job::Quitting`.
    quits: bool,
}

struct WaitingPicture {
    id: ClipId,
    scale: f32,
    wanted: Weak<()>,
}

struct Fresh {
    id: ClipId,
    was_deleted: bool,
    made: Made,
}

/// The programs that can have made a copy, and when we read it.
#[derive(Clone)]
struct Made {
    by: Vec<Source>,
    at: Instant,
    /// As in `Copied`.
    number: i64,
    /// Clips with the same one are the same clip.
    hash: [u8; 32],
}

impl Made {
    fn is_right_before(&self, marked: &Source, at: Instant) -> bool {
        at.saturating_duration_since(self.at) <= MARK_WAIT
            && self
                .by
                .iter()
                .any(|source| may_be_same_program(source, marked))
    }
}

struct Unsaved {
    clip: Capture,
    made: Made,
    /// What to say once it is saved.
    remarks: Vec<String>,
    try_until: Instant,
}

impl<F: Fn(Reply)> Worker<F> {
    fn run(mut self, queue: &Receiver<Job>) {
        let mut waiting = VecDeque::new();
        let mut held = VecDeque::new();
        loop {
            self.look_for_stuck();
            waiting.extend(queue.try_iter());
            if self.at_work.as_ref().is_some_and(|w| w.done.is_finished()) {
                self.end_work();
            }
            let next_job = waiting.pop_front();
            let Some(job) = next_job.or_else(|| self.settled(&mut held)) else {
                let waits = || {
                    waiting.extend(queue.try_iter());
                    !waiting.iter().all(is_picture)
                };
                if self.catch_up(waits) {
                    continue;
                }
                let mut due = self.due();
                if !held.is_empty() {
                    let look = Instant::now() + LOOK_AGAIN;
                    due = Some(due.map_or(look, |at| at.min(look)));
                }
                match next(queue, due) {
                    Ok(job) => waiting.push_back(job),
                    Err(RecvTimeoutError::Timeout) if self.store.is_none() => {}
                    // It only looked after a job that is held.
                    Err(RecvTimeoutError::Timeout)
                        if !held.is_empty() && self.due().is_none_or(|at| at > Instant::now()) => {}
                    Err(RecvTimeoutError::Timeout) => match self.try_at {
                        Some(at) if at <= Instant::now() => self.save(),
                        _ => self.tidy_up(),
                    },
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                continue;
            };
            if is_outdated(&job, &waiting) {
                continue;
            }
            if let Job::Settled(job) = job {
                held.push_back((*job, Instant::now()));
                continue;
            }
            let (job, or_else) = match job {
                Job::OrElse(job, call) => (*job, Some(call)),
                job => (job, None),
            };
            let now = Instant::now();
            match job {
                Job::Stop => break,
                Job::Delete(_) => self.tidy.clips_deleted(now),
                Job::Expire => self.tidy.apply_limits(now),
                Job::Purge => self.tidy.purge_now(now),
                _ => self.tidy.disturbed(now),
            }
            if let Job::Preview { id, room, sought } = job {
                let waits = || {
                    waiting.extend(queue.try_iter());
                    !waiting.iter().all(is_picture)
                };
                let made = self.preview(id, room, sought.as_deref(), waits);
                if !made && !waiting.iter().any(is_preview) {
                    waiting.push_back(Job::Preview { id, room, sought });
                }
                continue;
            }
            if let Err(why) = self.work(job) {
                (self.reply)(Reply::Problem(Cause::HistoryTrouble, why));
                if let Some(call) = or_else {
                    (self.reply)(Reply::Then(call));
                }
            }
        }
        self.end_work();
        self.save_the_rest();
        if self.quits && self.settings.clear_on_quit {
            self.clear_the_history();
        }
        drop(self.store);
        // Such as the next step of longer work, which did not know of the end.
        waiting.extend(queue.try_iter());
        if waiting
            .iter()
            .chain(held.iter().map(|(job, _)| job))
            .any(is_missed)
        {
            log::note("history", ENDED_EARLY);
        }
        (self.reply)(Reply::Stopped);
    }

    /// The first job that is held, if it can be done now.
    fn settled(&self, held: &mut VecDeque<(Job, Instant)>) -> Option<Job> {
        let (_, since) = held.front()?;
        let is_old = |one: &Fresh| one.made.at.elapsed() >= SETTLED;
        let is_at_rest = self.store.is_none()
            || self.unsaved.is_empty()
                && self.unwanted.is_empty()
                && self.returned.is_empty()
                && self.pasted.is_empty()
                && self.fresh.iter().all(is_old);
        if self.at_work.is_none() && is_at_rest {
            return held.pop_front().map(|(job, _)| job);
        }
        if since.elapsed() >= self.pace.keep_trying
            && let Some((job, _)) = held.pop_front()
        {
            self.refuse(job);
        }
        None
    }

    fn refuse(&self, job: Job) {
        (self.reply)(match job {
            Job::OrElse(job, call) => {
                self.refuse(*job);
                Reply::Then(call)
            }
            Job::Read(look) => Reply::Then(look(None)),
            _ => Reply::Problem(Cause::HistoryTrouble, LOCKED.into()),
        });
    }

    /// When it has to look after something without a job.
    fn due(&mut self) -> Option<Instant> {
        if self.at_work.is_some() {
            return Some(Instant::now() + LOOK_AGAIN);
        }
        self.look_for_own_times();
        self.store.as_ref()?;
        let tidy_at = self.tidy.due().map(|(_, at)| at);
        self.try_at.into_iter().chain(tidy_at).min()
    }

    fn go_on_with(&mut self, mut store: Store) {
        store.set_max_clip_bytes(max_clip_bytes(&self.settings));
        // The copies that wait are newer than a clearing before this.
        store.take_cleared();
        match self.undo_ended {
            Some(ended) => store.end_undo_until(ended),
            // What earlier runs deleted is not brought back. If this fails, the purge that comes next
            // leaves the newest of it, and another one follows.
            None => drop(store.end_undo()),
        }
        let known = mem::take(&mut self.at_closing);
        let is_same =
            |id| matches!(store.row(id), Ok(Some(row)) if known.contains(&(id, row.used_at)));
        self.fresh.retain(|one| is_same(one.id));
        self.unwanted.retain(|id| is_same(*id));
        self.returned.retain(|id| is_same(*id));
        // In another history it stays said: the file that has the copy was not looked at.
        self.stuck.retain(|id| is_same(*id));
        self.pasted.retain(|wipe| is_same(wipe.id));
        self.store = Some(store);
        self.find_collects();
        self.told_of_damage = false;
        // What stopped the clean-up of the one before does not have to stop this one.
        self.tidy = new_tidy(&self.pace, &self.settings);
        self.look_for_damage();
    }

    fn look_for_damage(&mut self) {
        // An error is no answer.
        let damaged = self.store.as_ref().map(Store::is_damaged);
        if let Some(Ok(damaged)) = damaged
            && mem::replace(&mut self.damaged, damaged) != damaged
        {
            (self.reply)(Reply::Damaged(damaged));
        }
    }

    // The one that is held stays, if the setting still names it.
    fn find_collects(&mut self) {
        let Some(store) = &self.store else { return };
        let path = &self.settings.active_group;
        if path.is_empty() {
            self.collects = None;
        } else if let Ok(groups) = store.groups() {
            let groups = Groups::new(groups, "");
            if self.collects.is_none_or(|id| groups.path(id) != *path) {
                self.collects = groups.find(path);
            }
        }
    }

    fn begin_work(&mut self, work: Reopening) -> Result<(), String> {
        if self.at_work.is_some() {
            return Err(not_done());
        }
        let unwanted = self.remove_unwanted().map(|e| (still_there(&e), e));
        let pasted = self.remove_pasted().map(|e| (not_wiped(&e), e));
        for (problem, e) in unwanted.into_iter().chain(pasted) {
            // The work would find the private copy, and a backup would keep it for good.
            if e.is_locked() {
                // The window has already taken the clips away.
                (self.reply)(Reply::Changed);
                return Err("This was not done, because another program locks the history and a private copy is still in it. Try it again.".into());
            }
            // This can last until the next start, and no backup at all would be worse.
            (self.reply)(problem);
        }
        if let Some(store) = &self.store {
            let new = self.fresh.iter().map(|one| one.id);
            let marked = self
                .unwanted
                .iter()
                .chain(&self.returned)
                .chain(&self.stuck)
                .chain(self.pasted.iter().map(|wipe| &wipe.id));
            let marked = marked.copied();
            let used_at = |id| Some((id, store.row(id).ok()??.used_at));
            self.at_closing = new.chain(marked).filter_map(used_at).collect();
        }
        let store = self.store.take();
        // The numbers in it may belong to other clips afterwards.
        self.rest = None;
        self.undo_ended = store.as_ref().map(Store::undo_ended).or(self.undo_ended);
        let keeps_copies = store.is_some() || !self.unsaved.is_empty();
        let thread = thread::Builder::new().name("history-work".into());
        let done = thread.spawn(move || {
            drop(store);
            work()
        });
        // Without the thread the history is closed all the same.
        let done = done.map_err(|e| format!("The history is closed now: {e}"))?;
        self.at_work = Some(Work { done, keeps_copies });
        Ok(())
    }

    /// Waits for the work on the history, if there is any.
    fn end_work(&mut self) {
        let Some(work) = self.at_work.take() else {
            return;
        };
        match work.done.join() {
            Ok((store, call)) => {
                if let Some(store) = store {
                    self.go_on_with(store);
                    self.look_for_deleted();
                }
                (self.reply)(Reply::Then(call));
            }
            // Only without `panic = "abort"`, as in the tests.
            Err(_) => {
                let why = "The work on the history broke off, so the history is closed until Hoardling starts again";
                (self.reply)(Reply::Problem(Cause::HistoryClosed, why.into()));
            }
        }
        (self.reply)(Reply::Changed);
        let until = Instant::now() + self.pace.keep_trying;
        for one in &mut self.unsaved {
            one.try_until = until;
        }
        match (&self.store, self.unsaved.len()) {
            (Some(_), _) => self.save(),
            (None, 0) => {}
            (None, n) => (self.reply)(Reply::Problem(
                Cause::HistoryClosed,
                format!("The history is not open. Copies that wait for it: {n}"),
            )),
        }
        let not_kept = mem::take(&mut self.not_kept);
        if not_kept > 0 {
            let lost = format!(
                "While the history was closed too much was copied to keep it all. Copies that are lost: {not_kept}"
            );
            // At the end nobody hears the reply.
            log::note("history", &lost);
            (self.reply)(Reply::NotSaved(NotSaved::Other, lost));
        }
    }

    fn work(&mut self, job: Job) -> Result<(), String> {
        match job {
            Job::Capture(copied, recording, at) => {
                let by = copied.sources().cloned().collect();
                let number = copied.number;
                let name = copied.source.program.clone();
                match recording.judge(*copied) {
                    Judged::Save(clip, remarks) => {
                        let app = clip.source_app.clone();
                        let made = Made {
                            by,
                            at,
                            number,
                            hash: clip.hash(),
                        };
                        self.capture(clip, remarks, made);
                        self.name(app, name);
                    }
                    Judged::LeftOut(why) => self.say(why),
                }
                Ok(())
            }
            Job::MarkedPrivate(source, at, number) => {
                let is_it = |made: &Made| match number {
                    Some(number) => made.number == number,
                    None => made.is_right_before(&source, at),
                };
                self.unsaved.retain(|one| !is_it(&one.made));
                for one in self.fresh.extract_if(.., |one| is_it(&one.made)) {
                    if one.was_deleted {
                        self.returned.push(one.id);
                    } else {
                        self.unwanted.push(one.id);
                    }
                }
                self.save();
                Ok(())
            }
            Job::List { wanted, ticket } => {
                let store = self.store.as_ref().ok_or("The history is not open");
                let listed = store
                    .map_err(String::from)
                    .and_then(|store| list(store, &wanted, ticket));
                self.rest = None;
                (self.reply)(match listed {
                    Ok((mut listing, rest)) => {
                        if self.settings.hide_text {
                            hide(&mut listing);
                        } else {
                            self.rest = rest;
                        }
                        Reply::Rows { ticket, listing }
                    }
                    Err(why) => Reply::NoRows { ticket, why },
                });
                Ok(())
            }
            Job::Picture { id, scale, wanted } => {
                self.pictures.push(WaitingPicture { id, scale, wanted });
                Ok(())
            }
            Job::Fetch { id, to } => {
                // Whoever has stopped waiting has said so already.
                let _ = to.send(self.read(id));
                Ok(())
            }
            Job::Used(ids) => self.move_up(&ids),
            Job::Pasted(wipe) => {
                self.pasted.push(wipe);
                self.save();
                Ok(())
            }
            Job::Delete(ids) => {
                let deleted = self.store.as_mut().map(|store| store.delete(&ids));
                // Also when it failed: the window has already taken the rows away.
                (self.reply)(Reply::Changed);
                deleted.ok_or_else(not_done)?.map(drop).map_err(text)
            }
            Job::Make {
                from,
                texts,
                recording,
            } => self.make(from, texts, &recording),
            Job::With(work) => {
                // It may be about the last copy. That waits for another program as long as the work does: a
                // clearing would throw it away, and no undo could bring it back.
                self.save_by(|store, clip, _| store.add(clip));
                let store = self.store.as_mut().ok_or_else(not_done)?;
                let call = work(store);
                if store.take_cleared() {
                    self.unsaved.clear();
                }
                // It does not say what it did.
                self.look_for_deleted();
                self.tidy.apply_limits(Instant::now() + self.pace.idle);
                (self.reply)(Reply::Then(call));
                Ok(())
            }
            Job::Group(work) => {
                // A copy from before belongs to the group that was chosen then.
                self.save();
                let store = self.store.as_mut().ok_or_else(not_done)?;
                let (call, changed) = work(store, &mut self.collects);
                // A look must not plan a clean-up, which would report a change and cause the
                // next look.
                if changed {
                    self.look_for_deleted();
                    self.tidy.apply_limits(Instant::now() + self.pace.idle);
                }
                (self.reply)(Reply::Then(call));
                Ok(())
            }
            Job::Read(work) => {
                if self.store.is_none() {
                    (self.reply)(Reply::Problem(Cause::HistoryTrouble, not_done()));
                }
                (self.reply)(Reply::Then(work(self.store.as_ref())));
                Ok(())
            }
            Job::Compact(then) => {
                if self.store.is_none() {
                    return Err(not_done());
                }
                // Begins with this work, also after an earlier clean-up that failed.
                self.tidy = new_tidy(&self.pace, &self.settings);
                self.look_for_deleted();
                self.told_of_damage = false;
                self.compacted = Some(then);
                Ok(())
            }
            Job::Reopen(work) => self.begin_work(work),
            Job::Quitting => {
                self.quits = true;
                Ok(())
            }
            Job::Settings(settings) => {
                if let Some(store) = &mut self.store {
                    store.set_max_clip_bytes(max_clip_bytes(&settings));
                }
                self.tidy
                    .limits_changed(has_age_limit(&settings), Instant::now());
                let collects_other = self.settings.active_group != settings.active_group;
                self.settings = *settings;
                if collects_other {
                    self.find_collects();
                }
                Ok(())
            }
            // `run` has dealt with these.
            Job::Preview { .. }
            | Job::Expire
            | Job::Purge
            | Job::OrElse(..)
            | Job::Settled(_)
            | Job::Stop => Ok(()),
        }
    }

    /// `false` when it was left for something that `waits`. It has to be made after that.
    fn preview(
        &self,
        id: ClipId,
        room: (u32, u32),
        sought: Option<&Sought>,
        waits: impl FnMut() -> bool,
    ) -> bool {
        let Some(store) = &self.store else {
            return true;
        };
        let preview = match store.formats(id) {
            Ok(formats) => Preview::of(formats, room, waits),
            Err(e) => {
                (self.reply)(Reply::Problem(Cause::HistoryTrouble, e.to_string()));
                return true;
            }
        };
        let made = preview.is_some();
        if let Some(mut preview) = preview {
            if self.settings.hide_text {
                let row = store.row(id).ok().flatten();
                preview = row.map_or_else(Preview::default, |row| preview.hidden(&row));
            } else if let Some(sought) = sought {
                sought.mark(&mut preview);
            }
            (self.reply)(Reply::Preview(id, preview));
        }
        made
    }

    /// Does one piece of what the list can wait for, until a job `waits`. `false` when nothing is left.
    fn catch_up(&mut self, mut waits: impl FnMut() -> bool) -> bool {
        let Some(store) = &self.store else {
            return false;
        };
        if let Some(rest) = &mut self.rest {
            let from = rest.from;
            let heads = rest.read(store, waits);
            let ticket = rest.ticket;
            if rest.is_done() {
                self.rest = None;
            }
            (self.reply)(Reply::Heads {
                ticket,
                from,
                heads,
            });
            return true;
        }
        // The newest first, since the rows of the others may have left the screen.
        let Some(next) = self.pictures.pop() else {
            return false;
        };
        let mut waited = false;
        let stop = || {
            waited = waits();
            waited || next.wanted.strong_count() == 0
        };
        let png = store.head(next.id, Kind::Image, usize::MAX);
        let png = png
            .ok()
            .flatten()
            .filter(|_| next.wanted.strong_count() > 0);
        let picture = png.and_then(|png| Picture::of(&png, next.scale, stop));
        if waited {
            self.pictures.push(next);
        } else {
            (self.reply)(Reply::Picture(next.id, picture));
        }
        true
    }

    fn say(&self, sentences: impl IntoIterator<Item = String>) {
        for sentence in sentences {
            (self.reply)(Reply::Problem(Cause::CopyLeftOut, sentence));
        }
    }

    fn capture(&mut self, clip: Capture, remarks: Vec<String>, made: Made) {
        // A program can take several steps for one copy, and it marks what the last one left.
        let saved = self.fresh.iter_mut().map(|one| &mut one.made);
        let waiting = self.unsaved.iter_mut().map(|one| &mut one.made);
        for earlier in saved.chain(waiting).filter(|one| one.hash == made.hash) {
            let is_step = |source| earlier.is_right_before(source, made.at);
            if made.by.iter().any(is_step) {
                earlier.at = made.at;
                earlier.number = made.number;
            }
        }
        let keeps = self.at_work.as_ref().is_some_and(|w| w.keeps_copies);
        if self.store.is_none() && !keeps {
            return (self.reply)(Reply::NoHistory);
        }
        let size = |clip: &Capture| clip.formats.iter().map(|f| f.data.len()).sum::<usize>();
        let unsaved: usize = self.unsaved.iter().map(|one| size(&one.clip)).sum();
        if unsaved > 0 && unsaved + size(&clip) > MOST_UNSAVED {
            if keeps {
                self.not_kept += 1;
                return;
            }
            let problem = "The last copy was not saved: another program locks the history, and too much is waiting for it";
            return (self.reply)(Reply::NotSaved(NotSaved::Locked, problem.into()));
        }
        self.unsaved.push_back(Unsaved {
            clip,
            made,
            remarks,
            try_until: Instant::now() + self.pace.keep_trying,
        });
        self.save();
    }

    // Each text is checked here, since a thousand of them take a while.
    fn make(
        &mut self,
        from: ClipId,
        texts: Vec<String>,
        recording: &Recording,
    ) -> Result<(), String> {
        self.save_by(|store, clip, _| store.add(clip));
        let store = self.store.as_mut().ok_or_else(not_done)?;
        // A mark may have taken the source out since its text was read.
        if self.unwanted.contains(&from)
            || self.returned.contains(&from)
            || store.formats(from).map_err(text)?.is_empty()
        {
            return Ok(());
        }
        // While a mark can still take the source out, it takes these with it.
        let source = self.fresh.iter().find(|one| one.id == from);
        let marked = source.map(|one| one.made.clone());
        let at = now_ms();
        let (mut why, mut failed) = (None, None);
        for (n, made) in texts.into_iter().rev().enumerate() {
            if let Err(reason) = recording.judge_text(&made) {
                why = why.or(reason);
                continue;
            }
            let added = store.add_made(&Capture {
                formats: vec![Format {
                    name: "text/plain".into(),
                    data: made.into_bytes(),
                }],
                source_app: None,
                // Apart, so that their order holds.
                at: at + n as i64,
                origin: Default::default(),
            });
            match added {
                Ok(added) => {
                    if let (Some(made), Added::New(id) | Added::Restored(id)) = (&marked, added) {
                        self.fresh.push(Fresh {
                            id,
                            was_deleted: matches!(added, Added::Restored(_)),
                            made: made.clone(),
                        });
                    }
                    self.tidy.clip_added(Instant::now());
                }
                Err(e) => failed = Some(recording.not_saved(&e.to_string())),
            }
        }
        self.tidy.apply_limits(Instant::now() + self.pace.idle);
        self.say(why);
        self.say(failed);
        (self.reply)(Reply::Changed);
        Ok(())
    }

    // On a Mac the history knows an app by its identifier. If this fails, the next copy brings the
    // name again.
    fn name(&mut self, app: Option<String>, name: Option<String>) {
        if let (Some(store), Some(app), Some(name)) = (&mut self.store, app, name)
            && app != name
            // Nor would another program that locks the file let this in.
            && self.unsaved.is_empty()
        {
            let _ = store.set_app_name(&app, &name);
        }
    }

    // Fails at once while another program writes.
    fn save(&mut self) {
        self.save_by(Store::try_add);
    }

    // Goes in order, so that the last copy ends up on top.
    fn save_by(&mut self, add: fn(&mut Store, &Capture, &[u8; 32]) -> Result<Added, Error>) {
        self.try_at = None;
        self.remove_unwanted();
        self.remove_pasted();
        let Some(store) = &mut self.store else {
            return;
        };
        let mut failed = false;
        while let Some(next) = self.unsaved.pop_front() {
            let added = add(store, &next.clip, &next.made.hash);
            if added.as_ref().is_err_and(Error::may_pass) && Instant::now() < next.try_until {
                self.try_at = Some(Instant::now() + TRY_AGAIN);
                self.unsaved.push_front(next);
                break;
            }
            self.tidy.clip_added(Instant::now());
            if let Ok(Added::Moved(id) | Added::Restored(id)) = added {
                // This copy has not been pasted yet, and the clip still has its mark.
                self.pasted.retain(|wipe| wipe.id != id);
            }
            if let Ok(Added::New(id) | Added::Restored(id)) = added {
                let now = next.made.at;
                self.fresh
                    .retain(|one| now.saturating_duration_since(one.made.at) <= MARK_WAIT);
                self.fresh.push(Fresh {
                    id,
                    was_deleted: matches!(added, Ok(Added::Restored(_))),
                    made: next.made,
                });
            }
            (self.reply)(match added {
                Ok(Added::New(id) | Added::Moved(id) | Added::Restored(id)) => {
                    if let Err(e) = collect(store, id, &mut self.collects) {
                        let why =
                            format!("The last copy was saved, but not put into its group: {e}");
                        (self.reply)(Reply::Problem(Cause::HistoryTrouble, why));
                    }
                    for remark in next.remarks {
                        (self.reply)(Reply::Problem(Cause::CopyLeftOut, remark));
                    }
                    Reply::Saved
                }
                Ok(Added::TooLarge) => Reply::Problem(
                    Cause::CopyNotSaved,
                    format!(
                        "The last copy was larger than {} MB, so it was not saved.",
                        max_clip_mb(&self.settings)
                    ),
                ),
                Err(e) => {
                    failed = true;
                    let why = format!("The last copy was not saved: {e}");
                    Reply::NotSaved(NotSaved::from(&e), why)
                }
            });
        }
        if failed {
            self.look_for_damage();
        }
    }

    // They can be passwords, so it goes on for as long as another program locks the history. Gives
    // back why it has to try again.
    fn remove_unwanted(&mut self) -> Option<Error> {
        if self.unwanted.is_empty() && self.returned.is_empty() {
            return None;
        }
        let store = self.store.as_mut()?;
        let removed = store.try_delete_now(&self.unwanted);
        let removed = removed.and_then(|_| store.try_delete(&self.returned));
        if removed.as_ref().is_err_and(Error::may_pass) {
            self.try_at = Some(Instant::now() + TRY_AGAIN);
            return removed.err();
        }
        if removed.is_err() {
            self.stuck
                .extend(self.unwanted.iter().chain(&self.returned));
        }
        if !mem::take(&mut self.unwanted).is_empty() {
            self.tidy.clips_removed(Instant::now());
        }
        if !mem::take(&mut self.returned).is_empty() {
            self.tidy.clips_deleted(Instant::now());
        }
        (self.reply)(match removed {
            Ok(_) => Reply::Changed,
            Err(e) => still_there(&e),
        });
        None
    }

    /// The same for the clips that go after one paste.
    fn remove_pasted(&mut self) -> Option<Error> {
        let store = self.store.as_mut().filter(|_| !self.pasted.is_empty())?;
        let ids = still_as_pasted(store, &self.pasted);
        let removed = ids.and_then(|ids| store.try_delete_now(&ids));
        if removed.as_ref().is_err_and(Error::may_pass) {
            self.try_at = Some(Instant::now() + TRY_AGAIN);
            return removed.err();
        }
        self.pasted.clear();
        match removed {
            Ok(0) => {}
            Ok(_) => {
                self.tidy.clips_removed(Instant::now());
                (self.reply)(Reply::Changed);
            }
            Err(e) => (self.reply)(not_wiped(&e)),
        }
        None
    }

    fn look_for_stuck(&mut self) {
        let Some(store) = &self.store else { return };
        if self.stuck.is_empty() {
            return;
        }
        self.stuck.retain(|id| store.holds(*id).unwrap_or(true));
        if self.stuck.is_empty() {
            (self.reply)(Reply::PrivateRemoved);
        }
    }

    // Nobody can be told any more.
    fn save_the_rest(&mut self) {
        // The next start brings nothing back.
        self.unwanted.append(&mut self.returned);
        let left = "a private copy was not removed before the end";
        if let Some(store) = &mut self.store {
            let mut remove = || {
                let mut ids = still_as_pasted(store, &self.pasted)?;
                ids.extend(&self.unwanted);
                store.delete_now(&ids)
            };
            let mut removed = remove();
            // For a password it is worth to wait longer than for a copy.
            if removed.as_ref().is_err_and(Error::may_pass) {
                removed = remove();
            }
            if let Err(e) = removed {
                log::note("history", &format!("{left}: {e}"));
            }
        } else if !self.unwanted.is_empty() || !self.pasted.is_empty() {
            log::note("history", &format!("{left}: {NOT_OPEN}"));
        }
        for next in &self.unsaved {
            let saved = match &mut self.store {
                Some(store) => store
                    .add(&next.clip)
                    .and_then(|added| match added {
                        Added::New(id) | Added::Moved(id) | Added::Restored(id) => {
                            collect(store, id, &mut self.collects)
                        }
                        Added::TooLarge => Ok(()),
                    })
                    .map_err(text),
                None => Err(NOT_OPEN.into()),
            };
            if let Err(e) = saved {
                let left = "the last copies were not saved before the end";
                return log::note("history", &format!("{left}: {e}"));
            }
        }
    }

    /// The clips are out of the history after the first step. Whatever text of them there is no time
    /// for goes from the file after the next start.
    fn clear_the_history(&mut self) {
        let Some(store) = &mut self.store else { return };
        let until = Instant::now() + CLEAR_WITHIN;
        match store.clear_for_good() {
            Ok(_) => {}
            Err(e @ Error::Io(_)) => {
                let left =
                    "the history was cleared at the end, but not its copy from before an update";
                log::note("history", &format!("{left}: {e}"));
            }
            Err(e) => {
                let left = "the history was not cleared at the end";
                return log::note("history", &format!("{left}: {e}"));
            }
        }
        let mut is_purged = false;
        while Instant::now() < until {
            let has_more = if is_purged {
                let step = store.compact(PAGES_AT_ONCE);
                step.map(|step| matches!(step, CleanUp::More | CleanUp::Locked))
            } else {
                store.purge_deleted(now_ms())
            };
            match has_more {
                Ok(true) => thread::sleep(STEP_PAUSE),
                Ok(false) if !is_purged => is_purged = true,
                Ok(false) | Err(_) => break,
            }
        }
    }

    fn read(&self, id: ClipId) -> Result<Stored, String> {
        let store = self.store.as_ref().ok_or(NOT_OPEN)?;
        let details = store.details(id).map_err(text)?;
        let mut formats = store.formats(id).map_err(text)?;
        let goes = details.as_ref().is_some_and(|clip| clip.wipe_after_paste);
        Ok(Stored {
            wipe: goes.then(|| Wipe {
                id,
                hash: hash_of(&mut formats),
            }),
            formats,
            template: details.is_some_and(|details| details.template),
        })
    }

    fn move_up(&mut self, ids: &[ClipId]) -> Result<(), String> {
        let Some(store) = self.store.as_mut().filter(|_| self.settings.paste_moves_up) else {
            return Ok(());
        };
        for id in ids {
            store.touch(*id, now_ms()).map_err(text)?;
        }
        (self.reply)(Reply::Changed);
        Ok(())
    }

    // Asked anew before every wait, since any job can have given a clip a time, or taken it away.
    fn look_for_own_times(&mut self) {
        let Some(store) = &self.store else { return };
        let at = store.next_expiry().unwrap_or_default();
        let tried = at.is_some_and(|at| at <= self.expired_until);
        let next = at.map(|at| {
            let left = at.saturating_sub(now_ms()).max(0);
            Instant::now() + Duration::from_millis(left as u64)
        });
        self.tidy.expires_next(next, tried);
    }

    fn look_for_deleted(&mut self) {
        let waiting = self.store.as_ref().map(Store::deleted_waiting);
        if waiting.is_some_and(|clips| clips.is_ok_and(|n| n > 0)) {
            self.tidy.clips_deleted(Instant::now());
        }
    }

    // One short step. The jobs that came in the meantime go before the next one.
    fn tidy_up(&mut self) {
        let Some(store) = &mut self.store else {
            return;
        };
        let Some(chore) = self.tidy.start_step(Instant::now()) else {
            return;
        };
        let more = |left| if left { CleanUp::More } else { CleanUp::Done };
        let step = match chore {
            Chore::Purge => store.purge_deleted(now_ms()).map(more),
            Chore::Expire => {
                self.expired_until = now_ms();
                store
                    .expire(&limits(&self.settings), self.expired_until)
                    .map(more)
            }
            Chore::Compact => store.compact(PAGES_AT_ONCE),
        };
        match step {
            Ok(step) => {
                self.tidy.step_done(step, Instant::now());
                if chore == Chore::Purge
                    && step == CleanUp::Done
                    && store.deleted_waiting().is_ok_and(|left| left > 0)
                {
                    self.tidy.purge_again(Instant::now());
                }
                // It does not say whether it removed any.
                if chore == Chore::Expire && step == CleanUp::Done {
                    (self.reply)(Reply::Changed);
                }
                if step == CleanUp::Damaged {
                    self.compacted = None;
                }
                if chore == Chore::Compact
                    && step == CleanUp::Done
                    && let Some(look) = self.compacted.take()
                {
                    (self.reply)(Reply::Then(look(Some(store))));
                }
                if step == CleanUp::Damaged && !self.told_of_damage {
                    self.told_of_damage = true;
                    let problem = "The file of the history is damaged, so deleted text can stay in it and searches can miss clips.";
                    (self.reply)(Reply::Problem(Cause::HistoryDamaged, problem.into()));
                    self.look_for_damage();
                }
            }
            Err(e) if e.may_pass() => self.tidy.try_later(Instant::now()),
            Err(e) => {
                self.tidy.give_up();
                self.compacted = None;
                let problem = format!("The history could not be cleaned up: {e}");
                (self.reply)(Reply::Problem(Cause::HistoryTrouble, problem));
            }
        }
    }
}

// Into the group for new clips, also a clip that was there and came to the top again. A group
// that another process removed stops the collecting, and the view tells of it.
fn collect(store: &mut Store, id: ClipId, group: &mut Option<GroupId>) -> Result<(), Error> {
    let Some(into) = *group else { return Ok(()) };
    match store.set_group(&[id], Some(into)) {
        Err(Error::Missing) => {
            *group = None;
            Ok(())
        }
        other => other,
    }
}

/// What the clean-up goes by, and so what a count of the clips that would go has to go by.
pub(crate) fn limits(settings: &Settings) -> Limits {
    let kinds = &settings.kind_limits;
    let ages = [
        (Kind::Image, kinds.image),
        (Kind::Files, kinds.files),
        (Kind::Other, kinds.other),
    ];
    Limits {
        max_clips: settings.max_clips,
        max_age_days: settings.max_age_days,
        max_total_bytes: settings.max_history_mb.map(bytes),
        kind_age_days: ages
            .into_iter()
            .filter_map(|(kind, days)| Some((kind, days?)))
            .collect(),
    }
}

fn has_age_limit(settings: &Settings) -> bool {
    let limits = limits(settings);
    limits.max_age_days.is_some() || !limits.kind_age_days.is_empty()
}

/// The next clean-up would delete one that is larger than the whole history may be.
fn max_clip_mb(settings: &Settings) -> u32 {
    let history = settings.max_history_mb.unwrap_or(u32::MAX);
    settings.max_clip_mb.min(history)
}

pub(crate) fn max_clip_bytes(settings: &Settings) -> u64 {
    bytes(max_clip_mb(settings))
}

fn bytes(mb: u32) -> u64 {
    u64::from(mb) << 20
}

fn text(e: Error) -> String {
    e.to_string()
}

fn still_there(e: &Error) -> Reply {
    let why = format!(
        "A copy that was marked as private could not be removed, so it is still in the history: {e}"
    );
    Reply::Problem(Cause::PrivateNotRemoved, why)
}

fn not_wiped(e: &Error) -> Reply {
    let why = e.to_string();
    Reply::Then(Box::new(move |view| {
        let said = view.lang().say("privacy.not-wiped", &[("why", &why)]);
        view.tell(Cause::HistoryTrouble, &said);
    }))
}

/// Where the search found something would tell of the text too.
fn hide(listing: &mut Listing) {
    for row in &mut listing.rows {
        row.preview = hidden_line(row);
    }
    listing.heads.clear();
    listing.sought = None;
}

/// Without those that the person has changed, deleted or taken the mark from since.
fn still_as_pasted(store: &Store, pasted: &[Wipe]) -> Result<Vec<ClipId>, Error> {
    let mut ids = Vec::new();
    for Wipe { id, hash } in pasted {
        let goes = store
            .details(*id)?
            .is_some_and(|clip| clip.wipe_after_paste);
        if goes && hash_of(&mut store.formats(*id)?) == *hash {
            ids.push(*id);
        }
    }
    Ok(ids)
}

/// The hash that a copy of them has. They are the same afterwards.
fn hash_of(formats: &mut Vec<Format>) -> [u8; 32] {
    let clip = Capture {
        formats: mem::take(formats),
        source_app: None,
        at: 0,
        origin: Origin::default(),
    };
    let hash = clip.hash();
    *formats = clip.formats;
    hash
}

fn not_done() -> String {
    format!("This was not done, because {NOT_OPEN}")
}

fn next(queue: &Receiver<Job>, due: Option<Instant>) -> Result<Job, RecvTimeoutError> {
    match due {
        Some(due) => queue.recv_timeout(due.saturating_duration_since(Instant::now())),
        None => queue.recv().map_err(|_| RecvTimeoutError::Disconnected),
    }
}

fn is_preview(job: &Job) -> bool {
    matches!(job, Job::Preview { .. })
}

fn is_picture(job: &Job) -> bool {
    matches!(job, Job::Picture { .. })
}

/// Whether something is lost if the job is never done.
fn is_missed(job: &Job) -> bool {
    match job {
        Job::OrElse(job, _) | Job::Settled(job) => is_missed(job),
        job => matches!(
            job,
            Job::Capture(..)
                | Job::Used(_)
                | Job::Pasted(_)
                | Job::Delete(_)
                | Job::Make { .. }
                | Job::With(_)
                | Job::Group(_)
                | Job::Reopen(_)
        ),
    }
}

/// Whether another history can follow.
pub(crate) fn reopens(job: &Job) -> bool {
    match job {
        Job::OrElse(job, _) | Job::Settled(job) => reopens(job),
        job => matches!(job, Job::Reopen(_)),
    }
}

fn is_outdated(job: &Job, later: &VecDeque<Job>) -> bool {
    let is_list = |job: &Job| matches!(job, Job::List { .. });
    is_list(job) && later.iter().any(is_list) || is_preview(job) && later.iter().any(is_preview)
}

pub(crate) fn now_ms() -> i64 {
    let since = UNIX_EPOCH.elapsed().unwrap_or_default();
    i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lang::Lang;
    use crate::settings::PatternRule;
    use hoardling_core::{Origin, Source};
    use hoardling_sys::TooLarge;
    use std::path::{Path, PathBuf};

    fn copy(text: &str) -> Job {
        let loaded = Settings::load(Path::new("no such folder"));
        let recording = Recording::new(&loaded, Arc::new(Lang::new("en", &[])));
        let copied = Copied {
            capture: Capture {
                formats: vec![Format {
                    name: "text/plain".into(),
                    data: text.into(),
                }],
                source_app: None,
                at: now_ms(),
                origin: Origin::default(),
            },
            source: Source::default(),
            others: Vec::new(),
            number: 0,
            too_large: Vec::new(),
            missing: Vec::new(),
        };
        Job::Capture(Box::new(copied), Arc::new(recording), Instant::now())
    }

    fn after(idle: Duration) -> Pace {
        Pace {
            idle,
            ..Pace::default()
        }
    }

    #[test]
    fn a_copy_that_cannot_be_saved_in_time_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let store = Store::open(&path).unwrap().store;
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let keep_trying = 2 * TRY_AGAIN;
        let pace = Pace {
            keep_trying,
            ..Pace::default()
        };
        let jobs = spawn_with(store, &Settings::default(), pace, reply).unwrap();
        let start = Instant::now();
        jobs.send(copy("one")).unwrap();
        match replies.recv_timeout(Duration::from_secs(20)) {
            Ok(Reply::NotSaved(kind, why)) => {
                assert_eq!(kind, NotSaved::Locked);
                assert!(why.starts_with("The last copy was not saved: "), "{why}");
            }
            _ => panic!("nothing was said"),
        }
        assert!(start.elapsed() >= keep_trying);
    }

    #[test]
    fn made_texts_go_by_the_rules_and_with_a_source_that_is_marked_as_private() {
        let mut loaded = Settings::load(Path::new("no such folder"));
        loaded.settings.skip_patterns = vec![PatternRule {
            pattern: "secret".into(),
            app: None,
        }];
        let recording = Arc::new(Recording::new(&loaded, Arc::new(Lang::new("en", &[]))));
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let store = Store::in_memory().unwrap();
        let jobs = spawn(store, &Settings::default(), reply).unwrap();
        let next = || replies.recv_timeout(Duration::from_secs(20)).unwrap();
        let count = |ticket| {
            let wanted = Wanted {
                limit: 10,
                ..Wanted::default()
            };
            jobs.send(Job::List { wanted, ticket }).unwrap();
            loop {
                if let Reply::Rows { listing, .. } = next() {
                    break listing.rows.len();
                }
            }
        };
        let make = || Job::Make {
            from: ClipId(1),
            texts: vec!["a secret".into(), "two".into()],
            recording: recording.clone(),
        };
        let mark = || Job::MarkedPrivate(Box::default(), Instant::now(), None);

        jobs.send(copy("one two")).unwrap();
        jobs.send(make()).unwrap();
        assert_eq!(count(1), 2);
        jobs.send(mark()).unwrap();
        assert_eq!(count(2), 0);
        // The mark came between reading the text and making the clips.
        jobs.send(make()).unwrap();
        assert_eq!(count(3), 0);
    }

    #[test]
    fn a_copy_that_is_saved_later_is_told_of_like_any_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let store = Store::open(&path).unwrap().store;
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let jobs = spawn(store, &Settings::default(), reply).unwrap();
        let Job::Capture(mut copied, recording, at) = copy("one") else {
            panic!("no copy");
        };
        copied.too_large = vec![TooLarge {
            format: "text/html".into(),
            bytes: None,
        }];
        jobs.send(Job::Capture(copied, recording, at)).unwrap();
        thread::sleep(2 * TRY_AGAIN);
        other.execute_batch("COMMIT").unwrap();
        let next = || replies.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(matches!(next(), Reply::Problem(_, why) if why.contains("without its formatting")));
        assert!(matches!(next(), Reply::Saved));

        // An error that stays is told at once, and not after a minute.
        let damage = "ALTER TABLE clips RENAME TO gone";
        other.execute_batch(damage).unwrap();
        jobs.send(copy("two")).unwrap();
        let problem = || match next() {
            Reply::Problem(_, why) | Reply::NotSaved(_, why) => why,
            _ => panic!("no problem"),
        };
        // The clean-up of the start waited for the lock too, and may meet the damage first.
        let first = problem();
        let why = if first.contains("cleaned up") {
            problem()
        } else {
            first
        };
        assert!(why.contains("was not saved"), "{why}");
    }

    #[test]
    fn only_one_large_copy_is_kept_for_a_locked_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let store = Store::open(&path).unwrap().store;
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let jobs = spawn(store, &Settings::default(), reply).unwrap();
        // Most of it stays below the limit for a single clip.
        for letter in ["a", "b", "c"] {
            jobs.send(copy(&letter.repeat(MOST_UNSAVED / 5 * 2)))
                .unwrap();
        }
        let next = || replies.recv_timeout(Duration::from_secs(20)).unwrap();
        let Reply::NotSaved(NotSaved::Locked, why) = next() else {
            panic!("nothing was said");
        };
        assert!(why.contains("too much is waiting"), "{why}");
        other.execute_batch("COMMIT").unwrap();
        for _ in 0..2 {
            assert!(matches!(next(), Reply::Saved));
        }
    }

    #[test]
    fn settled_work_is_refused_after_a_while() {
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let pace = Pace {
            keep_trying: TRY_AGAIN,
            ..Pace::default()
        };
        let store = Store::in_memory().unwrap();
        let jobs = spawn_with(store, &Settings::default(), pace, reply).unwrap();
        jobs.send(copy("one")).unwrap();
        let next = || replies.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(matches!(next(), Reply::Saved));
        let work = Job::Reopen(Box::new(|| panic!("the copy is too new")));
        let work = Job::OrElse(Box::new(work), Box::new(|_| {}));
        jobs.send(Job::Settled(Box::new(work))).unwrap();
        assert!(matches!(next(), Reply::Problem(_, why) if why == LOCKED));
        assert!(matches!(next(), Reply::Then(_)));
        let look = Job::Read(Box::new(|store| {
            assert!(store.is_none());
            Box::new(|_| {})
        }));
        jobs.send(Job::Settled(Box::new(look))).unwrap();
        assert!(matches!(next(), Reply::Then(_)));
    }

    #[test]
    fn limits_are_applied_when_idle() {
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let settings = Settings {
            max_clips: Some(1),
            ..Settings::default()
        };
        let store = Store::in_memory().unwrap();
        // Longer than a busy computer takes from the first copy to the second.
        let idle = Duration::from_millis(500);
        let jobs = spawn_with(store, &settings, after(idle), reply).unwrap();
        for text in ["one", "two"] {
            jobs.send(copy(text)).unwrap();
        }
        let next = || replies.recv_timeout(Duration::from_secs(20));
        for _ in 0..2 {
            assert!(matches!(next(), Ok(Reply::Saved)));
        }
        assert!(matches!(next(), Ok(Reply::Changed)));
    }

    #[test]
    fn changed_limits_are_applied_without_another_copy() {
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let store = Store::in_memory().unwrap();
        let idle = Duration::from_millis(300);
        let jobs = spawn_with(store, &Settings::default(), after(idle), reply).unwrap();
        for text in ["one", "two"] {
            jobs.send(copy(text)).unwrap();
        }
        let next = || replies.recv_timeout(Duration::from_secs(20));
        for _ in 0..2 {
            assert!(matches!(next(), Ok(Reply::Saved)));
        }
        let limit = |max_clips| {
            jobs.send(Job::Settings(Box::new(Settings {
                max_clips,
                ..Settings::default()
            })))
            .unwrap();
        };
        // Mistyped, and corrected at once.
        limit(Some(0));
        limit(Some(1));
        assert!(matches!(next(), Ok(Reply::Changed)));
        let wanted = Wanted {
            limit: 10,
            ..Wanted::default()
        };
        jobs.send(Job::List { wanted, ticket: 1 }).unwrap();
        let Ok(Reply::Rows { listing, .. }) = next() else {
            panic!("no list");
        };
        assert_eq!(listing.rows.len(), 1);
    }

    #[test]
    fn a_locked_history_does_not_end_the_clean_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let store = Store::open(&path).unwrap().store;
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let settings = Settings {
            max_clips: Some(1),
            ..Settings::default()
        };
        let idle = Duration::from_millis(300);
        let jobs = spawn_with(store, &settings, after(idle), reply).unwrap();
        for text in ["one", "two", "three"] {
            jobs.send(copy(text)).unwrap();
        }
        let next = || replies.recv_timeout(Duration::from_secs(20));
        for _ in 0..3 {
            assert!(matches!(next(), Ok(Reply::Saved)));
        }
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        thread::sleep(idle + Duration::from_secs(1));
        assert!(replies.try_recv().is_err(), "it was told");
        other.execute_batch("COMMIT").unwrap();
        // Said once it is done, and not for every step.
        assert!(matches!(next(), Ok(Reply::Changed)));
        let count = "SELECT count(*) FROM clips";
        let left: u32 = other.query_row(count, [], |row| row.get(0)).unwrap();
        assert_eq!(left, 1);
    }

    #[test]
    fn a_deleted_clip_leaves_the_file_when_no_undo_can_bring_it_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let store = Store::open(&path).unwrap().store;
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let undo = Duration::from_secs(1);
        let pace = Pace {
            undo,
            ..Pace::default()
        };
        let jobs = spawn_with(store, &Settings::default(), pace, reply).unwrap();
        jobs.send(copy("one")).unwrap();
        let next = || replies.recv_timeout(Duration::from_secs(20)).unwrap();
        assert!(matches!(next(), Reply::Saved));
        jobs.send(Job::Delete(vec![ClipId(1)])).unwrap();
        assert!(matches!(next(), Reply::Changed));

        let other = rusqlite::Connection::open(&path).unwrap();
        let count = |what: &str| -> u32 {
            let sql = format!("SELECT count(*) FROM {what}");
            other.query_row(&sql, [], |row| row.get(0)).unwrap()
        };
        assert_eq!(count("clips WHERE deleted_at IS NOT NULL"), 1);
        // As if it was deleted that long ago.
        let long_ago = "UPDATE clips SET deleted_at = 1";
        other.execute(long_ago, []).unwrap();
        let start = Instant::now();
        while count("clips") > 0 || count("meta WHERE key = 'scrub'") > 0 {
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "it is still there"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_clip_goes_at_its_own_time_and_not_only_when_idle() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = Store::open(&path).unwrap().store;
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let Job::Capture(copied, ..) = copy("secret") else {
            panic!("no copy");
        };
        store.add(&copied.capture).unwrap();
        store
            .set_expires_at(&[ClipId(1)], Some(now_ms() + 500))
            .unwrap();
        let _jobs = spawn(store, &Settings::default(), reply).unwrap();
        let gone = replies.recv_timeout(IDLE / 2).unwrap();
        assert!(matches!(gone, Reply::Changed));
        let other = rusqlite::Connection::open(&path).unwrap();
        let count = "SELECT count(*) FROM clips";
        let left: u32 = other.query_row(count, [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    fn receiving() -> (impl Fn(Reply) + Send + 'static, impl Fn() -> Reply) {
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let next = move || {
            let reply = replies.recv_timeout(Duration::from_secs(20));
            reply.expect("a reply")
        };
        (reply, next)
    }

    #[test]
    fn work_that_deletes_clips_can_be_undone_and_then_they_leave() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let store = Store::open(&path).unwrap().store;
        let (reply, next) = receiving();
        let pace = Pace {
            undo: Duration::from_secs(1),
            ..Pace::default()
        };
        let jobs = spawn_with(store, &Settings::default(), pace, reply).unwrap();
        jobs.send(copy("one")).unwrap();
        assert!(matches!(next(), Reply::Saved));
        jobs.send(Job::With(Box::new(|store| {
            store.delete(&[ClipId(1)]).unwrap();
            Box::new(|_| {})
        })))
        .unwrap();
        assert!(matches!(next(), Reply::Then(_)));

        let other = rusqlite::Connection::open(&path).unwrap();
        let count = || -> u32 {
            let clips = "SELECT count(*) FROM clips";
            other.query_row(clips, [], |row| row.get(0)).unwrap()
        };
        assert_eq!(count(), 1);
        let long_ago = "UPDATE clips SET deleted_at = 1";
        other.execute(long_ago, []).unwrap();
        let start = Instant::now();
        while count() > 0 {
            assert!(start.elapsed() < Duration::from_secs(20), "still there");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn store_with(texts: &[&str]) -> (tempfile::TempDir, PathBuf, Store) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = Store::open(&path).unwrap().store;
        for text in texts {
            let Job::Capture(copied, ..) = copy(text) else {
                panic!("no copy");
            };
            store.add(&copied.capture).unwrap();
        }
        (dir, path, store)
    }

    fn until_empty(path: &Path, table: &str) {
        let other = rusqlite::Connection::open(path).unwrap();
        let rows = format!("SELECT count(*) FROM {table}");
        let start = Instant::now();
        while other
            .query_row(&rows, [], |row| row.get::<_, u32>(0))
            .unwrap()
            > 0
        {
            assert!(start.elapsed() < Duration::from_secs(20), "still there");
            thread::sleep(Duration::from_millis(20));
        }
    }

    // The clock went back by some seconds between the delete and its purge.
    #[test]
    fn a_purge_that_came_too_early_is_made_again() {
        let (_dir, path, store) = store_with(&["one"]);
        let pace = Pace {
            undo: Duration::from_secs(1),
            ..Pace::default()
        };
        let jobs = spawn_with(store, &Settings::default(), pace, |_| {}).unwrap();
        jobs.send(Job::Delete(vec![ClipId(1)])).unwrap();
        thread::sleep(Duration::from_millis(1500));
        let other = rusqlite::Connection::open(&path).unwrap();
        let long_ago = "UPDATE clips SET deleted_at = 1";
        assert_eq!(other.execute(long_ago, []).unwrap(), 1, "already gone");
        until_empty(&path, "clips");
    }

    #[test]
    fn a_deleted_group_without_clips_leaves_the_file_too() {
        let (_dir, path, mut store) = store_with(&[]);
        let group = store.add_group(None, "Divorce").unwrap();
        let pace = Pace {
            undo: Duration::from_secs(1),
            ..Pace::default()
        };
        let jobs = spawn_with(store, &Settings::default(), pace, |_| {}).unwrap();
        with(&jobs, move |store| store.remove_group(group, true).unwrap());
        let other = rusqlite::Connection::open(&path).unwrap();
        let long_ago = "UPDATE clip_groups SET deleted_at = 1";
        assert_eq!(other.execute(long_ago, []).unwrap(), 1, "already gone");
        until_empty(&path, "clip_groups");
    }

    #[test]
    fn two_clips_with_their_own_time_both_go_on_time() {
        let (_dir, path, mut store) = store_with(&["one", "two"]);
        for (id, after) in [(1, 300), (2, 1500)] {
            let at = Some(now_ms() + after);
            store.set_expires_at(&[ClipId(id)], at).unwrap();
        }
        let _jobs = spawn(store, &Settings::default(), |_| {}).unwrap();
        until_empty(&path, "clips");
    }

    // Any program that reads the file keeps the clean-up of an earlier delete from its end.
    #[test]
    fn a_reader_does_not_keep_a_clip_past_its_own_time() {
        let (_dir, path, mut store) = store_with(&["one", "two"]);
        store.delete_now(&[ClipId(1)]).unwrap();
        let at = Some(now_ms() + 1000);
        store.set_expires_at(&[ClipId(2)], at).unwrap();
        let reader = rusqlite::Connection::open(&path).unwrap();
        let read = "BEGIN; SELECT count(*) FROM clips";
        reader.execute_batch(read).unwrap();
        let _jobs = spawn(store, &Settings::default(), |_| {}).unwrap();
        until_empty(&path, "clips");
    }

    /// What the work gives once the worker has done it.
    fn with<T: Send + 'static>(
        jobs: &Sender<Job>,
        work: impl FnOnce(&mut Store) -> T + Send + 'static,
    ) -> T {
        let (tell, told) = mpsc::channel();
        let work = move |store: &mut Store| -> Call {
            let _ = tell.send(work(store));
            Box::new(|_| {})
        };
        jobs.send(Job::With(Box::new(work))).unwrap();
        told.recv_timeout(Duration::from_secs(20))
            .expect("the work was done")
    }

    #[test]
    fn what_was_given_up_for_good_does_not_come_back_with_a_reopening() {
        let (_dir, path, store) = store_with(&["secret"]);
        let (reply, next) = receiving();
        let jobs = spawn(store, &Settings::default(), reply).unwrap();
        let other = rusqlite::Connection::open(&path).unwrap();
        let other = with(&jobs, move |store| {
            store.delete(&[ClipId(1)]).unwrap();
            store.end_undo().unwrap();
            // The purge has to wait for another program.
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            other
        });
        jobs.send(Job::Reopen(Box::new(move || {
            drop(other);
            (Some(Store::open(&path).unwrap().store), Box::new(|_| {}))
        })))
        .unwrap();
        for _ in 0..2 {
            while !matches!(next(), Reply::Then(_)) {}
        }
        let back = with(&jobs, |store| store.undo_delete().unwrap());
        assert_eq!(back, None);
    }

    // As when the history is locked and unlocked: two works on it follow each other.
    #[test]
    fn what_was_given_up_for_good_stays_so_after_a_history_that_was_closed_in_between() {
        let (_dir, path, store) = store_with(&["secret", "other"]);
        let (reply, next) = receiving();
        let jobs = spawn(store, &Settings::default(), reply).unwrap();
        let done = || while !matches!(next(), Reply::Then(_)) {};
        let other = rusqlite::Connection::open(&path).unwrap();
        let other = with(&jobs, move |store| {
            store.delete(&[ClipId(1)]).unwrap();
            store.end_undo().unwrap();
            store.delete(&[ClipId(2)]).unwrap();
            // The purge has to wait for another program.
            other.execute_batch("BEGIN IMMEDIATE").unwrap();
            other
        });
        done();
        jobs.send(Job::Reopen(Box::new(move || {
            drop(other);
            (None, Box::new(|_| {}))
        })))
        .unwrap();
        done();
        jobs.send(Job::Reopen(Box::new(move || {
            (Some(Store::open(&path).unwrap().store), Box::new(|_| {}))
        })))
        .unwrap();
        done();
        let back = with(&jobs, |store| {
            (store.undo_delete().unwrap(), store.undo_delete().unwrap())
        });
        assert_eq!(back, (Some(1), None));
    }

    #[test]
    fn a_history_that_was_cleared_while_it_was_reopened_loses_no_later_copy() {
        let (_dir, path, store) = store_with(&["old"]);
        let (reply, next) = receiving();
        let jobs = spawn(store, &Settings::default(), reply).unwrap();
        let to = path.clone();
        jobs.send(Job::Reopen(Box::new(move || {
            let mut store = Store::open(&to).unwrap().store;
            store.clear_history().unwrap();
            (Some(store), Box::new(|_| {}))
        })))
        .unwrap();
        while !matches!(next(), Reply::Then(_)) {}
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        jobs.send(copy("a later copy")).unwrap();
        with(&jobs, move |_| other.execute_batch("COMMIT").unwrap());
        thread::sleep(2 * TRY_AGAIN);
        assert_eq!(with(&jobs, |store| store.clips().unwrap()), 1);
    }

    #[test]
    fn a_copy_that_waits_for_another_program_is_saved_before_other_work() {
        let (_dir, path, store) = store_with(&[]);
        let jobs = spawn(store, &Settings::default(), |_| {}).unwrap();
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        jobs.send(copy("one")).unwrap();
        assert_eq!(with(&jobs, |store| store.clips().unwrap()), 0);
        other.execute_batch("COMMIT").unwrap();
        assert_eq!(with(&jobs, |store| store.clips().unwrap()), 1);
    }

    #[test]
    fn a_copy_from_before_the_history_was_cleared_does_not_come_back() {
        let (_dir, path, store) = store_with(&[]);
        let jobs = spawn(store, &Settings::default(), |_| {}).unwrap();
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        jobs.send(copy("secret")).unwrap();
        with(&jobs, move |store| {
            other.execute_batch("COMMIT").unwrap();
            store.clear_history().unwrap();
        });
        thread::sleep(2 * TRY_AGAIN);
        assert_eq!(with(&jobs, |store| store.clips().unwrap()), 0);
    }

    #[test]
    fn an_undo_of_a_clearing_brings_back_a_copy_that_waited_for_another_program() {
        let (_dir, path, store) = store_with(&["old"]);
        let jobs = spawn(store, &Settings::default(), |_| {}).unwrap();
        // The clean-up of the start would wait for the other program as well.
        thread::sleep(Duration::from_millis(300));
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        jobs.send(copy("the copy")).unwrap();
        let let_go = thread::spawn(move || {
            thread::sleep(Duration::from_millis(700));
            other.execute_batch("COMMIT").unwrap();
        });
        with(&jobs, |store| store.clear_history().unwrap());
        let_go.join().unwrap();
        with(&jobs, |store| store.undo_delete().unwrap());
        thread::sleep(2 * TRY_AGAIN);
        assert_eq!(with(&jobs, |store| store.clips().unwrap()), 2);
    }

    #[test]
    fn work_that_only_reads_is_told_as_no_change() {
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let pace = after(Duration::from_millis(100));
        let store = Store::in_memory().unwrap();
        let jobs = spawn_with(store, &Settings::default(), pace, reply).unwrap();
        let next = || replies.recv_timeout(Duration::from_secs(1));
        // From the clean-up at the start.
        assert!(matches!(next(), Ok(Reply::Changed)));
        jobs.send(Job::Read(Box::new(|store| {
            store.unwrap().clips().unwrap();
            Box::new(|_| {})
        })))
        .unwrap();
        assert!(matches!(next(), Ok(Reply::Then(_))));
        assert!(next().is_err());
    }

    #[test]
    fn copies_that_do_not_fit_beside_a_closed_history_are_counted() {
        let (reply, next) = receiving();
        let store = Store::in_memory().unwrap();
        let jobs = spawn(store, &Settings::default(), reply).unwrap();
        let (go_on, may_go_on) = mpsc::channel::<()>();
        jobs.send(Job::Reopen(Box::new(move || {
            let _ = may_go_on.recv();
            (Store::in_memory().ok(), Box::new(|_| {}))
        })))
        .unwrap();
        for letter in ["a", "b", "c", "d"] {
            let text = letter.repeat(MOST_UNSAVED / 5 * 2);
            jobs.send(copy(&text)).unwrap();
        }
        // The answer comes behind the copies.
        let wanted = Wanted::default();
        jobs.send(Job::List { wanted, ticket: 1 }).unwrap();
        assert!(matches!(next(), Reply::NoRows { ticket: 1, .. }));
        drop(go_on);
        assert!(matches!(next(), Reply::Then(_)));
        assert!(matches!(next(), Reply::Changed));
        for _ in 0..2 {
            assert!(matches!(next(), Reply::Saved));
        }
        assert!(
            matches!(next(), Reply::NotSaved(NotSaved::Other, why) if why.ends_with("lost: 2"))
        );
        assert!(log::recent().iter().any(|line| line.ends_with("lost: 2")));
    }

    #[test]
    fn what_a_list_can_wait_for_comes_after_it() {
        let mut store = Store::in_memory().unwrap();
        for n in 0..100 {
            let text = format!("{n}\nmore");
            let clip = Capture {
                formats: vec![Format {
                    name: "text/plain".into(),
                    data: text.into_bytes(),
                }],
                source_app: None,
                at: n,
                origin: Origin::default(),
            };
            store.add(&clip).unwrap();
        }
        let mut png = Vec::new();
        let mut writer = png::Encoder::new(&mut png, 40, 40).write_header().unwrap();
        writer.write_image_data(&[7; 1600]).unwrap();
        writer.finish().unwrap();
        let image = Capture {
            formats: vec![Format {
                name: "image/png".into(),
                data: png,
            }],
            source_app: None,
            at: 100,
            origin: Origin::default(),
        };
        let Ok(Added::New(id)) = store.add(&image) else {
            panic!("not added");
        };
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let jobs = spawn(store, &Settings::default(), reply).unwrap();
        let next = || replies.recv_timeout(Duration::from_secs(20)).unwrap();

        let wanted = Wanted {
            limit: 1000,
            heads: true,
            ..Wanted::default()
        };
        jobs.send(Job::List { wanted, ticket: 3 }).unwrap();
        let Reply::Rows { listing, .. } = next() else {
            panic!("no list");
        };
        let mut read = listing.heads.len();
        assert!(read < 101);
        while read < 101 {
            let Reply::Heads {
                ticket,
                from,
                heads,
            } = next()
            else {
                panic!("no heads");
            };
            assert_eq!((ticket, from), (3, read));
            read += heads.len();
        }

        let holder = Arc::new(());
        let picture = |wanted| Job::Picture {
            id,
            scale: 1.0,
            wanted,
        };
        jobs.send(picture(Arc::downgrade(&holder))).unwrap();
        assert!(matches!(next(), Reply::Picture(of, Some(_)) if of == id));
        jobs.send(picture(Weak::new())).unwrap();
        assert!(matches!(next(), Reply::Picture(of, None) if of == id));
    }

    fn group_named(path: &str) -> Settings {
        Settings {
            active_group: vec![path.into()],
            ..Settings::default()
        }
    }

    #[test]
    fn a_look_at_the_groups_lets_the_history_rest() {
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let pace = after(Duration::from_millis(100));
        let store = Store::in_memory().unwrap();
        let jobs = spawn_with(store, &Settings::default(), pace, reply).unwrap();
        let next = || replies.recv_timeout(Duration::from_secs(1));
        // From the clean-up at the start.
        assert!(matches!(next(), Ok(Reply::Changed)));
        jobs.send(Job::Group(Box::new(|_, _| (Box::new(|_| {}), false))))
            .unwrap();
        assert!(matches!(next(), Ok(Reply::Then(_))));
        assert!(next().is_err());
    }

    #[test]
    fn a_group_that_is_gone_when_a_copy_comes_is_dropped() {
        let mut store = Store::in_memory().unwrap();
        let work = store.add_group(None, "Work").unwrap();
        let (reply, next) = receiving();
        let jobs = spawn_with(store, &group_named("Work"), Pace::default(), reply).unwrap();
        with(&jobs, move |store| store.remove_group(work, false).unwrap());
        jobs.send(copy("one")).unwrap();
        let (tell, told) = mpsc::channel();
        jobs.send(Job::Group(Box::new(move |_, collects| {
            let _ = tell.send(*collects);
            (Box::new(|_| {}), false)
        })))
        .unwrap();
        let collects = told.recv_timeout(Duration::from_secs(20));
        assert_eq!(collects, Ok(None));
        drop(next);
    }

    #[test]
    fn a_group_chosen_while_running_takes_the_next_copy() {
        let mut store = Store::in_memory().unwrap();
        let work = store.add_group(None, "Work").unwrap();
        let (reply, next) = receiving();
        let jobs = spawn_with(store, &Settings::default(), Pace::default(), reply).unwrap();
        jobs.send(Job::Settings(Box::new(group_named("Work"))))
            .unwrap();
        jobs.send(copy("one")).unwrap();
        let row = with(&jobs, |store| store.row(ClipId(1)).unwrap().unwrap());
        assert_eq!(row.group, Some(work));
        drop(next);
    }

    #[test]
    fn a_copy_that_waits_is_saved_before_the_group_for_new_clips_changes() {
        let (_dir, path, mut store) = store_with(&[]);
        let work = store.add_group(None, "Work").unwrap();
        let jobs = spawn(store, &Settings::default(), |_| {}).unwrap();
        let other = rusqlite::Connection::open(&path).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        jobs.send(copy("one")).unwrap();
        assert_eq!(with(&jobs, |store| store.clips().unwrap()), 0);
        other.execute_batch("COMMIT").unwrap();
        jobs.send(Job::Group(Box::new(move |_, collects| {
            *collects = Some(work);
            (Box::new(|_| {}), false)
        })))
        .unwrap();
        let row = with(&jobs, |store| store.row(ClipId(1)).unwrap().unwrap());
        assert_eq!(row.group, None);
    }
}
