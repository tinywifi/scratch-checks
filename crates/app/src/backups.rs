//! The backups that Hoardling makes by itself: when it looks whether one is due, and what became of it.

use crate::backup_plan::{BackupPlan, COPY_FILE, Ran, Step, Trouble};
use crate::notice_queue::Cause;
use crate::screens::transfer;
use crate::settings::{Every, ScheduledBackup};
use crate::transfer_view::BackupFile;
use crate::transfer_work::{backups_in, check, newest};
use crate::view::{Call, View, sentence};
use crate::worker::Job;
use hoardling_sys::{machine, volume};
use slint::{Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::thread;
use std::time::{Duration, SystemTime};

/// Until the next look while something that was deleted is still in the history. A shorter one would
/// put off the clean-up that it waits for.
const CLEANING: Duration = Duration::from_secs(120);
/// The clock of a computer that slept, or was set, says nothing about how long a timer has to wait.
const LONGEST: Duration = Duration::from_secs(3600);

/// What the person can be shown about them.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct State {
    /// Why the last try failed. `Trouble::Replaced` is one of them.
    pub trouble: Option<Trouble>,
    /// The folder holds files that only look like our backups.
    pub foreign: bool,
    /// When the newest backup in the folder was made, and its clips. The outer `None` until somebody has
    /// looked.
    pub last: Option<Option<(SystemTime, u64)>>,
}

#[derive(Default)]
pub struct Backups {
    pub state: RefCell<State>,
    plan: Arc<Mutex<Option<BackupPlan>>>,
    at_work: Cell<bool>,
    /// The settings have changed since it began.
    once_more: Cell<bool>,
    timer: Timer,
}

/// Makes a backup if one is due. Belongs at every start, also when they are off, since a crash can have
/// left a copy of the history in the data folder. After that it looks again by itself.
pub fn look(view: &Rc<View>) {
    let backups = &view.backups;
    backups.timer.stop();
    let settings = view.settings().scheduled_backup;
    if settings.every == Every::Off {
        *backups.state.borrow_mut() = State::default();
        if !view.dir.join(COPY_FILE).exists() {
            return;
        }
    }
    // Everybody could plant files for a program with more rights than theirs.
    if volume::lends_rights() {
        return;
    }
    if backups.at_work.replace(true) {
        return backups.once_more.set(true);
    }
    if settings.every == Every::Off {
        return run(view, settings);
    }
    if settings.folder.is_empty() {
        // The settings say so beside the folder, and whoever has just switched them on goes there next.
        *backups.state.borrow_mut() = State {
            trouble: Some(Trouble::NoFolder),
            ..State::default()
        };
        backups.at_work.set(false);
        return view.show_status();
    }
    ask_for_deleted(view, settings);
}

fn ask_for_deleted(view: &View, settings: ScheduledBackup) {
    let ask = Job::Read(Box::new(move |store| {
        let waits = store.map(|store| store.holds_deleted_text());
        Box::new(move |view| match waits {
            // What went wrong goes wrong again in the backup, which tells it.
            Some(Ok(false) | Err(_)) => run(view, settings),
            Some(Ok(true)) | None => {
                view.backups.at_work.set(false);
                again(view, CLEANING);
            }
        })
    }));
    view.send(Job::Settled(Box::new(ask)));
}

fn again(view: &Rc<View>, after: Duration) {
    if view.backups.once_more.take() {
        return look(view);
    }
    let post = view.post.clone();
    let timer = &view.backups.timer;
    timer.start(TimerMode::SingleShot, after.min(LONGEST), move || {
        post(Box::new(look));
    });
}

fn run(view: &Rc<View>, settings: ScheduledBackup) {
    let (plan, dir, post) = (
        view.backups.plan.clone(),
        view.dir.clone(),
        view.post.clone(),
    );
    let work = move || {
        let to_worker = post.clone();
        let ran = with_plan(&plan, dir, |plan| {
            plan.run(
                &settings,
                SystemTime::now(),
                |to| write(&*to_worker, to),
                check,
            )
        });
        let files = files_in(&settings);
        post(Box::new(move |view| done(view, ran, files)));
    };
    let thread = thread::Builder::new().name("backup".into());
    if let Err(e) = thread.spawn(work) {
        view.tell(Cause::Backup, &sentence(&e.to_string()));
        view.backups.at_work.set(false);
        again(view, LONGEST);
    }
}

fn with_plan<T>(
    plan: &Mutex<Option<BackupPlan>>,
    dir: PathBuf,
    work: impl FnOnce(&mut BackupPlan) -> T,
) -> T {
    let mut plan = plan.lock().unwrap_or_else(PoisonError::into_inner);
    // The system can take a second to say which computer this is.
    let new = || BackupPlan::new(dir, &machine::id().unwrap_or_default());
    work(plan.get_or_insert_with(new))
}

/// Has the thread of the history write it, which is the only one that has it open, and waits for that.
fn write(post: &dyn Fn(Call), to: &Path) -> io::Result<()> {
    let (tell, told) = mpsc::channel();
    let to = to.to_path_buf();
    let job = Job::Read(Box::new(move |store| {
        let _ = tell.send(match store {
            Some(store) => store.backup(&to).map_err(io::Error::from),
            None => Err(ErrorKind::ResourceBusy.into()),
        });
        Box::new(|_| {})
    }));
    post(Box::new(move |view| view.send(Job::Settled(Box::new(job)))));
    // The worker answers after a minute at the latest, or drops the job at the end of the app.
    let answer = told.recv();
    answer.unwrap_or_else(|_| Err(ErrorKind::ResourceBusy.into()))
}

fn files_in(settings: &ScheduledBackup) -> Option<Vec<BackupFile>> {
    let folder = Path::new(&settings.folder);
    let known = settings.every != Every::Off && folder.is_absolute();
    known.then(|| backups_in(folder).ok()).flatten()
}

fn done(view: &Rc<View>, ran: Ran, files: Option<Vec<BackupFile>>) {
    let backups = &view.backups;
    backups.at_work.set(false);
    let lang = view.lang();
    let (is_well, tell) = match ran.step {
        Step::Made { tell, .. } => (true, tell),
        Step::Off | Step::Waiting => (true, None),
        Step::Busy => (false, None),
        Step::Failed { tell } => (false, tell),
    };
    {
        let mut state = backups.state.borrow_mut();
        if is_well {
            state.trouble = None;
        }
        state.trouble = tell.or(state.trouble);
        state.last = files.map(|files| newest(&files));
    }
    if is_well {
        view.end_notice(Cause::Backup);
    }
    let news = tell.into_iter().chain(ran.foreign);
    let news: Vec<String> = news.map(|trouble| trouble.sentence(&lang)).collect();
    if !news.is_empty() {
        view.tell(Cause::Backup, &news.join(" "));
    }
    look_for_foreign(view);
    view.show_status();
    transfer::refresh(view);
    match ran.again_in {
        Some(after) => again(view, after),
        // They can have been switched on meanwhile.
        None if backups.once_more.take() => look(view),
        None => {}
    }
}

fn look_for_foreign(view: &View) {
    // Never waits: `run` has just let go of it.
    if let Ok(plan) = view.backups.plan.try_lock() {
        let foreign = plan.as_ref().is_some_and(|plan| plan.foreign().is_some());
        view.backups.state.borrow_mut().foreign = foreign;
    }
}

/// Asks how many backups would go with these settings, before the person keeps fewer. `then` gets `None`
/// if nobody can tell.
pub(crate) fn count_removed(
    view: &View,
    settings: ScheduledBackup,
    then: impl FnOnce(&Rc<View>, Option<u64>) + Send + 'static,
) {
    let (plan, dir, post) = (
        view.backups.plan.clone(),
        view.dir.clone(),
        view.post.clone(),
    );
    view.send(Job::Read(Box::new(move |store| {
        let clips = store.and_then(|store| store.clips().ok());
        let work = move || {
            let gone = clips.and_then(|clips| {
                with_plan(&plan, dir, |plan| {
                    plan.would_remove(&settings, clips, check)
                })
            });
            post(Box::new(move |view| then(view, gone)));
        };
        let made = thread::Builder::new().name("backup".into()).spawn(work);
        Box::new(move |view| {
            if let Err(e) = made {
                view.tell(Cause::NotDone, &sentence(&e.to_string()));
            }
        })
    })));
}
