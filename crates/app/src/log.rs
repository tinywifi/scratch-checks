//! What went wrong lately, for the status page and for bug reports. Nothing out
//! of a clip, no title, address or typed text may ever be passed to it.

use hoardling_core::transform::timestamp;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError, TryLockError};
use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) const FILE: &str = "log.txt";
const MOST_LINES: usize = 200;
const LONGEST_NOTE: usize = 500;
const MOST_BYTES: u64 = 256 * 1024;

static LOG: Mutex<Option<Log>> = Mutex::new(None);
static PATH: OnceLock<PathBuf> = OnceLock::new();

/// Writes the log into this folder from now on. Until then, and for good if it
/// is never called, notes stay in memory: the folder may be one that must not be
/// written to. Those kept so far are written then. The first call counts.
pub fn keep_in(dir: &Path) {
    let mut log = LOG.lock().unwrap_or_else(PoisonError::into_inner);
    // Under the lock, so that no note is written twice.
    if PATH.set(dir.join(FILE)).is_ok()
        && let Some(log) = log.as_mut()
    {
        log.path = PATH.get().cloned();
        for line in &log.lines {
            let _ = append(&dir.join(FILE), line);
        }
    }
}

pub fn note(area: &str, message: &str) {
    let mut log = LOG.lock().unwrap_or_else(PoisonError::into_inner);
    log.get_or_insert_with(Log::open).add(line(area, message));
}

/// What was noted since the program started, the newest last.
pub fn recent() -> Vec<String> {
    let log = LOG.lock().unwrap_or_else(PoisonError::into_inner);
    log.as_ref()
        .map_or(Vec::new(), |log| log.lines.iter().cloned().collect())
}

/// Call it once, first thing. From then on a panic leaves its place in the log,
/// and Windows' error reports leave out the heap, which is where clips are.
pub fn watch_panics() {
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        note_panic(panic);
        // The message may quote a clip, so it is only for developers to see.
        if cfg!(debug_assertions) {
            print(panic);
        }
    }));
    #[cfg(windows)]
    leave_heap_out_of_reports();
}

fn note_panic(panic: &PanicHookInfo) {
    let place = panic.location().map_or("unknown place".to_string(), |at| {
        format!("{}:{}", at.file(), at.line())
    });
    let line = line("panic", &place);
    match LOG.try_lock() {
        Ok(mut log) => log.get_or_insert_with(Log::open).add(line),
        Err(TryLockError::Poisoned(log)) => {
            log.into_inner().get_or_insert_with(Log::open).add(line);
        }
        // This very thread may hold it, and then waiting would never end.
        Err(TryLockError::WouldBlock) => {
            if let Some(path) = PATH.get() {
                let _ = append(path, &line);
            }
        }
    }
}

#[cfg(windows)]
fn leave_heap_out_of_reports() {
    use windows::Win32::System::ErrorReporting::{WER_FAULT_REPORTING_FLAG_NOHEAP, WerSetFlags};
    // SAFETY: takes no pointers.
    if unsafe { WerSetFlags(WER_FAULT_REPORTING_FLAG_NOHEAP) }.is_err() {
        note("start", "error reports may contain the heap");
    }
}

struct Log {
    path: Option<PathBuf>,
    lines: VecDeque<String>,
}

impl Log {
    fn open() -> Log {
        Log::at(PATH.get().cloned())
    }

    fn at(path: Option<PathBuf>) -> Log {
        Log {
            path,
            lines: VecDeque::new(),
        }
    }

    fn add(&mut self, line: String) {
        // There is nowhere left to report this to.
        if let Some(path) = &self.path {
            let _ = append(path, &line);
        }
        if self.lines.len() == MOST_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
    }
}

fn line(area: &str, message: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64);
    let note: String = format!("{area}: {message}")
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(LONGEST_NOTE)
        .collect();
    format!("{} UTC {note}", timestamp(now, 0))
}

fn append(path: &Path, line: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let line = format!("{line}\n");
    let mut file = open(
        path,
        OpenOptions::new().read(true).append(true).create(true),
    )?;
    if file.metadata()?.len() + line.len() as u64 > MOST_BYTES {
        let half = newer_half(&mut file)?;
        let mut rewrite = open(path, OpenOptions::new().write(true))?;
        rewrite.set_len(0)?;
        rewrite.write_all(&half)?;
    }
    file.write_all(line.as_bytes())
}

// Fails on a link. Any program of the person could put one here, to have a protected file written
// over while Hoardling runs as administrator.
fn open(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(options, libc::O_NOFOLLOW);
    // Windows opens the link itself with this, and it is refused below.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(
        options,
        windows::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT.0,
    );
    let file = options.open(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(io::Error::other("the log is a link"));
        }
    }
    Ok(file)
}

fn newer_half(file: &mut File) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::End(-(MOST_BYTES as i64 / 2)))?;
    let mut half = Vec::new();
    file.take(MOST_BYTES / 2).read_to_end(&mut half)?;
    // It most likely starts in the middle of a line.
    let start = half.iter().position(|byte| *byte == b'\n');
    Ok(half.split_off(start.map_or(0, |at| at + 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        // The folder does not exist on the first start.
        let path = dir.path().join("data").join(FILE);
        let mut log = Log::at(Some(path.clone()));
        for n in 0..2_000 {
            log.add(line("test", &format!("{n}\nlong {}", "é".repeat(n))));
            assert!(fs::metadata(&path).unwrap().len() <= MOST_BYTES);
        }
        assert_eq!(log.lines.len(), MOST_LINES);

        let text = fs::read_to_string(&path).unwrap();
        assert!(text.len() as u64 > MOST_BYTES / 4);
        for (n, line) in text.lines().rev().enumerate() {
            assert!(line.contains(&format!(" UTC test: {} long ", 1_999 - n)));
            assert!(line.chars().count() < LONGEST_NOTE + 30);
        }
        for (kept, written) in log.lines.iter().rev().zip(text.lines().rev()) {
            assert_eq!(kept, written);
        }
    }

    #[test]
    fn a_file_from_before_is_continued() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        Log::at(Some(path.clone())).add(line("test", "first"));
        Log::at(Some(path.clone())).add(line("test", "second"));
        let text = fs::read_to_string(&path).unwrap();
        let notes: Vec<_> = text.lines().map(|l| l.rsplit(' ').next()).collect();
        assert_eq!(notes, [Some("first"), Some("second")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_not_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let (path, other) = (dir.path().join(FILE), dir.path().join("other"));
        std::os::unix::fs::symlink(&other, &path).unwrap();
        let mut log = Log::at(Some(path.clone()));
        log.add(line("test", "one"));
        assert!(!other.exists());
        // A full log is cut in half, which writes too.
        let full = "x\n".repeat(MOST_BYTES as usize);
        fs::write(&other, &full).unwrap();
        log.add(line("test", "two"));
        assert_eq!(fs::read_to_string(&other).unwrap(), full);
        assert_eq!(log.lines.len(), 2);
    }

    #[test]
    fn a_note_is_kept_when_the_file_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let in_the_way = dir.path().join("file");
        fs::write(&in_the_way, "").unwrap();
        let mut log = Log::at(Some(in_the_way.join(FILE)));
        log.add(line("test", "still here"));
        assert!(log.lines[0].ends_with("test: still here"));
    }
}
