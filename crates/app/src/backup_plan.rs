//! When a scheduled backup runs and which old backups go.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hoardling_core::lock::{self, hold_lock, is_encrypted};
use hoardling_sys::volume::{self, Access, Links};
use tempfile::TempPath;

use crate::data_folder::HISTORY;
#[cfg(windows)]
use crate::images::verbatim;
use crate::lang::Lang;
use crate::settings::{Every, ScheduledBackup, new_private_file};

/// In the data folder. An id tells our backups from those of another copy, and after it comes a line
/// for each backup that we made and have not removed. Locked while we work.
const ID_FILE: &str = "backup-id";
const ID_LENGTH: usize = 16;
/// Ends the line of a backup that was not read whole yet.
const UNREAD: &str = " unread";
/// In the data folder: the history on its way into a backup.
pub(crate) const COPY_FILE: &str = "backup-copy";
const DAY: u64 = 24 * 60 * 60;
const FIRST_PAUSE: Duration = Duration::from_secs(60);
const LONGEST_PAUSE: Duration = Duration::from_secs(60 * 60);
/// What the settings accept, and what they use for a number outside it.
const MOST_KEPT: u32 = 100;

/// What the user should hear about scheduled backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trouble {
    NoFolder,
    Missing,
    NotWritable,
    Full,
    /// The new backup could not be read back.
    NotReadable,
    Failed,
    /// The backup was made, but the old ones could not be removed safely.
    NotFlushed,
    /// Somebody else put a file in the place of the new backup. None of the history is in it.
    Replaced,
    /// Files with names like those of our backups lie in the folder, but we did not make them, or
    /// they belong to another account.
    Foreign,
    /// The data folder cannot be written to.
    OwnFolder,
    /// The drive with the data folder is full.
    NoRoom,
    /// The history is encrypted, and its key file is missing or damaged.
    NoKey,
    /// Only the password in the key file is damaged. `lock::change_password` writes it anew. The old
    /// one cannot be checked before that, because `lock::unlock` calls the file damaged.
    NoPassword,
}

impl Trouble {
    pub fn sentence(self, lang: &Lang) -> String {
        let key = match self {
            Trouble::NoFolder => "no-folder",
            Trouble::Missing => "missing",
            Trouble::NotWritable => "not-writable",
            Trouble::Full => "full",
            Trouble::NotReadable => "not-readable",
            Trouble::Failed => "failed",
            Trouble::NotFlushed => "not-flushed",
            Trouble::Replaced => "replaced",
            Trouble::Foreign => "foreign",
            Trouble::OwnFolder => "own-folder",
            Trouble::NoRoom => "no-room",
            Trouble::NoKey => "no-key",
            Trouble::NoPassword => "no-password",
        };
        lang.say(&format!("backup.{key}"), &[])
    }
}

/// How long until a backup is due, given when the good ones were made. `None` means never.
///
/// A backup less than one interval away from `now`, before or after it, holds the next one back.
/// So one dated far in the future by a wrong clock stops nothing, and the one made now counts.
fn due_in(
    made: impl IntoIterator<Item = SystemTime>,
    every: Every,
    now: SystemTime,
) -> Option<Duration> {
    let interval = interval(every)?;
    let wait = made
        .into_iter()
        .filter_map(|made| match now.duration_since(made) {
            Ok(age) => interval.checked_sub(age),
            Err(ahead) => {
                let ahead = ahead.duration();
                (ahead < interval).then(|| interval + ahead)
            }
        });
    Some(wait.max().unwrap_or(Duration::ZERO))
}

fn interval(every: Every) -> Option<Duration> {
    match every {
        Every::Off => None,
        Every::Day => Some(Duration::from_secs(DAY)),
        Every::Week => Some(Duration::from_secs(7 * DAY)),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Scheduled backups are switched off.
    Off,
    /// All is well and nothing is due.
    Waiting,
    /// `tell` is set the first time the old backups could not be removed safely.
    Made {
        path: PathBuf,
        tell: Option<Trouble>,
    },
    /// Another run has not finished.
    Busy,
    /// `tell` is set the first time only.
    Failed { tell: Option<Trouble> },
}

/// How closely a backup is looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// All of it is read: it is new, or nobody has read it whole so far, or it is the last good one
    /// from before a loss of clips.
    Whole,
    /// It was read whole before, and each backup would be read again for every new one. Only whether it
    /// is ours and how many clips it holds.
    Quick,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub step: Step,
    /// When to call `run` again. `None`: not before the settings change.
    pub again_in: Option<Duration>,
    /// `Trouble::Foreign` the first time that it is so, whatever the step is. `BackupPlan::foreign`
    /// says whether it still is.
    pub foreign: Option<Trouble>,
}

struct Failure {
    at: SystemTime,
    pause: Duration,
    folder: String,
    told: Trouble,
}

/// Keep one for as long as the app runs.
pub struct BackupPlan {
    data_dir: PathBuf,
    machine: String,
    failure: Option<Failure>,
    /// The backup folder about which `Trouble::NotFlushed` was told.
    unflushed: Option<String>,
    /// The one with files that `Trouble::Foreign` is about.
    foreign: Option<String>,
}

impl BackupPlan {
    /// `machine` is any text that stays the same on this computer and differs on another. Only
    /// a hash of it is used.
    pub fn new(data_dir: PathBuf, machine: &str) -> Self {
        Self {
            data_dir,
            machine: machine.to_string(),
            failure: None,
            unflushed: None,
            foreign: None,
        }
    }

    /// The backup folder, for as long as the last look at it found files that `Trouble::Foreign` is
    /// about. Ends when they are gone, when another folder is chosen, and when backups are off.
    pub fn foreign(&self) -> Option<&Path> {
        self.foreign.as_deref().map(Path::new)
    }

    /// Makes a backup if one is due and then removes the ones that are too many. With a large history
    /// or a slow drive that takes minutes, so never call it on the thread that draws the window.
    ///
    /// Call it once at every start, also when backups are off, and once more before encryption is
    /// switched on. If Hoardling was ended during a backup, `backup-copy` in the data folder still holds
    /// the whole history, readable if it was not encrypted then, and nothing else removes it. Never call
    /// it while `volume::lends_rights()` is true.
    ///
    /// `write` writes the whole history into an empty file that only the user can open, and must
    /// not put another file in its place. SQLite's `VACUUM INTO` takes such a file. This one is in the
    /// data folder, because `write` opens it by its name, and in the backup folder others could
    /// have put a file of theirs there by then. So the drive of the data folder needs room for one
    /// more copy of the history, and `write` has to say `StorageFull` if there is none.
    ///
    /// `Store::backup` is refused for as long as `Store::holds_deleted_text` says yes, so that nothing
    /// a person has deleted stays in a backup. Ask that first and wait with this call until the clean-up
    /// is through. Otherwise the person is told that the backup failed, and the next try has to wait.
    ///
    /// If what it wrote is encrypted, the key file of the history goes beside the backup as
    /// `<backup>.key`, before the backup has its name. It is removed after its backup. One that belongs
    /// to no backup on the list goes at the next run.
    ///
    /// `check` gives the number of clips of a path that opens as a history of ours, and must not
    /// change it or create anything. A look that was given up counts as `None`. In this order:
    /// 1. It opens `hoardling_core::read_only_address` of the path, for reading only. Otherwise SQLite
    ///    would take over a log that others put beside the file.
    /// 2. If a key file of our own lies beside it, it applies the key of the history. That is so if
    ///    `is_foreign` says `Ok(false)` of `<path>.key` and `lock::unlock_with_login` takes the key.
    ///    Nothing can come before this, and it already reads the list of tables. Without a key file it
    ///    uses no key. Otherwise the plain backups from before the history was encrypted would never
    ///    open, so they would never be removed, and what they hold would stay readable in the folder.
    /// 3. It asks `hoardling_core::holds_only_ours`, because a file from outside can hold a condition
    ///    that SQLite would work on for hours.
    /// 4. It counts with `hoardling_core::count_clips`. Deleted clips stay in the table until undo is
    ///    over, and with them a history that lost its clips would seem to have them still.
    ///
    /// With `Look::Whole` it asks `hoardling_core::check_backup` instead, with the key of step 2. That
    /// does the other steps as well. It finds clips that `PRAGMA quick_check` does not miss, and lets
    /// damage in the search index pass, because that can be made again.
    ///
    /// Both close the file before they return. Windows removes no file that is open, and nobody is told
    /// when `backup-copy` stays.
    ///
    /// Once the history gets another key, `check` says `None` to every encrypted backup with the earlier
    /// one. That is so after encryption is switched off, also if it is switched on again, and after a
    /// backup with another key is restored. Those are neither counted nor removed, because nobody can
    /// tell what they hold. So up to `keep` of them stay for ever each time.
    ///
    /// Only what a list in the data folder names is counted, checked and removed. Whoever can write
    /// to the backup folder can make files with the same names, and a hard link to a file of the
    /// person's own even belongs to the person. A backup leaves the list only when it is removed here.
    /// So it still counts when its drive or its folder is back, or the other computer that uses this
    /// data folder in turn. The price: a link at the name of a backup that was moved away counts too.
    pub fn run(
        &mut self,
        settings: &ScheduledBackup,
        now: SystemTime,
        write: impl FnMut(&Path) -> io::Result<()>,
        check: impl Fn(&Path, Look) -> Option<u64>,
    ) -> Ran {
        self.run_on(&RealDisk, settings, now, write, check)
    }

    /// How many backups that exist the next one would remove if only `settings.keep` stay. To be asked
    /// before the person keeps fewer, also while backups are off, because they can be switched on
    /// again. `None` if nobody can tell, for example while the drive is away or a backup runs. `clips`
    /// is how many the history holds, and `check` is the one of `run`. It is as slow as `run`, which
    /// has to wait for it.
    pub fn would_remove(
        &self,
        settings: &ScheduledBackup,
        clips: u64,
        check: impl Fn(&Path, Look) -> Option<u64>,
    ) -> Option<u64> {
        // Reading the list would make one.
        if !self.data_dir.join(ID_FILE).exists() {
            return Some(0);
        }
        let (_lock, tag, mut ours) = lock_and_read(&self.data_dir, &self.machine).ok()??;
        ours.retain(|b| b.tag == tag);
        if ours.is_empty() {
            return Some(0);
        }
        let folder = Some(Path::new(&settings.folder)).filter(|folder| folder.is_absolute())?;
        let names = RealDisk.list(folder).ok()?;
        let at = |backup: &Backup| folder.join(backup.name());
        ours.retain(|b| names.contains(&b.name()) && matches!(is_foreign(&at(b)), Ok(false)));
        ours.sort_by_key(|b| std::cmp::Reverse(b.number));
        Some(too_many(&ours, at, clips, settings.keep, &check).len() as u64)
    }

    fn run_on(
        &mut self,
        disk: &impl Disk,
        settings: &ScheduledBackup,
        now: SystemTime,
        mut write: impl FnMut(&Path) -> io::Result<()>,
        check: impl Fn(&Path, Look) -> Option<u64>,
    ) -> Ran {
        let Some(interval) = interval(settings.every) else {
            self.failure = None;
            self.foreign = None;
            // What a crash left would lie there for as long as this is off.
            if self.data_dir.join(COPY_FILE).exists() {
                let lock = lock_and_read(&self.data_dir, &self.machine);
                if matches!(lock, Ok(Some(_))) {
                    drop(PrivateCopy::new(&self.data_dir));
                }
            }
            return Ran {
                step: Step::Off,
                again_in: None,
                foreign: None,
            };
        };
        // Another folder is another try, and is told about afresh.
        self.failure.take_if(|f| f.folder != settings.folder);
        self.foreign.take_if(|folder| *folder != settings.folder);
        if let Some(failure) = &self.failure {
            // Either way round, so that a clock set back does not stretch the pause.
            let since = match now.duration_since(failure.at) {
                Ok(since) => since,
                Err(ahead) => ahead.duration(),
            };
            if let Some(left) = failure.pause.checked_sub(since).filter(|d| !d.is_zero()) {
                return Ran {
                    step: Step::Failed { tell: None },
                    again_in: Some(left),
                    foreign: None,
                };
            }
        }
        let told = self.foreign.clone();
        let attempt = self.attempt(disk, settings, interval, now, &mut write, &check);
        let foreign = (self.foreign.is_some() && self.foreign != told).then_some(Trouble::Foreign);
        match attempt {
            Ok((step, again_in)) => {
                if step != Step::Busy {
                    self.failure = None;
                }
                Ran {
                    step,
                    again_in: Some(again_in),
                    foreign,
                }
            }
            Err(trouble) => {
                let before = self.failure.as_ref();
                let pause = before.map_or(FIRST_PAUSE, |f| (f.pause * 2).min(LONGEST_PAUSE));
                let tell = (before.is_none_or(|f| f.told != trouble)).then_some(trouble);
                self.failure = Some(Failure {
                    at: now,
                    pause,
                    folder: settings.folder.clone(),
                    told: trouble,
                });
                Ran {
                    step: Step::Failed { tell },
                    again_in: Some(pause),
                    foreign,
                }
            }
        }
    }

    fn attempt(
        &mut self,
        disk: &impl Disk,
        settings: &ScheduledBackup,
        interval: Duration,
        now: SystemTime,
        write: &mut impl FnMut(&Path) -> io::Result<()>,
        check: &impl Fn(&Path, Look) -> Option<u64>,
    ) -> Result<(Step, Duration), Trouble> {
        // Locked until the end of this function, or until the process dies.
        let Some((id_file, tag, mut list)) =
            lock_and_read(&self.data_dir, &self.machine).map_err(|e| own_trouble(&e))?
        else {
            return Ok((Step::Busy, FIRST_PAUSE));
        };
        let copy = PrivateCopy::new(&self.data_dir);
        // A relative path would depend on where the app was started from.
        let folder = Path::new(&settings.folder);
        if !folder.is_absolute() {
            return Err(Trouble::NoFolder);
        }
        let prefix = format!("hoardling-backup-{tag}-");
        let names = disk.list(folder).map_err(|e| trouble(&e))?;
        let on_list = |name: &str| list.iter().find(|b| b.name() == name);
        let (mut ours, mut foreign, mut stuck) = (Vec::new(), false, None);
        for name in names.iter().filter(|name| name.starts_with(&prefix)) {
            let path = folder.join(name);
            match (disk.is_foreign(&path), on_list(name)) {
                (Ok(true), _) => foreign = true,
                (Ok(false), Some(backup)) => ours.push(backup.clone()),
                // Nobody can tell whose it is, so it does not count this time.
                (Err(_), Some(_)) => {}
                (_, None) if is_named_like_one(name, &prefix) => foreign = true,
                // We hold the lock, so it does not belong to a running backup.
                (Ok(false), None) if is_leftover(name, &names, |b| on_list(b).is_some()) => {
                    if let Err(e) = disk.remove(&path)
                        && name.ends_with(".tmp")
                    {
                        stuck = Some(trouble(&e));
                    }
                }
                (_, None) => {}
            }
        }
        self.foreign = foreign.then(|| settings.folder.clone());
        ours.sort_by_key(|b| std::cmp::Reverse(b.number));

        let at = |backup: &Backup| folder.join(backup.name());
        let holds_back = |b: &&Backup| {
            due_in(b.made(), settings.every, now) > Some(Duration::ZERO)
                && check(&at(b), b.look).is_some()
        };
        let recent = ours.iter().filter(holds_back).filter_map(Backup::made);
        if let Some(wait) = due_in(recent, settings.every, now).filter(|d| !d.is_zero()) {
            return Ok((Step::Waiting, wait));
        }
        // Where nothing can be deleted, each try would leave one more copy of the history.
        stuck.map_or(Ok(()), Err)?;

        let highest = list.iter().map(|b| b.number).max();
        let mut new = Backup {
            tag,
            number: highest.map_or(1, |number| number.saturating_add(1)),
            seconds: now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            look: Look::Whole,
        };
        // Others can guess a name and take it, or that of a file which belongs to it.
        while names.iter().any(|n| begins_with(n, &new.name())) {
            new.number = new.number.checked_add(1).ok_or(Trouble::Failed)?;
        }
        let name = new.name();
        let path = folder.join(&name);
        let temporary = folder.join(format!("{name}.tmp"));
        let source = new_private_file(&copy.0)
            .and_then(|file| {
                drop(file);
                write(&copy.0)
            })
            .and_then(|()| File::open(&copy.0))
            .map_err(|e| own_trouble(&e))?;
        let key = if is_encrypted(&copy.0).map_err(|e| own_trouble(&e))? {
            let history = self.data_dir.join(HISTORY);
            // A key file that is damaged opens nothing either.
            lock::login_blob(&history).map_err(|_| Trouble::NoKey)?;
            // With this damage the login still opens the history, but no password opens the backup.
            lock::check_key_file(&history).map_err(|_| Trouble::NoPassword)?;
            Some(File::open(key_file(&history)).map_err(|_| Trouble::NoKey)?)
        } else {
            None
        };
        let mut stays = false;
        let made = (|| {
            // First, because without it nobody can open the backup.
            let key = key.map(|key| NewFile::copy(disk, key, key_file(&path)));
            let key = key.transpose().map_err(|e| trouble(&e))?;
            let file = NewFile::copy(disk, source, temporary.clone()).map_err(|e| trouble(&e))?;
            // Before it has its name, because a backup that is not on the list stays for ever.
            list.push(new.clone());
            disk.write_list(&id_file, &list)
                .map_err(|e| own_trouble(&e))?;
            for made in key.iter().chain([&file]) {
                if !made.is_ours().map_err(|e| trouble(&e))? {
                    return Err(Trouble::Replaced);
                }
            }
            let clips = match file.rename(&path) {
                Ok(()) => {
                    let clips = check(&path, Look::Whole);
                    stays = clips.is_some() || disk.remove(&path).is_err();
                    clips.ok_or(Trouble::NotReadable)
                }
                Err(e) => {
                    // If only the answer of a network drive was lost, it has its name all the same.
                    stays = temporary.symlink_metadata().is_err();
                    remove_ours(disk, &temporary);
                    Err(trouble(&e))
                }
            };
            if let Some(key) = key.filter(|_| stays) {
                key.keep();
            }
            clips
        })();
        let clips = match made {
            Ok(clips) => clips,
            Err(trouble) => {
                // Its name can belong to a file of others now.
                if !stays {
                    list.retain(|b| *b != new);
                    let _ = disk.write_list(&id_file, &list);
                }
                return Err(trouble);
            }
        };
        // If this fails, it is read whole again, which harms nobody.
        if let Some(new) = list.last_mut() {
            new.look = Look::Quick;
        }
        let _ = disk.write_list(&id_file, &list);

        // Old ones go only once the new name is on the disk. Some file systems cannot say.
        if disk.flush_folder(folder).or_else(without_flushing).is_err() {
            let told = self.unflushed.replace(settings.folder.clone());
            let tell = (told.as_ref() != Some(&settings.folder)).then_some(Trouble::NotFlushed);
            return Ok((Step::Made { path, tell }, interval));
        }
        self.unflushed = None;
        let removed = prune(disk, &ours, at, clips, settings.keep, check);
        list.retain(|b| !removed.contains(b));
        // If it fails, a line too many stays, which harms nobody.
        let _ = disk.write_list(&id_file, &list);
        Ok((Step::Made { path, tell: None }, interval))
    }
}

/// Removes the backups that are too many, and says which. `ours` is newest first and lacks the one
/// just made, which holds `clips`.
fn prune(
    disk: &impl Disk,
    ours: &[Backup],
    at: impl Fn(&Backup) -> PathBuf,
    clips: u64,
    keep: u32,
    check: &impl Fn(&Path, Look) -> Option<u64>,
) -> Vec<Backup> {
    let mut removed = Vec::new();
    for old in too_many(ours, &at, clips, keep, check) {
        // One that stays now is tried again after the next backup.
        if disk.remove(&at(old)).is_ok() {
            remove_ours(disk, &key_file(&at(old)));
            removed.push(old.clone());
        }
    }
    removed
}

/// Which of them go for a new backup that holds `clips`.
fn too_many<'a>(
    ours: &'a [Backup],
    at: impl Fn(&Backup) -> PathBuf,
    clips: u64,
    keep: u32,
    check: &impl Fn(&Path, Look) -> Option<u64>,
) -> Vec<&'a Backup> {
    let keep = match keep {
        n @ 1..=MOST_KEPT => n,
        _ => MOST_KEPT,
    };
    let good: Vec<(&Backup, u64)> = ours
        .iter()
        .filter_map(|b| Some((b, check(&at(b), b.look)?)))
        .collect();
    // A history that lost most of its clips by mistake must not push out the last backup that
    // still has them. Damage in the clips shows only when it is read whole. If all are damaged, the
    // newest stays, since the drive can be the reason too.
    let from_before = || {
        let more = |held| held > clips.saturating_mul(2) && held >= clips.saturating_add(20);
        good.iter()
            .enumerate()
            .filter(move |(_, (_, held))| more(*held))
    };
    let before_the_loss = from_before()
        .find(|(_, (b, _))| check(&at(b), Look::Whole).is_some())
        .or_else(|| from_before().next())
        .map(|(place, _)| place);
    let old = good.iter().enumerate().skip(keep as usize - 1);
    old.filter(|(place, _)| Some(*place) != before_the_loss)
        .map(|(_, (backup, _))| *backup)
        .collect()
}

/// The history on its way into a backup, alone with us in the data folder. It goes in the end, and
/// what a crash left goes at the start.
struct PrivateCopy(PathBuf);

impl PrivateCopy {
    /// Only while `backup-id` is locked.
    fn new(data_dir: &Path) -> Self {
        let copy = PrivateCopy(data_dir.join(COPY_FILE));
        copy.remove();
        copy
    }

    fn remove(&self) {
        // The database's own side files too.
        for end in ["", "-journal", "-wal", "-shm"] {
            let _ = fs::remove_file(with_end(&self.0, end));
        }
    }
}

impl Drop for PrivateCopy {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Where the key file of an encrypted history or backup is.
pub(crate) fn key_file(history: &Path) -> PathBuf {
    with_end(history, ".key")
}

fn with_end(path: &Path, end: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(end);
    name.into()
}

/// A new file in the backup folder. It goes again unless it is kept or renamed, but nothing that
/// others put in its place goes with it.
struct NewFile<'a, D: Disk> {
    disk: &'a D,
    at: PathBuf,
    file: Option<File>,
}

impl<'a, D: Disk> NewFile<'a, D> {
    /// Copies into a file that only the user can open, and through the open file, so that one which
    /// others put in its place gets nothing.
    fn copy(disk: &'a D, mut from: File, at: PathBuf) -> io::Result<Self> {
        let file = Some(new_private_file(&at)?);
        let new = NewFile { disk, at, file };
        if let Some(mut file) = new.file.as_ref() {
            io::copy(&mut from, &mut file)?;
            disk.flush(file).or_else(without_flushing)?;
        }
        Ok(new)
    }

    fn is_still_there(&self) -> io::Result<bool> {
        let file = self.file.as_ref();
        file.map_or(Ok(false), |file| volume::is_same_file(file, &self.at))
    }

    /// Some drives show every file as one of another account. A backup there would never be counted
    /// or removed, so there is none.
    fn is_ours(&self) -> io::Result<bool> {
        Ok(self.is_still_there()? && !self.disk.is_foreign(&self.at)?)
    }

    fn keep(mut self) {
        self.file = None;
    }

    fn rename(mut self, to: &Path) -> io::Result<()> {
        // Not every drive renames an open file.
        self.file = None;
        self.disk.rename(&self.at, to)
    }
}

impl<D: Disk> Drop for NewFile<'_, D> {
    fn drop(&mut self) {
        if matches!(self.is_still_there(), Ok(true)) {
            let _ = self.disk.remove(&self.at);
        }
    }
}

fn remove_ours(disk: &impl Disk, path: &Path) {
    if matches!(disk.is_foreign(path), Ok(false)) {
        let _ = disk.remove(path);
    }
}

fn without_flushing(e: io::Error) -> io::Result<()> {
    if cannot_flush(&e) { Ok(()) } else { Err(e) }
}

fn cannot_flush(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
    )
}

/// `sync_all`, or plain `fsync` where the stronger call that macOS makes is refused, as on many
/// network shares.
fn sync(file: &File) -> io::Result<()> {
    let synced = file.sync_all();
    #[cfg(unix)]
    if synced.as_ref().is_err_and(cannot_flush) {
        use std::os::fd::AsRawFd;
        // SAFETY: the descriptor is open for as long as `file` lives.
        return match unsafe { libc::fsync(file.as_raw_fd()) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        };
    }
    synced
}

/// Whether a file with the name of a backup is not one of ours: a link, or a file of another
/// account. Such a file must not be opened, counted or removed.
///
/// Where a drive keeps no owners, as with FAT, or is on another computer, which can know the person
/// by another number, only a link is told apart. Whoever can write there can do everything else
/// to the backups anyway.
pub fn is_foreign(path: &Path) -> io::Result<bool> {
    if path.symlink_metadata()?.is_symlink() {
        return Ok(true);
    }
    let folder = path.parent().unwrap_or(path);
    Ok(!volume::is_remote(folder)?
        && volume::keeps_private(folder)?
        && volume::access(path, Links::Refuse)? == Access::Foreign)
}

/// When the newest backup was made that is on the list in `data_dir`, without those that are gone from
/// their folder. A folder that is not there now says nothing about them. It only reads, and fails while
/// a backup runs.
pub fn last(data_dir: &Path, folder: &Path) -> io::Result<Option<SystemTime>> {
    let list = match fs::read(data_dir.join(ID_FILE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        list => list?,
    };
    let has_folder = folder.is_dir();
    let is_there = |backup: &Backup| {
        !has_folder || matches!(is_foreign(&folder.join(backup.name())), Ok(false))
    };
    let list = String::from_utf8_lossy(&list);
    let backups = list.lines().filter_map(Backup::read).filter(is_there);
    Ok(backups.filter_map(|backup| backup.made()).max())
}

/// Not every drive tells capital letters apart.
fn begins_with(name: &str, start: &str) -> bool {
    let begins = name.get(..start.len());
    begins.is_some_and(|begins| begins.eq_ignore_ascii_case(start))
}

/// A backup on our list. All but `look` is part of its name.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Backup {
    /// One data folder can be used on two computers in turn, and each has its own backups.
    tag: String,
    /// Counts up with each backup, so that the order does not depend on the clock.
    number: u64,
    /// When it was made, since 1970.
    seconds: u64,
    /// `Whole` if it was not read whole when it was new: it was damaged and could not be removed, the
    /// drive's answer was lost, or Hoardling was ended. A fourth word in the list.
    look: Look,
}

impl Backup {
    fn read(line: &str) -> Option<Backup> {
        let (line, look) = match line.strip_suffix(UNREAD) {
            Some(line) => (line, Look::Whole),
            None => (line, Look::Quick),
        };
        let [tag, number, seconds] = line.split(' ').collect::<Vec<_>>()[..] else {
            return None;
        };
        Some(Backup {
            tag: tag.to_string(),
            number: number.parse().ok()?,
            seconds: seconds.parse().ok()?,
            look,
        })
    }

    fn name(&self) -> String {
        let Backup {
            tag,
            number,
            seconds,
            ..
        } = self;
        format!("hoardling-backup-{tag}-{number:06}-{seconds}.db")
    }

    fn made(&self) -> Option<SystemTime> {
        UNIX_EPOCH.checked_add(Duration::from_secs(self.seconds))
    }
}

/// When a backup with this file name was made, whichever copy of the app made it.
pub fn made_at(name: &str) -> Option<SystemTime> {
    let name = name
        .strip_prefix("hoardling-backup-")?
        .strip_suffix(".db")?;
    let (rest, seconds) = name.rsplit_once('-')?;
    let (_, number) = rest.rsplit_once('-')?;
    number.parse::<u64>().ok()?;
    UNIX_EPOCH.checked_add(Duration::from_secs(seconds.parse().ok()?))
}

fn is_named_like_one(name: &str, prefix: &str) -> bool {
    let numbers = name
        .strip_prefix(prefix)
        .and_then(|n| n.strip_suffix(".db"));
    numbers.is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit() || b == b'-'))
}

/// Whether a backup that was never finished has left this behind. The key file of one that is on
/// the list stays without it: it may only have been moved, and nobody can open it without that file.
fn is_leftover(name: &str, names: &[String], on_list: impl Fn(&str) -> bool) -> bool {
    let is_alone = |backup: &str| {
        backup.ends_with(".db") && !names.iter().any(|n| n == backup) && !on_list(backup)
    };
    name.ends_with(".db.tmp") || name.strip_suffix(".key").is_some_and(is_alone)
}

/// The locked file, the tag for the names, and the list. `None` when another run holds the lock.
/// The tag depends on the machine and the data folder's own path too, so that a copy of that folder
/// is a different copy of the app.
fn lock_and_read(
    data_dir: &Path,
    machine: &str,
) -> io::Result<Option<(impl Deref<Target = File>, String, Vec<Backup>)>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data_dir.join(ID_FILE))?;
    let lock = match hold_lock(file) {
        Ok(lock) => lock,
        Err(TryLockError::WouldBlock) => return Ok(None),
        Err(TryLockError::Error(e)) => return Err(e),
    };
    let mut file = &*lock;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    if bytes.len() < ID_LENGTH || !bytes[..ID_LENGTH].iter().all(u8::is_ascii_hexdigit) {
        bytes = format!("{:016x}", RandomState::new().hash_one(SystemTime::now())).into_bytes();
        file.rewind()?;
        file.write_all(&bytes)?;
        file.set_len(ID_LENGTH as u64)?;
        file.sync_all()?;
    }
    let list = String::from_utf8_lossy(&bytes.split_off(ID_LENGTH))
        .lines()
        .filter_map(Backup::read)
        .collect();
    bytes.extend_from_slice(machine.as_bytes());
    bytes.push(0);
    // One spelling for each folder, whatever way the app was started.
    bytes.extend_from_slice(data_dir.canonicalize()?.as_os_str().as_encoded_bytes());
    let tag = blake3::hash(&bytes).to_hex()[..16].to_string();
    Ok(Some((lock, tag, list)))
}

fn trouble(error: &io::Error) -> Trouble {
    use io::ErrorKind::*;
    match error.kind() {
        NotFound | NotADirectory => Trouble::Missing,
        PermissionDenied | ReadOnlyFilesystem => Trouble::NotWritable,
        StorageFull | QuotaExceeded | FileTooLarge => Trouble::Full,
        _ => Trouble::Failed,
    }
}

fn own_trouble(error: &io::Error) -> Trouble {
    match trouble(error) {
        Trouble::Full => Trouble::NoRoom,
        Trouble::Failed => Trouble::Failed,
        _ => Trouble::OwnFolder,
    }
}

/// The calls on the backup folder and the one that writes the list, so that a test can make each of
/// them fail.
trait Disk {
    /// Leaves the id alone, so that a full drive or a crash cannot take all backups from us.
    fn write_list(&self, mut file: &File, list: &[Backup]) -> io::Result<()> {
        let lines: String = list
            .iter()
            .map(|b| {
                let unread = if b.look == Look::Whole { UNREAD } else { "" };
                format!("\n{} {} {}{unread}", b.tag, b.number, b.seconds)
            })
            .collect();
        file.seek(SeekFrom::Start(ID_LENGTH as u64))?;
        file.write_all(lines.as_bytes())?;
        file.set_len((ID_LENGTH + lines.len()) as u64)?;
        file.sync_all()
    }

    /// The file names in a folder.
    fn list(&self, folder: &Path) -> io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(folder)? {
            // A name that is not text is none of ours.
            if let Ok(name) = entry?.file_name().into_string() {
                names.push(name);
            }
        }
        Ok(names)
    }

    fn is_foreign(&self, file: &Path) -> io::Result<bool> {
        is_foreign(file)
    }

    fn flush(&self, file: &File) -> io::Result<()> {
        sync(file)
    }

    /// An error if there is a file at `to`. The one at `from` stays then.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        #[cfg(windows)]
        let (from, to) = (&verbatim(from), &verbatim(to));
        let mut temporary = TempPath::try_from_path(from)?;
        temporary.disable_cleanup(true);
        temporary.persist_noclobber(to).or_else(|failed| {
            // Some drives, such as exFAT on macOS, cannot rename without replacing. Looking first
            // leaves only a very short gap there.
            if to.symlink_metadata().is_ok() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            fs::rename(failed.path.keep()?, to)
        })
    }

    // Windows cannot open a folder this way.
    fn flush_folder(&self, folder: &Path) -> io::Result<()> {
        if cfg!(unix) {
            sync(&File::open(folder)?)?;
        }
        Ok(())
    }

    fn remove(&self, file: &Path) -> io::Result<()> {
        fs::remove_file(file)
    }
}

struct RealDisk;

impl Disk for RealDisk {}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::io::ErrorKind;

    use hoardling_core::{Capture, Format, Origin, Store};

    use super::*;
    use crate::data_folder::tests::{give_away, of};

    const GOOD: &str = "ours";

    fn at(days: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs((1000 + days) * DAY)
    }

    fn days(n: u64) -> Duration {
        Duration::from_secs(n * DAY)
    }

    /// A good file says `ours`, and may say how many clips it holds after that. If it says `hurt` at
    /// its end, only a whole look finds that out.
    fn held(path: &Path) -> Option<u64> {
        let text = fs::read_to_string(path).ok()?;
        let clips = text.strip_prefix(GOOD)?.split_whitespace().next();
        Some(clips.and_then(|n| n.parse().ok()).unwrap_or(0))
    }

    fn check(path: &Path, look: Look) -> Option<u64> {
        let hurt = fs::read_to_string(path).ok()?.ends_with("hurt");
        held(path).filter(|_| look == Look::Quick || !hurt)
    }

    fn write(path: &Path) -> io::Result<()> {
        fs::write(path, GOOD)
    }

    #[test]
    fn every_trouble_has_its_own_sentence_in_both_languages() {
        use Trouble::*;
        let all = [
            NoFolder,
            Missing,
            NotWritable,
            Full,
            NotReadable,
            Failed,
            NotFlushed,
            Replaced,
            Foreign,
            OwnFolder,
            NoRoom,
            NoKey,
            NoPassword,
        ];
        let langs = ["en", "de"].map(|code| Lang::new(code, &[]));
        let mut said: Vec<String> = langs
            .iter()
            .flat_map(|lang| all.map(|trouble| trouble.sentence(lang)))
            .collect();
        assert!(said.iter().all(|s| !s.contains("backup.")), "{said:?}");
        said.sort();
        said.dedup();
        assert_eq!(said.len(), 2 * all.len());
    }

    struct Setup {
        data: tempfile::TempDir,
        folder: tempfile::TempDir,
        plan: BackupPlan,
        settings: ScheduledBackup,
    }

    impl Setup {
        fn new(keep: u32) -> Self {
            let data = tempfile::tempdir().unwrap();
            let folder = tempfile::tempdir().unwrap();
            Setup {
                plan: BackupPlan::new(data.path().to_path_buf(), "this machine"),
                settings: ScheduledBackup {
                    every: Every::Day,
                    folder: folder.path().to_str().unwrap().to_string(),
                    keep,
                },
                data,
                folder,
            }
        }

        fn run(&mut self, day: u64) -> Ran {
            self.plan.run(&self.settings, at(day), write, check)
        }

        fn made(&mut self, day: u64) -> PathBuf {
            match self.run(day).step {
                Step::Made { path, .. } => path,
                other => panic!("day {day}: {other:?}"),
            }
        }

        /// A backup of a history with this many clips.
        fn holding(&mut self, day: u64, clips: u64) -> PathBuf {
            let write = |path: &Path| fs::write(path, format!("{GOOD} {clips}"));
            match self.plan.run(&self.settings, at(day), write, check).step {
                Step::Made { path, .. } => path,
                other => panic!("day {day}: {other:?}"),
            }
        }

        fn kept_private(&self) -> Vec<String> {
            RealDisk.list(self.data.path()).unwrap()
        }

        /// The number and the time of each backup on the list.
        fn listed(&self) -> Vec<String> {
            let file = fs::read_to_string(self.data.path().join(ID_FILE)).unwrap();
            let lines = file.lines().skip(1);
            lines
                .map(|line| line.split_once(' ').unwrap().1.to_string())
                .collect()
        }

        fn names(&self) -> Vec<String> {
            let mut names = RealDisk.list(self.folder.path()).unwrap();
            names.sort();
            names
        }
    }

    #[test]
    fn due_after_one_interval_and_never_when_off() {
        assert_eq!(due_in([], Every::Off, at(0)), None);
        assert_eq!(due_in([], Every::Day, at(0)), Some(Duration::ZERO));
        assert_eq!(due_in([at(0)], Every::Day, at(0)), Some(days(1)));
        assert_eq!(due_in([at(0)], Every::Day, at(1)), Some(Duration::ZERO));
        assert_eq!(due_in([at(0), at(3)], Every::Week, at(4)), Some(days(6)));
    }

    #[test]
    fn wrong_clocks_neither_stop_nor_repeat_backups() {
        // Far ahead: ignored. Slightly ahead: waits less than two intervals.
        assert_eq!(due_in([at(400)], Every::Day, at(0)), Some(Duration::ZERO));
        assert_eq!(due_in([at(400), at(0)], Every::Day, at(0)), Some(days(1)));
        let slightly = at(0) + Duration::from_secs(60);
        assert_eq!(
            due_in([slightly], Every::Day, at(0)),
            Some(days(1) + Duration::from_secs(60))
        );
    }

    #[test]
    fn backup_runs_when_due() {
        let mut s = Setup::new(5);
        s.made(0);
        assert_eq!(s.run(0).step, Step::Waiting);
        assert_eq!(s.run(0).again_in, Some(days(1)));
        s.made(1);
        assert_eq!(s.names().len(), 2);
    }

    // A folder that others use is a fine place for backups, and stays as it is.
    #[test]
    fn a_backup_is_only_for_the_user_and_the_folder_stays_open() {
        use crate::data_folder::tests::open_up;
        let mut s = Setup::new(5);
        open_up(s.folder.path());
        let write = |path: &Path| {
            assert_eq!(of(path), Access::Private);
            write(path)
        };
        let ran = s.plan.run(&s.settings, at(0), write, check);
        let Step::Made { path, .. } = ran.step else {
            panic!("{ran:?}")
        };
        assert_eq!(of(&path), Access::Private);
        assert_eq!(s.kept_private(), [ID_FILE]);
        assert_eq!(of(s.folder.path()), Access::Open);
    }

    #[test]
    fn off_touches_nothing() {
        let mut s = Setup::new(5);
        s.settings.every = Every::Off;
        let ran = s.run(0);
        assert_eq!((ran.step, ran.again_in), (Step::Off, None));
        assert!(s.names().is_empty());
        assert!(!s.data.path().join(ID_FILE).exists());
    }

    #[test]
    fn old_backups_go_but_the_newest_stays() {
        let mut s = Setup::new(2);
        let made: Vec<_> = (0..4).map(|day| s.made(day)).collect();
        assert!(!made[0].exists() && !made[1].exists());
        assert!(made[2].exists() && made[3].exists());
    }

    #[test]
    fn the_number_of_backups_that_would_go_is_the_number_that_goes() {
        let would_go = |s: &Setup, keep, clips| {
            let settings = ScheduledBackup {
                keep,
                ..s.settings.clone()
            };
            s.plan.would_remove(&settings, clips, check)
        };
        // None were ever made, and asking leaves nothing behind.
        let mut s = Setup::new(10);
        assert_eq!(would_go(&s, 1, 0), Some(0));
        assert!(s.kept_private().is_empty());

        let first = s.holding(0, 500);
        let damaged = s.holding(1, 3);
        let gone = s.holding(2, 3);
        for day in 3..6 {
            s.holding(day, 3);
        }
        fs::write(damaged, "not ours").unwrap();
        fs::remove_file(gone).unwrap();
        // One of the four that are left holds what was lost, so it stays.
        for (keep, go) in [(1, 3), (2, 2), (3, 1), (4, 0), (10, 0)] {
            assert_eq!(would_go(&s, keep, 3), Some(go), "{keep}");
        }
        assert_eq!(would_go(&s, 1, 500), Some(4));
        // They may be switched on again.
        s.settings.every = Every::Off;
        assert_eq!(would_go(&s, 2, 3), Some(2));
        s.settings.every = Every::Day;

        let before = s.names();
        s.settings.keep = 2;
        let new = s.holding(6, 3);
        let new = new.file_name().unwrap().to_str().unwrap().to_string();
        let after = s.names();
        assert_eq!(
            before.iter().filter(|name| !after.contains(name)).count(),
            2
        );
        assert!(after.contains(&new) && first.exists());

        // The drive is away, and a relative folder is none.
        for folder in [
            "",
            "backups",
            s.folder.path().join("away").to_str().unwrap(),
        ] {
            s.settings.folder = folder.to_string();
            assert_eq!(would_go(&s, 1, 3), None, "{folder}");
        }
    }

    #[test]
    fn nobody_can_tell_what_would_go_while_a_backup_runs() {
        let mut s = Setup::new(5);
        s.made(0);
        let _running = lock_and_read(s.data.path(), "this machine").unwrap();
        assert_eq!(s.plan.would_remove(&s.settings, 0, check), None);
    }

    #[test]
    fn a_clock_set_back_keeps_the_latest_written() {
        let mut s = Setup::new(1);
        s.made(500);
        let after = s.made(3);
        assert_eq!(s.names(), [after.file_name().unwrap().to_str().unwrap()]);
        assert_eq!(s.run(3).step, Step::Waiting);
    }

    #[test]
    fn a_wrong_number_to_keep_removes_nothing() {
        for keep in [0, MOST_KEPT + 1, u32::MAX] {
            let mut s = Setup::new(keep);
            for day in 0..3 {
                s.made(day);
            }
            assert_eq!(s.names().len(), 3, "{keep}");
        }
    }

    #[test]
    fn foreign_files_in_the_folder_are_left_alone() {
        let mut s = Setup::new(1);
        let first = s.made(0);
        let name = first.file_name().unwrap().to_str().unwrap();
        let foreign = [
            "notes.txt".to_string(),
            "history.db".to_string(),
            "x.tmp".to_string(),
            "other.db.tmp".to_string(),
            "hoardling-backup-0000000000000000-000001-5.db.tmp".to_string(),
            format!("copy of {name}"),
            name.replace(".db", " (2).db"),
        ];
        for other in &foreign {
            fs::write(s.folder.path().join(other), GOOD).unwrap();
        }
        // Our name on something that does not open as ours.
        let broken = s.folder.path().join(name.replace("-000001-", "-000000-"));
        fs::write(&broken, "something else").unwrap();
        s.made(1);
        s.made(2);
        assert!(foreign.iter().all(|f| s.folder.path().join(f).exists()));
        assert!(broken.exists() && !first.exists());
        assert_eq!(s.names().len(), foreign.len() + 2);
    }

    #[test]
    fn a_broken_backup_does_not_hold_the_next_one_back() {
        let mut s = Setup::new(5);
        fs::write(s.made(0), "damaged").unwrap();
        s.made(0);
    }

    #[test]
    fn two_copies_keep_their_own_backups() {
        let mut one = Setup::new(1);
        let mut two = Setup::new(1);
        two.settings.folder = one.settings.folder.clone();
        let first = one.made(0);
        let other = two.made(0);
        let second = one.made(1);
        assert!(other.exists() && second.exists() && !first.exists());
    }

    #[test]
    fn a_copied_data_folder_is_another_copy() {
        let mut one = Setup::new(1);
        let mut two = Setup::new(1);
        two.settings.folder = one.settings.folder.clone();
        let first = one.made(0);
        fs::copy(one.data.path().join(ID_FILE), two.data.path().join(ID_FILE)).unwrap();
        two.made(0);
        assert!(first.exists());
    }

    #[test]
    fn leftovers_go_but_not_those_of_a_running_backup() {
        let mut s = Setup::new(5);
        let made = s.made(0);
        let ours = format!("{}.tmp", made.display());
        fs::write(&ours, "half").unwrap();

        let running = File::open(s.data.path().join(ID_FILE)).unwrap();
        running.lock().unwrap();
        assert_eq!(s.run(5).step, Step::Busy);
        assert!(Path::new(&ours).exists());
        drop(running);

        assert_eq!(s.run(0).step, Step::Waiting);
        assert!(!Path::new(&ours).exists());
        assert!(made.exists());
    }

    /// Nothing in the folder can be deleted.
    struct AddOnly {
        renames: bool,
    }

    impl Disk for AddOnly {
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            if self.renames {
                return RealDisk.rename(from, to);
            }
            Err(ErrorKind::PermissionDenied.into())
        }
        fn remove(&self, _: &Path) -> io::Result<()> {
            Err(ErrorKind::PermissionDenied.into())
        }
    }

    // Some shares are set up like this on purpose.
    #[test]
    fn a_folder_where_nothing_can_be_deleted_gets_one_unfinished_backup_and_no_more() {
        let disk = AddOnly { renames: false };
        let mut s = Setup::new(1);
        give_key(&s);
        for day in 0..3 {
            s.plan.failure = None;
            let ran = (s.plan).run_on(&disk, &s.settings, at(day), noise, |_, _| Some(1));
            let tell = Some(Trouble::NotWritable);
            assert_eq!(ran.step, Step::Failed { tell });
            assert_eq!(s.names().len(), 2, "{day}: {:?}", s.names());
        }
        s.plan.failure = None;
        let made = s.made(3);
        assert_eq!(s.names().len(), 1);
        // Nobody needs to hear of it while no backup is due.
        fs::write(format!("{}.tmp", made.display()), "half").unwrap();
        let ran = s.plan.run_on(&disk, &s.settings, at(3), write, check);
        assert_eq!(ran.step, Step::Waiting);
    }

    // A virus scanner can have it open at that moment.
    #[test]
    fn a_new_backup_that_is_damaged_and_stays_does_not_count() {
        let mut s = Setup::new(2);
        let good = s.made(0);
        let hurt = |path: &Path| fs::write(path, "ours 1 hurt");
        let disk = AddOnly { renames: true };
        let ran = s.plan.run_on(&disk, &s.settings, at(1), hurt, check);
        let tell = Some(Trouble::NotReadable);
        assert_eq!(ran.step, Step::Failed { tell });
        assert_eq!(s.names().len(), 2);
        s.plan.failure = None;
        s.made(1);
        assert!(good.exists());
        s.made(2);
        assert!(!good.exists());
        assert_eq!((s.names().len(), s.plan.foreign), (3, None));
    }

    #[test]
    fn missing_folder_is_reported_once() {
        let mut s = Setup::new(5);
        let folder = s.folder.path().join("unplugged");
        s.settings.folder = folder.to_str().unwrap().to_string();
        let mut now = at(0);
        let mut pauses = Vec::new();
        for attempt in 0..9 {
            let ran = s.plan.run(&s.settings, now, write, check);
            let tell = (attempt == 0).then_some(Trouble::Missing);
            assert_eq!(ran.step, Step::Failed { tell }, "{attempt}");
            let pause = ran.again_in.unwrap();
            // Asking early changes nothing.
            let early = s.plan.run(&s.settings, now + pause / 2, write, check);
            assert_eq!(early.again_in, Some(pause - pause / 2));
            pauses.push(pause.as_secs() / 60);
            now += pause;
        }
        assert_eq!(pauses, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        assert!(!folder.exists());
        fs::create_dir(&folder).unwrap();
        let ran = s.plan.run(&s.settings, now, write, check);
        assert!(matches!(ran.step, Step::Made { .. }));
    }

    #[test]
    fn a_new_folder_or_a_clock_set_back_ends_the_pause() {
        let mut s = Setup::new(5);
        let good = s.settings.folder.clone();
        s.settings.folder = format!("{good}/gone");
        s.run(10);
        assert!(matches!(s.run(3).step, Step::Failed { .. }));
        assert_eq!(s.run(3).again_in, Some(FIRST_PAUSE * 2));
        s.settings.folder = good;
        s.made(3);
    }

    #[test]
    fn a_folder_that_is_not_chosen_is_not_guessed() {
        for folder in ["", "backups"] {
            let mut s = Setup::new(5);
            s.settings.folder = folder.to_string();
            assert_eq!(
                s.run(0).step,
                Step::Failed {
                    tell: Some(Trouble::NoFolder)
                }
            );
        }
    }

    #[test]
    fn a_failed_write_keeps_the_old_ones_and_says_why() {
        let cases = [
            (ErrorKind::StorageFull, Trouble::NoRoom),
            (ErrorKind::PermissionDenied, Trouble::OwnFolder),
            (ErrorKind::Other, Trouble::Failed),
        ];
        for (kind, sentence) in cases {
            let mut s = Setup::new(1);
            let old = s.made(0);
            let failing = |path: &Path| {
                fs::write(path, "half")?;
                Err(kind.into())
            };
            let ran = s.plan.run(&s.settings, at(1), failing, check);
            assert_eq!(
                ran.step,
                Step::Failed {
                    tell: Some(sentence)
                }
            );
            assert!(old.exists());
            assert_eq!(s.names().len(), 1);
            assert_eq!(s.kept_private(), [ID_FILE]);
        }
    }

    #[test]
    fn a_full_backup_folder_keeps_the_old_ones_and_says_so() {
        let mut s = Setup::new(1);
        let old = s.made(0);
        let disk = Recording {
            flush: Some(ErrorKind::StorageFull),
            ..Recording::default()
        };
        let tell = Some(Trouble::Full);
        assert_eq!(disk.run(&mut s, 1), Step::Failed { tell });
        assert!(old.exists());
        assert_eq!((s.names().len(), s.listed().len()), (1, 1));
        assert_eq!(s.kept_private(), [ID_FILE]);
    }

    #[test]
    fn what_a_crash_left_in_the_data_folder_goes_also_when_off() {
        let mut s = Setup::new(5);
        s.made(0);
        for every in [Every::Day, Every::Off] {
            for end in ["", "-journal"] {
                fs::write(s.data.path().join(format!("{COPY_FILE}{end}")), "half").unwrap();
            }
            s.settings.every = every;
            s.run(0);
            assert_eq!(s.kept_private(), [ID_FILE], "{every:?}");
        }
    }

    #[test]
    fn a_backup_that_does_not_open_is_not_kept() {
        let mut s = Setup::new(1);
        let old = s.made(0);
        let garbage = |path: &Path| fs::write(path, "garbage");
        let ran = s.plan.run(&s.settings, at(1), garbage, check);
        assert_eq!(
            ran.step,
            Step::Failed {
                tell: Some(Trouble::NotReadable)
            }
        );
        assert!(old.exists());
        assert_eq!(s.names().len(), 1);
    }

    #[test]
    fn one_backup_from_before_the_history_shrank_stays() {
        let mut s = Setup::new(5);
        let older = s.holding(0, 100);
        let newest_big = s.holding(1, 90);
        s.settings.keep = 1;
        let small: Vec<_> = (2..5).map(|day| s.holding(day, 1)).collect();
        assert!(!older.exists() && newest_big.exists());
        assert!(!small[0].exists() && !small[1].exists() && small[2].exists());
        assert_eq!(s.names().len(), 2);
    }

    #[test]
    fn a_damaged_backup_from_before_a_loss_takes_no_place_of_a_good_one() {
        let mut s = Setup::new(5);
        let good = s.holding(0, 100);
        let damaged = s.holding(1, 90);
        fs::write(&damaged, "ours 90 hurt").unwrap();
        s.settings.keep = 1;
        s.holding(2, 1);
        assert!(good.exists() && !damaged.exists());
        // A look can also fail because of the drive, and this one is all there is.
        fs::write(&good, "ours 100 hurt").unwrap();
        s.holding(3, 1);
        assert!(good.exists());
        assert_eq!(s.names().len(), 2);
    }

    #[test]
    fn a_small_loss_keeps_nothing_extra() {
        for (before, after, stays) in [(20, 0, true), (19, 0, false), (100, 50, false)] {
            let mut s = Setup::new(1);
            let old = s.holding(0, before);
            s.holding(1, after);
            assert_eq!(old.exists(), stays, "{before} {after}");
        }
    }

    /// A file of another account that has one of our names and opens as a history.
    fn planted(s: &Setup, name: &str, clips: u64) -> PathBuf {
        let path = s.folder.path().join(name);
        fs::write(&path, format!("{GOOD} {clips}")).unwrap();
        give_away(&path);
        path
    }

    /// A folder in which every file with one of these words in it belongs to another account.
    struct Theirs(&'static [&'static str]);

    impl Disk for Theirs {
        fn is_foreign(&self, file: &Path) -> io::Result<bool> {
            let text = String::from_utf8_lossy(&fs::read(file)?).into_owned();
            Ok(self.0.iter().any(|word| text.contains(word)))
        }
    }

    /// A folder in which nobody can tell the owner of this file.
    struct Unsure(PathBuf);

    impl Disk for Unsure {
        fn is_foreign(&self, file: &Path) -> io::Result<bool> {
            if file == self.0 {
                return Err(ErrorKind::Other.into());
            }
            RealDisk.is_foreign(file)
        }
    }

    fn numbered(made: &Path, number: u64, seconds: u64) -> String {
        let name = made.file_name().unwrap().to_str().unwrap();
        let prefix = name.rsplitn(3, '-').last().unwrap();
        format!("{prefix}-{number:06}-{seconds}.db")
    }

    fn seconds(day: u64) -> u64 {
        at(day).duration_since(UNIX_EPOCH).unwrap().as_secs()
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn files_of_another_account_do_not_push_out_our_backups() {
        let mut s = Setup::new(3);
        let ours: Vec<_> = (0..3).map(|day| s.made(day)).collect();
        for number in 10..13 {
            let name = numbered(&ours[0], number, seconds(0));
            planted(&s, &name, 0);
        }
        s.made(4);
        assert!(!ours[0].exists() && ours[1].exists() && ours[2].exists());
        assert_eq!(s.names().len(), 6);
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn a_file_of_another_account_does_not_hold_a_backup_back() {
        let mut s = Setup::new(3);
        let first = s.made(0);
        for day in 1..4 {
            let name = numbered(&first, 100 + day, seconds(day));
            planted(&s, &name, 1000);
            s.made(day);
        }
    }

    // A hard link belongs to the owner of the file it leads to, and here that is us.
    #[test]
    fn hard_links_with_our_names_do_not_push_out_our_backups() {
        let mut s = Setup::new(3);
        let ours: Vec<_> = (0..3).map(|day| s.made(day)).collect();
        for number in 10..13 {
            let name = numbered(&ours[0], number, seconds(0));
            fs::hard_link(&ours[0], s.folder.path().join(name)).unwrap();
        }
        let ran = s.run(4);
        assert!(matches!(ran.step, Step::Made { .. }), "{ran:?}");
        assert!(!ours[0].exists() && ours[1].exists() && ours[2].exists());
        assert_eq!(s.names().len(), 6);
        assert_eq!(ran.foreign, Some(Trouble::Foreign));
    }

    #[test]
    fn a_hard_link_with_the_present_time_does_not_hold_a_backup_back() {
        let mut s = Setup::new(3);
        let first = s.made(0);
        for day in 1..4 {
            let name = numbered(&first, 100 + day, seconds(day));
            fs::hard_link(&first, s.folder.path().join(name)).unwrap();
            s.made(day);
        }
    }

    #[test]
    fn two_sticks_in_turn_keep_the_same_number_each() {
        let mut s = Setup::new(3);
        let other = tempfile::tempdir().unwrap();
        let other = other.path().to_str().unwrap().to_string();
        let sticks = [s.settings.folder.clone(), other];
        for day in 0..12 * 7 {
            s.settings.folder = sticks[day / 7 % 2].clone();
            s.made(day as u64);
            assert_eq!(s.plan.foreign, None, "{day}");
        }
        for stick in sticks {
            assert_eq!(RealDisk.list(Path::new(&stick)).unwrap().len(), 3);
        }
    }

    // Such as a portable copy on a stick.
    #[test]
    fn two_computers_with_one_data_folder_keep_the_same_number_each() {
        let mut s = Setup::new(1);
        for week in 0..10 {
            let machine = ["this machine", "that machine"][week % 2];
            s.plan = BackupPlan::new(s.data.path().to_path_buf(), machine);
            s.made(7 * week as u64);
            assert_eq!(s.plan.foreign, None, "{week}");
        }
        assert_eq!(s.names().len(), 2);
    }

    #[test]
    fn a_folder_that_shows_nothing_for_once_costs_no_backup_its_place() {
        struct Empty;
        impl Disk for Empty {
            fn list(&self, _: &Path) -> io::Result<Vec<String>> {
                Ok(Vec::new())
            }
        }
        let mut s = Setup::new(3);
        for day in 0..3 {
            s.made(day);
        }
        let ran = s.plan.run_on(&Empty, &s.settings, at(3), write, check);
        assert!(matches!(ran.step, Step::Made { .. }), "{ran:?}");
        assert_eq!(s.names().len(), 4);
        s.made(4);
        assert_eq!((s.names().len(), s.plan.foreign), (3, None));
    }

    #[test]
    fn the_last_backup_is_the_newest_that_is_on_the_list_and_still_there() {
        let mut s = Setup::new(3);
        let folder = s.settings.folder.clone();
        let last = |data: &Path, folder: &str| last(data, Path::new(folder)).unwrap();
        assert_eq!(last(s.data.path(), &folder), None);
        s.made(0);
        let newest = s.made(1);
        // Whoever can write there can make files with such names.
        let theirs = "hoardling-backup-0000000000000000-000009-9999999999.db";
        fs::write(Path::new(&folder).join(theirs), GOOD).unwrap();
        assert_eq!(last(s.data.path(), &folder), Some(at(1)));
        assert_eq!(last(s.data.path(), "no such folder"), Some(at(1)));
        fs::remove_file(newest).unwrap();
        assert_eq!(last(s.data.path(), &folder), Some(at(0)));
    }

    #[test]
    fn a_folder_that_is_chosen_again_still_has_our_backups() {
        let mut s = Setup::new(2);
        let first = s.settings.folder.clone();
        let other = tempfile::tempdir().unwrap();
        for (day, folder) in [first.as_str(), other.path().to_str().unwrap(), &first]
            .into_iter()
            .flat_map(|folder| [folder; 2])
            .enumerate()
        {
            s.settings.folder = folder.to_string();
            s.made(day as u64);
        }
        assert_eq!((s.names().len(), s.plan.foreign), (2, None));
    }

    // Whoever may delete in the folder can put a file of theirs at any name in it.
    #[test]
    fn the_history_is_never_written_to_a_name_in_the_backup_folder() {
        let mut s = Setup::new(3);
        let (data, folder) = (s.data.path().to_path_buf(), s.folder.path().to_path_buf());
        let write = |path: &Path| {
            assert_eq!(path.parent(), Some(&*data));
            assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
            write(path)
        };
        let ran = s.plan.run(&s.settings, at(0), write, check);
        assert!(matches!(ran.step, Step::Made { .. }), "{ran:?}");
    }

    // The name of the next backup can be guessed, up to the second.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn a_new_backup_replaces_no_file_and_no_number_stops_it() {
        let mut s = Setup::new(3);
        let first = s.made(0);
        let mut theirs = Vec::new();
        for number in [2, 3, u64::MAX] {
            let name = numbered(&first, number, seconds(1));
            theirs.push(planted(&s, &name, 7));
        }
        // SQLite would read this into a new backup with number 4.
        let log = numbered(&first, 4, seconds(1)) + "-wal";
        let log = planted(&s, &log, 0);
        let second = s.made(1);
        let third = s.made(2);
        assert!(theirs.iter().all(|path| held(path) == Some(7)));
        assert!(!theirs.contains(&second));
        let name = second.file_name().unwrap().to_str().unwrap();
        assert!(!log.to_str().unwrap().contains(name));
        assert_eq!(s.names().len(), 7);
        assert!(second.exists() && third.exists());
    }

    #[test]
    fn files_of_others_are_told_about_once_and_left_alone() {
        let mut s = Setup::new(1);
        let first = s.made(0);
        let theirs = Theirs(&["1000"]);
        let names = [
            numbered(&first, 9, seconds(1)),
            numbered(&first, u64::MAX, seconds(1)),
            format!("{}.tmp", numbered(&first, 9, seconds(1))),
        ];
        let plant = || {
            for name in &names {
                fs::write(s.folder.path().join(name), format!("{GOOD} 1000")).unwrap();
            }
        };
        plant();
        let mut told = Vec::new();
        for day in [0, 0, 1, 2] {
            let ran = s.plan.run_on(&theirs, &s.settings, at(day), write, check);
            told.push((matches!(ran.step, Step::Made { .. }), ran.foreign));
        }
        let want = [
            (false, Some(Trouble::Foreign)),
            (false, None),
            (true, None),
            (true, None),
        ];
        assert_eq!(told, want);
        assert!(names.iter().all(|n| s.folder.path().join(n).exists()));
        assert_eq!(s.names().len(), names.len() + 1);

        for name in &names {
            fs::remove_file(s.folder.path().join(name)).unwrap();
        }
        let ran = s.plan.run_on(&theirs, &s.settings, at(2), write, check);
        assert_eq!(ran.foreign, None);
        plant();
        let ran = s.plan.run_on(&theirs, &s.settings, at(2), write, check);
        assert_eq!(ran.foreign, Some(Trouble::Foreign));
    }

    #[test]
    fn a_folder_has_foreign_files_until_it_is_clean_or_no_longer_the_one() {
        let mut s = Setup::new(1);
        let first = s.made(0);
        let folder = s.settings.folder.clone();
        let theirs = s.folder.path().join(numbered(&first, 9, seconds(1)));
        assert_eq!(s.plan.foreign(), None);
        let still = |s: &mut Setup| {
            fs::write(&theirs, GOOD).unwrap();
            s.settings.folder = folder.clone();
            s.settings.every = Every::Day;
            // Told once, and still so.
            assert_eq!(s.run(0).foreign, Some(Trouble::Foreign));
            assert_eq!(s.run(0).foreign, None);
            assert_eq!(s.plan.foreign(), Some(Path::new(&folder)));
        };

        still(&mut s);
        fs::remove_file(&theirs).unwrap();
        s.run(0);
        assert_eq!(s.plan.foreign(), None);

        // Also if the other folder cannot be looked at.
        still(&mut s);
        s.settings.folder = format!("{folder}/unplugged");
        s.run(0);
        assert_eq!(s.plan.foreign(), None);

        s.plan.failure = None;
        still(&mut s);
        s.settings.every = Every::Off;
        s.run(0);
        assert_eq!(s.plan.foreign(), None);
    }

    // Without owners the file counts as nobody else's.
    #[test]
    fn the_highest_number_stops_nothing_on_a_drive_without_owners() {
        let mut s = Setup::new(3);
        let first = s.made(0);
        let highest = numbered(&first, u64::MAX, seconds(0));
        fs::write(s.folder.path().join(highest), GOOD).unwrap();
        let made: Vec<_> = (1..6).map(|day| s.made(day)).collect();
        assert!(made[2].exists() && made[3].exists() && made[4].exists());
        assert_eq!(s.names().len(), 4);
        assert_eq!(s.listed().last(), Some(&format!("6 {}", seconds(5))));
    }

    #[test]
    fn a_backup_leaves_the_list_only_when_it_is_removed_here_and_the_id_stays() {
        let mut s = Setup::new(2);
        s.made(0);
        let id = fs::read(s.data.path().join(ID_FILE)).unwrap()[..ID_LENGTH].to_vec();
        let made: Vec<_> = (1..4).map(|day| s.made(day)).collect();
        assert_eq!(
            s.listed(),
            [2, 3].map(|day| format!("{} {}", day + 1, seconds(day)))
        );

        fs::remove_file(&made[1]).unwrap();
        assert_eq!(s.run(3).step, Step::Waiting);
        s.made(4);
        assert_eq!(
            s.listed(),
            [2, 3, 4].map(|day| format!("{} {}", day + 1, seconds(day)))
        );
        assert!(
            fs::read(s.data.path().join(ID_FILE))
                .unwrap()
                .starts_with(&id)
        );
    }

    #[test]
    fn a_damaged_list_costs_only_the_lines_that_are_damaged() {
        let mut s = Setup::new(1);
        let first = s.made(0);
        let file = s.data.path().join(ID_FILE);
        let good = fs::read_to_string(&file).unwrap();
        let damaged = format!("{good}\n9\nx -1 5\n\n7 {}\nx y z 1", u64::MAX);
        fs::write(&file, damaged).unwrap();
        assert_eq!(s.run(0).step, Step::Waiting);
        s.made(1);
        assert!(!first.exists());
        assert_eq!(s.listed(), [format!("2 {}", seconds(1))]);
    }

    #[test]
    fn a_backup_whose_owner_nobody_can_tell_is_left_alone_and_not_forgotten() {
        let mut s = Setup::new(1);
        let unsure = Unsure(s.made(0));
        for day in 0..3 {
            // Not even the one from today counts.
            let ran = (s.plan).run_on(&unsure, &s.settings, at(day), write, check);
            assert!(matches!(ran.step, Step::Made { .. }), "{ran:?}");
            assert_eq!(ran.foreign, None);
            assert!(unsure.0.exists());
        }
        assert_eq!(s.listed().len(), 2);
        s.made(3);
        assert!(!unsure.0.exists());
    }

    #[test]
    fn a_link_with_our_name_is_not_a_backup() {
        let mut s = Setup::new(1);
        let first = s.made(0);
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join("theirs.db"), GOOD).unwrap();
        let at = s.folder.path().join(numbered(&first, 9, seconds(1)));
        #[cfg(unix)]
        std::os::unix::fs::symlink(other.path().join("theirs.db"), &at).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(other.path().join("theirs.db"), &at).unwrap();
        assert!(is_foreign(&at).unwrap() && !is_foreign(&first).unwrap());
        s.made(1);
        assert!(at.symlink_metadata().unwrap().is_symlink());
        assert_eq!(s.names().len(), 2);
    }

    /// Somebody else puts this file in the place of the new backup before it is complete.
    struct Swapping {
        folder: PathBuf,
        file: PathBuf,
        /// Whether it belongs to them.
        theirs: bool,
    }

    impl Disk for Swapping {
        fn is_foreign(&self, file: &Path) -> io::Result<bool> {
            let swapped = fs::read(file)? == fs::read(&self.file)?;
            Ok(swapped && self.theirs)
        }
        fn flush(&self, _: &File) -> io::Result<()> {
            let names = self.list(&self.folder)?;
            let new = names.iter().find(|name| name.ends_with(".tmp")).unwrap();
            let new = self.folder.join(new);
            fs::remove_file(&new)?;
            fs::copy(&self.file, new).map(|_| ())
        }
    }

    // Whoever may delete in the folder can do it at any time.
    #[test]
    fn a_file_in_the_place_of_the_new_backup_gets_nothing_and_does_not_count() {
        // A stranger's file, and one that opens and seems to be ours: an older backup.
        for (theirs, text) in [(true, "theirs"), (true, "ours 1000"), (false, "ours 1000")] {
            let mut s = Setup::new(1);
            let old = s.made(0);
            let file = s.data.path().join("theirs");
            fs::write(&file, text).unwrap();
            let disk = Swapping {
                folder: s.folder.path().to_path_buf(),
                file: file.clone(),
                theirs,
            };
            let ran = s.plan.run_on(&disk, &s.settings, at(1), write, check);
            let tell = Some(Trouble::Replaced);
            assert_eq!(ran.step, Step::Failed { tell });
            assert_eq!(ran.again_in, Some(FIRST_PAUSE));
            assert!(old.exists());
            assert_eq!(s.listed(), [format!("1 {}", seconds(0))]);
            // It is not the one we made, so it is not ours to remove.
            let left = s.names().pop().unwrap();
            assert!(left.ends_with(".db.tmp"));
            assert_eq!(
                fs::read_to_string(s.folder.path().join(left)).unwrap(),
                text
            );
        }
    }

    #[test]
    fn a_drive_that_shows_our_files_as_those_of_others_is_not_filled() {
        let mut s = Setup::new(1);
        give_key(&s);
        for day in 0..3 {
            let ran = (s.plan).run_on(&Theirs(&[""]), &s.settings, at(day), noise, |_, _| Some(1));
            let tell = (day == 0).then_some(Trouble::Replaced);
            assert_eq!(ran.step, Step::Failed { tell });
            assert!(s.names().is_empty() && s.listed().is_empty());
        }
    }

    // Like a hard link to a file of the person, it cannot be told apart by its owner.
    #[test]
    fn a_file_that_takes_the_name_of_the_new_backup_never_counts() {
        struct Quick;
        impl Disk for Quick {
            fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
                fs::write(to, "ours 1000")?;
                RealDisk.rename(from, to)
            }
        }
        let mut s = Setup::new(1);
        s.made(0);
        let ran = s.plan.run_on(&Quick, &s.settings, at(1), write, check);
        let tell = Some(Trouble::Failed);
        assert_eq!(ran.step, Step::Failed { tell });
        assert_eq!(s.listed().len(), 1);
        assert_eq!(s.names().len(), 2, "it is left alone");
        s.plan.failure = None;
        assert_eq!(s.run(1).foreign, Some(Trouble::Foreign));
        assert_eq!(s.listed(), [format!("3 {}", seconds(1))]);
    }

    #[test]
    fn a_file_that_came_meanwhile_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let (new, there) = (dir.path().join("new"), dir.path().join("there"));
        fs::write(&new, "new").unwrap();
        fs::write(&there, "there").unwrap();
        let refused = RealDisk.rename(&new, &there).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&there).unwrap(), b"there");
        assert_eq!(fs::read(&new).unwrap(), b"new");
        fs::remove_file(&there).unwrap();
        RealDisk.rename(&new, &there).unwrap();
        assert_eq!(fs::read(&there).unwrap(), b"new");
        assert!(!new.exists());
    }

    // Or nobody would ever remove it after a crash right then.
    #[test]
    fn a_backup_is_on_the_list_before_it_has_its_name() {
        #[derive(Default)]
        struct Written(RefCell<Vec<String>>);
        impl Disk for Written {
            fn write_list(&self, file: &File, list: &[Backup]) -> io::Result<()> {
                RealDisk.write_list(file, list)?;
                self.0.replace(list.iter().map(Backup::name).collect());
                Ok(())
            }
            fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
                let listed = |name: &String| to.ends_with(name);
                assert!(self.0.borrow().iter().any(listed), "{to:?}");
                RealDisk.rename(from, to)
            }
        }
        let mut s = Setup::new(1);
        let ran = (s.plan).run_on(&Written::default(), &s.settings, at(0), write, check);
        assert!(matches!(ran.step, Step::Made { .. }), "{ran:?}");
    }

    #[test]
    fn a_full_drive_is_called_full_also_when_only_the_list_has_no_room() {
        struct Full;
        impl Disk for Full {
            fn write_list(&self, _: &File, _: &[Backup]) -> io::Result<()> {
                Err(ErrorKind::StorageFull.into())
            }
        }
        let mut s = Setup::new(1);
        let ran = s.plan.run_on(&Full, &s.settings, at(0), write, check);
        let tell = Some(Trouble::NoRoom);
        assert_eq!(ran.step, Step::Failed { tell });
        assert!(s.names().is_empty());
    }

    // For a large history on a network drive that would be gigabytes every day.
    #[test]
    fn only_a_new_backup_is_read_whole() {
        let mut s = Setup::new(1);
        let looks = RefCell::new(Vec::new());
        for day in [0, 0, 1] {
            let check = |path: &Path, look| {
                looks.borrow_mut().push(look);
                check(path, look)
            };
            s.plan.run(&s.settings, at(day), write, check);
        }
        use Look::*;
        assert_eq!(looks.into_inner(), [Whole, Quick, Whole, Quick]);
    }

    /// Two backups, the second of which pushes out the first.
    fn has_room_for_backups(folder: &Path) {
        let mut s = Setup::new(1);
        s.settings.folder = folder.to_str().unwrap().to_string();
        give_key(&s);
        for day in 0..2 {
            let ran = s.plan.run(&s.settings, at(day), noise, |_, _| Some(1));
            assert!(matches!(ran.step, Step::Made { .. }), "{ran:?}");
            assert_eq!(ran.foreign, None);
        }
        assert_eq!(RealDisk.list(folder).unwrap().len(), 2);
    }

    /// So long that Windows takes the name of a backup in it only in the form that Rust gives it.
    fn long_folder(within: &Path) -> PathBuf {
        let rest = 229 - within.as_os_str().len();
        let folder = within.join("x".repeat(rest));
        fs::create_dir(&folder).unwrap();
        folder
    }

    #[test]
    fn a_folder_with_a_long_path_gets_backups() {
        let dir = tempfile::tempdir().unwrap();
        has_room_for_backups(&long_folder(dir.path()));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs the share of the drive with the temporary files, such as \\\\localhost\\C$"]
    fn a_folder_on_a_network_drive_gets_backups() {
        let dir = tempfile::tempdir().unwrap();
        let local = dir.path().to_str().unwrap().replacen(':', "$", 1);
        let shared = PathBuf::from(format!(r"\\localhost\{local}"));
        assert!(volume::is_remote(&shared).unwrap());
        has_room_for_backups(&shared);
        has_room_for_backups(&long_folder(&shared));
    }

    /// Writes down what happens, and can make either flush fail.
    #[derive(Default)]
    struct Recording {
        log: RefCell<Vec<&'static str>>,
        flush: Option<ErrorKind>,
        flush_folder: Option<ErrorKind>,
    }

    impl Recording {
        fn note(&self, call: &'static str, fails: Option<ErrorKind>) -> io::Result<()> {
            self.log.borrow_mut().push(call);
            fails.map_or(Ok(()), |kind| Err(kind.into()))
        }

        fn run(&self, s: &mut Setup, day: u64) -> Step {
            let writes = |path: &Path| {
                self.note("write", None)?;
                write(path)
            };
            let checks = |path: &Path, look| {
                self.log.borrow_mut().push("check");
                check(path, look)
            };
            s.plan
                .run_on(self, &s.settings, at(day), writes, checks)
                .step
        }
    }

    impl Disk for Recording {
        fn list(&self, folder: &Path) -> io::Result<Vec<String>> {
            self.note("list", None)?;
            RealDisk.list(folder)
        }
        fn flush(&self, _: &File) -> io::Result<()> {
            self.note("flush", self.flush)
        }
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.note("rename", None)?;
            RealDisk.rename(from, to)
        }
        fn flush_folder(&self, _: &Path) -> io::Result<()> {
            self.note("flush_folder", self.flush_folder)
        }
        fn remove(&self, file: &Path) -> io::Result<()> {
            self.note("remove", None)?;
            RealDisk.remove(file)
        }
    }

    #[test]
    fn old_ones_go_only_after_the_new_one_is_on_the_disk() {
        let mut s = Setup::new(1);
        s.made(0);
        let disk = Recording::default();
        disk.run(&mut s, 1);
        assert_eq!(
            *disk.log.borrow(),
            [
                "list",
                "write",
                "flush",
                "rename",
                "check",
                "flush_folder",
                "check",
                "remove"
            ]
        );
    }

    #[test]
    fn a_folder_that_cannot_be_flushed_removes_nothing_and_is_told_once() {
        let mut s = Setup::new(1);
        let old = s.made(0);
        let disk = Recording {
            flush_folder: Some(ErrorKind::Other),
            ..Recording::default()
        };
        for (day, tell) in [(1, Some(Trouble::NotFlushed)), (2, None)] {
            let step = disk.run(&mut s, day);
            assert!(
                matches!(step, Step::Made { tell: said, .. } if said == tell),
                "{step:?}"
            );
        }
        assert!(old.exists());
        assert_eq!(s.names().len(), 3);
    }

    #[test]
    fn a_file_system_that_cannot_flush_still_gets_backups() {
        for kind in [ErrorKind::Unsupported, ErrorKind::InvalidInput] {
            let mut s = Setup::new(1);
            let old = s.made(0);
            let disk = Recording {
                flush: Some(kind),
                flush_folder: Some(kind),
                ..Recording::default()
            };
            let step = disk.run(&mut s, 1);
            assert!(matches!(step, Step::Made { tell: None, .. }), "{step:?}");
            assert!(!old.exists());
        }
    }

    #[test]
    fn another_machine_has_its_own_backups() {
        let mut s = Setup::new(1);
        let first = s.made(0);
        s.plan = BackupPlan::new(s.data.path().to_path_buf(), "that machine");
        s.made(1);
        assert!(first.exists());
    }

    #[test]
    fn another_spelling_of_the_data_folder_is_the_same_copy() {
        let mut s = Setup::new(1);
        let first = s.made(0);
        s.plan = BackupPlan::new(
            s.data
                .path()
                .join("..")
                .join(s.data.path().file_name().unwrap()),
            "this machine",
        );
        s.made(1);
        assert!(!first.exists());
    }

    /// An encrypted history with one clip, and its key.
    fn encrypted(s: &Setup) -> (PathBuf, lock::DbKey) {
        let history = s.data.path().join(HISTORY);
        let mut store = Store::open(&history).unwrap().store;
        let clip = Capture {
            formats: vec![Format {
                name: "text/plain".to_string(),
                data: b"remember me".to_vec(),
            }],
            source_app: None,
            at: 0,
            origin: Origin::default(),
        };
        store.add(&clip).unwrap();
        drop(store);
        let key = lock::encrypt(&history, "password").unwrap();
        (history, key)
    }

    #[test]
    fn a_backup_of_an_encrypted_history_opens_with_the_password_alone() {
        let mut s = Setup::new(1);
        let (history, key) = encrypted(&s);
        let write = |path: &Path| fs::copy(&history, path).map(|_| ());
        let check = |path: &Path, _| {
            // Whoever finds the backup under its name finds its key file too.
            let fits = lock::unlock_with_login(path, key.bytes()).is_ok();
            fits.then_some(1)
        };
        let mut made = Vec::new();
        for day in 0..2 {
            match s.plan.run(&s.settings, at(day), write, check).step {
                Step::Made { path, .. } => made.push(path),
                other => panic!("{other:?}"),
            }
        }
        // The first is gone with its key file.
        let last = made[1].file_name().unwrap().to_str().unwrap();
        assert_eq!(s.names(), [last.to_string(), format!("{last}.key")]);
        assert_eq!(of(&key_file(&made[1])), Access::Private);
        // The next run leaves the key file of a backup alone.
        let ran = s.plan.run(&s.settings, at(1), write, check);
        assert_eq!((ran.step, s.names().len()), (Step::Waiting, 2));

        drop(s.data);
        let key = lock::unlock(&made[1], "password").unwrap();
        lock::decrypt(&made[1], &key).unwrap();
        let store = Store::open(&made[1]).unwrap().store;
        assert_eq!(store.recent(9, None).unwrap()[0].preview, "remember me");
    }

    #[test]
    fn an_encrypted_history_without_a_good_key_file_gets_no_backup() {
        let mut s = Setup::new(1);
        let (history, key) = encrypted(&s);
        let good = fs::read(key_file(&history)).unwrap();
        let write = |path: &Path| fs::copy(&history, path).map(|_| ());
        let check = |path: &Path, _| lock::unlock_with_login(path, key.bytes()).ok().map(|_| 1);
        for damaged in [None, Some(&b""[..]), Some(&[0; 300]), Some(&good[1..])] {
            fs::remove_file(key_file(&history)).unwrap();
            if let Some(damaged) = damaged {
                fs::write(key_file(&history), damaged).unwrap();
            }
            s.plan.failure = None;
            let ran = s.plan.run(&s.settings, at(0), write, check);
            let tell = Some(Trouble::NoKey);
            assert_eq!(ran.step, Step::Failed { tell }, "{damaged:?}");
            assert!(s.names().is_empty() && s.listed().is_empty());
            fs::write(key_file(&history), &good).unwrap();
        }
    }

    // The login may still open the history, so nobody would notice before the computer is gone.
    #[test]
    fn a_damaged_password_in_the_key_file_stops_backups_until_it_is_set_again() {
        let mut s = Setup::new(1);
        let (history, key) = encrypted(&s);
        let write = |path: &Path| fs::copy(&history, path).map(|_| ());
        let check = |path: &Path, _| lock::unlock_with_login(path, key.bytes()).ok().map(|_| 1);
        s.plan.run(&s.settings, at(0), write, check);
        let before = s.names();
        assert_eq!(before.len(), 2);
        let good = fs::read_to_string(key_file(&history)).unwrap();
        fs::write(key_file(&history), good.replace("password 6", "password 7")).unwrap();
        let ran = s.plan.run(&s.settings, at(1), write, check);
        let tell = Some(Trouble::NoPassword);
        assert_eq!(ran.step, Step::Failed { tell });
        assert_eq!(s.names(), before);

        lock::change_password(&history, &key, "password").unwrap();
        s.plan.failure = None;
        let ran = s.plan.run(&s.settings, at(1), write, check);
        let Step::Made { path, .. } = ran.step else {
            panic!("{ran:?}")
        };
        assert!(lock::unlock(&path, "password").is_ok());
        assert_eq!(s.names().len(), 2);
    }

    // They move the large file and leave the small one, which means nothing to them.
    #[test]
    fn a_backup_that_is_moved_without_its_key_file_can_be_opened_when_it_comes_back() {
        let mut s = Setup::new(1);
        let (history, key) = encrypted(&s);
        let write = |path: &Path| fs::copy(&history, path).map(|_| ());
        let check = |path: &Path, _| {
            let fits = lock::unlock_with_login(path, key.bytes()).is_ok();
            (fits && path.exists()).then_some(1)
        };
        let ran = s.plan.run(&s.settings, at(0), write, check);
        let Step::Made { path, .. } = ran.step else {
            panic!("{ran:?}")
        };
        let elsewhere = s.data.path().join("moved");
        fs::rename(&path, &elsewhere).unwrap();
        for day in [1, 2] {
            let ran = s.plan.run(&s.settings, at(day), write, check);
            assert!(matches!(ran.step, Step::Made { .. }), "{ran:?}");
        }
        fs::rename(&elsewhere, &path).unwrap();
        assert!(lock::unlock(&path, "password").is_ok());

        // It is still one of ours, and goes with its key file.
        s.plan.run(&s.settings, at(3), write, check);
        assert_eq!((s.names().len(), s.plan.foreign), (2, None));
        assert!(!path.exists());
    }

    // A network drive can do it and lose its answer.
    #[test]
    fn a_backup_that_got_its_name_in_spite_of_an_error_counts_with_its_key_file() {
        struct Lost;
        impl Disk for Lost {
            fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
                RealDisk.rename(from, to)?;
                Err(io::Error::other("no answer"))
            }
        }
        let mut s = Setup::new(1);
        give_key(&s);
        let ran = (s.plan).run_on(&Lost, &s.settings, at(0), noise, |_, _| Some(1));
        let tell = Some(Trouble::Failed);
        assert_eq!(ran.step, Step::Failed { tell });
        assert_eq!(s.names().len(), 2);
        s.plan.failure = None;
        // Nobody has read it whole yet.
        let whole = |_: &Path, look| (look == Look::Whole).then_some(1);
        let ran = s.plan.run(&s.settings, at(0), noise, whole);
        assert_eq!((ran.step, ran.foreign), (Step::Waiting, None));
        assert_eq!(s.names().len(), 2);
    }

    /// A key file for the history that looks sound, though nothing opens with it.
    fn give_key(s: &Setup) {
        let sum = &blake3::hash(b"x").to_hex()[..16];
        let key = format!("hoardling-key 1\npassword x {sum}\n");
        fs::write(key_file(&s.data.path().join(HISTORY)), key).unwrap();
    }

    // Any noise that is long enough counts as encrypted, so that these need no real history.
    fn noise(path: &Path) -> io::Result<()> {
        fs::write(path, [7; 512])
    }

    #[test]
    fn without_its_key_file_a_backup_does_not_count_as_made() {
        type Act = fn(&Path) -> io::Result<()>;
        /// Does something to the new key file before the backup is there.
        struct AtKey(PathBuf, Act);
        impl Disk for AtKey {
            fn flush(&self, _: &File) -> io::Result<()> {
                let names = self.list(&self.0)?;
                let new = names
                    .iter()
                    .find(|n| n.contains("-000002-") && n.ends_with(".key"));
                self.1(&self.0.join(new.unwrap()))
            }
        }
        let full = |_: &Path| Err(ErrorKind::StorageFull.into());
        let swap = |key: &Path| fs::remove_file(key).and_then(|()| fs::write(key, "theirs"));
        let cases: [(Act, _); 2] = [(full, Trouble::Full), (swap, Trouble::Replaced)];
        for (act, trouble) in cases {
            let mut s = Setup::new(1);
            give_key(&s);
            s.plan.run(&s.settings, at(0), noise, |_, _| Some(1));
            let before = s.names();
            assert_eq!(before.len(), 2);
            let disk = AtKey(s.folder.path().to_path_buf(), act);
            let ran = (s.plan).run_on(&disk, &s.settings, at(1), noise, |_, _| Some(1));
            let tell = Some(trouble);
            assert_eq!(ran.step, Step::Failed { tell });
            // What somebody put there goes at the next run.
            assert_eq!(
                s.names().len(),
                2 + usize::from(trouble == Trouble::Replaced)
            );
            s.plan.failure = None;
            s.plan.run(&s.settings, at(0), noise, |_, _| Some(1));
            assert_eq!(s.names(), before);
            assert_eq!(s.listed().len(), 1);
        }
    }

    #[test]
    fn a_key_file_goes_only_where_it_belongs() {
        let mut s = Setup::new(1);
        // Of a history that was moved away. The present one is not encrypted.
        give_key(&s);
        let made = s.made(0);
        assert_eq!(s.names().len(), 1);
        // A crash after the key file, or between a backup and its key file when both go.
        let left = s
            .folder
            .path()
            .join(numbered(&made, 9, seconds(0)) + ".key");
        fs::write(&left, "key").unwrap();
        fs::write(key_file(&made), "key").unwrap();
        s.run(0);
        assert!(!left.exists() && key_file(&made).exists());
    }

    /// Fails the nth call, or with `dead` every call from the nth on, as after a crash.
    struct FailingDisk {
        nth: usize,
        dead: bool,
        calls: Cell<usize>,
    }

    impl FailingDisk {
        fn step(&self) -> io::Result<()> {
            let call = self.calls.replace(self.calls.get() + 1);
            if call == self.nth || (self.dead && call > self.nth) {
                return Err(io::Error::other("injected"));
            }
            Ok(())
        }
    }

    impl Disk for FailingDisk {
        fn write_list(&self, file: &File, list: &[Backup]) -> io::Result<()> {
            self.step()?;
            RealDisk.write_list(file, list)
        }
        fn list(&self, folder: &Path) -> io::Result<Vec<String>> {
            self.step()?;
            RealDisk.list(folder)
        }
        fn is_foreign(&self, file: &Path) -> io::Result<bool> {
            self.step()?;
            RealDisk.is_foreign(file)
        }
        fn flush(&self, file: &File) -> io::Result<()> {
            self.step()?;
            RealDisk.flush(file)
        }
        fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
            self.step()?;
            RealDisk.rename(from, to)
        }
        fn flush_folder(&self, folder: &Path) -> io::Result<()> {
            self.step()?;
            RealDisk.flush_folder(folder)
        }
        fn remove(&self, file: &Path) -> io::Result<()> {
            self.step()?;
            RealDisk.remove(file)
        }
    }

    #[test]
    fn no_failure_loses_the_newest_good_backup() {
        // Steps: each call on the folder, then the write, then each check.
        for dead in [false, true] {
            for nth in 0..25 {
                let mut s = Setup::new(1);
                let old = s.made(0);
                let disk = FailingDisk {
                    nth,
                    dead,
                    calls: Cell::new(0),
                };
                let writes = |path: &Path| {
                    fs::write(path, "ha")?;
                    disk.step()?;
                    write(path)
                };
                let checks = |path: &Path, _| disk.step().ok().and_then(|()| held(path));
                let ran = s.plan.run_on(&disk, &s.settings, at(1), writes, checks);
                let new = match &ran.step {
                    Step::Made { path, .. } => Some(path.clone()),
                    _ => None,
                };
                assert!(
                    new.as_deref().and_then(held).is_some() || held(&old).is_some(),
                    "{nth} {dead}"
                );
                // The next good run tidies up and leaves exactly the newest one.
                s.made(3);
                assert_eq!(s.names().len(), 1, "{nth} {dead}: {:?}", s.names());
            }
        }
    }
}
