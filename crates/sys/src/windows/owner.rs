// What the clipboard and origin modules share: opening the clipboard, and
// telling which program a window belongs to.

use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::Storage::FileSystem::GetLongPathNameW;
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardOwner, GetClipboardSequenceNumber, OpenClipboard,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, FindWindowExW, GetWindowThreadProcessId, HWND_MESSAGE,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use crate::Error;

const OPEN_TRIES: u32 = 10;
const OPEN_WAIT: Duration = Duration::from_millis(20);
const MAX_PATH_UNITS: usize = 1 << 15;

/// First and last sequence number of the copy we opened last. The number also
/// rises when an owner delivers data it had only promised, which happens while
/// we read and is not a new copy.
static OPENED: Mutex<(u32, u32)> = Mutex::new((0, 0));

fn opened() -> MutexGuard<'static, (u32, u32)> {
    OPENED.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn sequence() -> u32 {
    // SAFETY: plain query.
    unsafe { GetClipboardSequenceNumber() }
}

/// Whether the clipboard still holds the copy it held at the number `seen`.
/// Data delivered to another program looks like a new copy.
pub(super) fn is_same_copy(seen: u32) -> bool {
    let now = sequence();
    let (first, last) = *opened();
    now == seen || (now == last && (first..=last).contains(&seen))
}

/// The clipboard, opened for a window of ours. Without a window every opener
/// counts as the same one, so two programs could hold the clipboard at once,
/// and emptying it would not make us its owner.
pub(super) struct OpenedClipboard(HWND);

impl OpenedClipboard {
    pub(super) fn acquire() -> Result<Self, Error> {
        // SAFETY: the class is one of the system's and the strings are static.
        let window = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                PCWSTR::null(),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .map_err(|e| Error::Os(format!("cannot create the clipboard owner window: {e}")))?;
        for attempt in 0..OPEN_TRIES {
            if attempt > 0 {
                thread::sleep(OPEN_WAIT);
            }
            // SAFETY: the window is ours.
            if unsafe { OpenClipboard(Some(window)) }.is_ok() {
                let now = sequence();
                let mut opened = opened();
                if opened.1 != now {
                    *opened = (now, now);
                }
                return Ok(Self(window));
            }
        }
        // SAFETY: the window is ours.
        let _ = unsafe { DestroyWindow(window) };
        Err(Error::Busy)
    }
}

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        let now = sequence();
        // SAFETY: plain query.
        let written = unsafe { GetClipboardOwner() }.is_ok_and(|owner| owner == self.0);
        let mut opened = opened();
        *opened = (if written { now } else { opened.0 }, now);
        drop(opened);
        // SAFETY: this thread opened the clipboard and made the window.
        unsafe {
            let _ = CloseClipboard();
            let _ = DestroyWindow(self.0);
        }
    }
}

pub(super) fn process_of(window: HWND) -> Option<u32> {
    // A null parent would search the whole desktop below.
    if window.is_invalid() {
        return None;
    }
    let mut pid = 0u32;
    // SAFETY: stale handles are allowed, and `pid` outlives the call. No title
    // is given to search for, so no window is asked for its text.
    unsafe {
        // Store apps sit in a frame that belongs to another process.
        let app = FindWindowExW(
            Some(window),
            None,
            w!("Windows.UI.Core.CoreWindow"),
            PCWSTR::null(),
        );
        GetWindowThreadProcessId(app.unwrap_or(window), Some(&mut pid));
    }
    (pid != 0).then_some(pid)
}

/// Full path of the program, in its long form.
pub(super) fn executable(pid: u32) -> Option<String> {
    let mut buf = vec![0u16; MAX_PATH_UNITS];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer and its length outlive the call, and the handle is
    // closed before returning.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let queried = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        queried.ok()?;
    }
    Some(long_path(String::from_utf16_lossy(
        buf.get(..len as usize)?,
    )))
}

/// Rules name `C:\Program Files` and not `C:\PROGRA~1`. Asking for it reads the
/// disk, so only paths that could be short ones are asked about.
fn long_path(path: String) -> String {
    if !path.contains('~') {
        return path;
    }
    let mut buf = vec![0u16; MAX_PATH_UNITS];
    // SAFETY: the string and the buffer outlive the call.
    let len = unsafe { GetLongPathNameW(&HSTRING::from(&path), Some(&mut buf)) };
    match buf.get(..len as usize) {
        Some(long) if !long.is_empty() => String::from_utf16_lossy(long),
        _ => path,
    }
}

pub(super) fn file_name(path: &str) -> Option<String> {
    let name = path.rsplit('\\').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use windows::Win32::Storage::FileSystem::GetShortPathNameW;
    use windows::Win32::System::Threading::CREATE_SUSPENDED;

    fn short_path(path: &str) -> String {
        let mut buf = vec![0u16; MAX_PATH_UNITS];
        // SAFETY: the string and the buffer outlive the call.
        let len = unsafe { GetShortPathNameW(&HSTRING::from(path), Some(&mut buf)) };
        assert_ne!(len, 0, "no short path");
        String::from_utf16_lossy(&buf[..len as usize])
    }

    #[test]
    fn program_started_by_its_short_path_is_told_by_its_long_one() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a folder with a long name");
        std::fs::create_dir(&folder).unwrap();
        let exe = folder.join("a long program name.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let exe = exe.to_str().unwrap();
        let short = short_path(exe);
        // A disk can be set up without short names, and then there is nothing to see.
        println!("short names: {}", short.contains('~'));

        let mut child = Command::new(&short)
            .creation_flags(CREATE_SUSPENDED.0)
            .spawn()
            .unwrap();
        let told = executable(child.id());
        let _ = child.kill();
        let _ = child.wait();
        let told = told.unwrap();
        assert!(
            told.ends_with(r"\a folder with a long name\a long program name.exe"),
            "{told}"
        );
        assert_eq!(told, long_path(short));
        assert_eq!(long_path(r"C:\no~1\such.exe".into()), r"C:\no~1\such.exe");
    }
}
