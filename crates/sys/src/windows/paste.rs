use super::owner;
use crate::keystroke::{Copied, Key, Keystroke, no_key_types, wait_for_copy};
use crate::type_text::wait_until_up;
use crate::{Blocked, Error, Pasted};
use hoardling_core::App;
use std::cell::Cell;
use std::fmt;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use windows::Win32::System::DataExchange::{CountClipboardFormats, GetClipboardSequenceNumber};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetProcessTimes,
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE,
    IsWindowEnabled, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
    MAPVK_VK_TO_VSC, MapVirtualKeyExW, SendInput, VIRTUAL_KEY, VK_BACK, VK_DELETE, VK_DOWN, VK_END,
    VK_ESCAPE, VK_F1, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_NEXT, VK_PRIOR, VK_RCONTROL, VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SPACE,
    VK_TAB, VK_UP, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumThreadWindows, GW_HWNDNEXT, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetDesktopWindow,
    GetForegroundWindow, GetLastActivePopup, GetShellWindow, GetTopWindow, GetWindow,
    GetWindowLongPtrW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SW_RESTORE,
    SetForegroundWindow, ShowWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT,
};
use windows::core::BOOL;

/// A key and whether it goes up.
pub(super) type Step = (VIRTUAL_KEY, bool);

static TARGET: Mutex<Option<Target>> = Mutex::new(None);

const FOCUS_WAIT: Duration = Duration::from_millis(300);
const FOCUS_POLL: Duration = Duration::from_millis(10);

// Never mapped to anything; a tap on it stops a lone Alt or Win release from
// opening the menu bar or the Start menu.
const UNASSIGNED_KEY: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

const MODIFIERS: [VIRTUAL_KEY; 8] = [
    VK_LSHIFT,
    VK_RSHIFT,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_LMENU,
    VK_RMENU,
    VK_LWIN,
    VK_RWIN,
];

/// Call from the main thread, when the hotkey fires and before our window opens.
/// Answers `false` when there is no window to paste into, such as with the
/// desktop in front, and the target from before is then forgotten. With our own
/// window in front it is kept, and the answer says whether there is one.
pub fn remember_target() -> bool {
    // SAFETY: plain queries with no pointers.
    let (mut hwnd, own_pid) = unsafe { (GetForegroundWindow(), GetCurrentProcessId()) };
    let mut pid = 0;
    // SAFETY: `pid` outlives the call.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == own_pid {
        return lock_target().is_some();
    }
    // Somebody clicked our tray icon, so the app used last is meant.
    if is_taskbar_class(&class_name(hwnd)) {
        hwnd = used_last(own_pid).unwrap_or_default();
    }
    let target = is_usable(hwnd, own_pid)
        .then(|| Target::capture(hwnd))
        .flatten();
    let found = target.is_some();
    *lock_target() = target;
    found
}

// The first window a person can have been using, from the top of the stack. One
// that stays on top is above the others however long ago it was used, so it is
// taken only when there is no other.
fn used_last(own_pid: u32) -> Option<HWND> {
    // SAFETY: plain queries, and `cloaked` has the size that is given.
    let shown = |hwnd| unsafe {
        let unfit = (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0) as isize;
        let mut cloaked = 0u32;
        let asked = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
            && GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & unfit == 0
            && (asked.is_err() || cloaked == 0)
    };
    // Windows warns that such a walk may never end while the order changes.
    let all = || {
        // SAFETY: plain queries.
        let first = unsafe { GetTopWindow(None) }.ok();
        std::iter::successors(first, |&hwnd| unsafe { GetWindow(hwnd, GW_HWNDNEXT) }.ok())
            .take(10_000)
    };
    let usable = |&hwnd: &HWND| shown(hwnd) && is_usable(hwnd, own_pid);
    all()
        .find(|hwnd| usable(hwnd) && !stays_on_top(*hwnd))
        .or_else(|| all().find(usable))
}

fn stays_on_top(hwnd: HWND) -> bool {
    // SAFETY: plain query.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) };
    style & WS_EX_TOPMOST.0 as isize != 0
}

/// Gives the keyboard to the window that this thread has just shown. Windows often opens it on top
/// of the others without doing so, even after our own hotkey.
pub fn come_forward() {
    unsafe extern "system" fn first_visible(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the variable below, which outlives the enumeration.
        unsafe {
            if !IsWindowVisible(window).as_bool() {
                return true.into();
            }
            *(found.0 as *mut HWND) = window;
        }
        false.into()
    }
    let mut ours = HWND::default();
    // SAFETY: the callback only writes to `ours`, and the event is a plain value.
    unsafe {
        let found = LPARAM(&raw mut ours as isize);
        let _ = EnumThreadWindows(GetCurrentThreadId(), Some(first_visible), found);
        if ours.is_invalid() || GetForegroundWindow() == ours {
            return;
        }
        // The program with the latest input may take the front. This event moves nothing.
        let nothing = INPUT {
            r#type: INPUT_MOUSE,
            ..Default::default()
        };
        SendInput(&[nothing], size_of::<INPUT>() as i32);
        let _ = SetForegroundWindow(ours);
    }
}

/// Blocks for up to 300 ms waiting for the target to come forward, so call it
/// from the worker thread. It touches no thread-bound state and works from any thread.
pub fn paste() -> Result<Pasted, Error> {
    paste_with(&[Keystroke::PASTE])
}

/// `paste_with` for a window that is in front already. It never brings one
/// forward, and answers `NotInFront` when the person has gone to another. A dialog
/// that the window waits for takes the keys for it, but no Enter.
pub fn paste_if_in_front(target: &Target, keystrokes: &[Keystroke]) -> Result<Pasted, Error> {
    // SAFETY: plain query.
    let own_pid = unsafe { GetCurrentProcessId() };
    send_after(target, keystrokes, || in_front(target, own_pid))
}

/// Waits up to `limit` until Shift, Ctrl, Alt and the Windows key are all up,
/// and answers whether they are. Keys sent while one is held let go of it, and
/// the next tap of a hotkey is then a plain letter.
pub fn wait_for_modifiers_up(limit: Duration) -> bool {
    let held = || MODIFIERS.into_iter().any(is_down);
    wait_until_up(held, limit, &mut || false)
}

/// Brings the remembered window to the front and sends nothing: the first half
/// of `paste`, with the same waiting.
pub fn bring_forward(target: &Target) -> Result<(), Blocked> {
    // SAFETY: plain query.
    reach(target, unsafe { GetCurrentProcessId() })
}

/// The remembered window, to notice that another one has been remembered and to
/// keep an answer for this one only.
pub fn target() -> Option<Target> {
    lock_target().clone()
}

/// `paste` for an app that takes other keys. They are sent in the order given.
pub fn paste_with(keystrokes: &[Keystroke]) -> Result<Pasted, Error> {
    let target = lock_target().clone();
    let Some(target) = target else {
        return Ok(Pasted::OnlyCopied(Blocked::NoTarget));
    };
    // SAFETY: plain query.
    paste_to(&target, unsafe { GetCurrentProcessId() }, keystrokes)
}

/// Asks the remembered app to copy, and waits up to a second for something new
/// that can be read. Call it from the worker thread, like `paste`.
pub fn copy_with(keystrokes: &[Keystroke]) -> Result<Copied, Error> {
    let target = lock_target().clone();
    let Some(target) = target else {
        return Ok(Copied::NotSent(Blocked::NoTarget));
    };
    // SAFETY: plain query.
    copy_from(&target, unsafe { GetCurrentProcessId() }, keystrokes)
}

/// The program that owns the remembered window, for an `AppList`. `None` once
/// that window has closed, or when it is the frame of a Store app that is not
/// showing.
pub fn target_app() -> Option<App> {
    app_of(&target()?)
}

/// `target_app` for any window.
pub fn app_of(target: &Target) -> Option<App> {
    if Target::capture(target.handle()).as_ref() != Some(target) {
        return None;
    }
    let path = owner::executable(owner::process_of(target.handle())?)?;
    let program = owner::file_name(&path)?;
    // This one holds the frames of all Store apps, and says nothing about the
    // app itself while that is still loading.
    (!program.eq_ignore_ascii_case("ApplicationFrameHost.exe")).then_some(App {
        program: Some(program),
        path: Some(path),
    })
}

// Elevated processes run at high integrity, services above it.
fn counts_as_administrator(level: Option<u32>) -> bool {
    const HIGH: u32 = 0x3000;
    level.is_none_or(|level| level >= HIGH)
}

// A window handle can be reused by another window after the first closes, so
// the owning thread, process and process start time are kept with it.
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    hwnd: usize,
    pub(super) thread: u32,
    pid: u32,
    started: Option<u64>,
}

// The handle stays out of logs.
impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Target")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl Target {
    /// Whether the window belongs to a program with administrator rights. For an
    /// elevated Hoardling, which `paste` does not stop before such a window. Yes
    /// when that cannot be told, also once the window has closed.
    pub fn is_administrator(&self) -> bool {
        // No window has this handle, so it is `made_up`. The tests can run with administrator rights.
        if self.hwnd == 0 {
            return false;
        }
        let level = process_integrity(self.pid);
        // Asked after the level, so that it cannot be that of a later window.
        Target::capture(self.handle()).as_ref() != Some(self) || counts_as_administrator(level)
    }

    /// One that no window has, for the fake platform.
    pub(crate) fn made_up(number: u32) -> Target {
        Target {
            hwnd: 0,
            thread: 0,
            pid: number,
            started: None,
        }
    }

    pub(super) fn capture(hwnd: HWND) -> Option<Target> {
        let mut pid = 0u32;
        // SAFETY: `pid` outlives the call.
        let thread = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if thread == 0 || pid == 0 {
            return None;
        }
        Some(Target {
            hwnd: hwnd.0 as usize,
            thread,
            pid,
            started: process_start(pid),
        })
    }

    pub(super) fn handle(&self) -> HWND {
        HWND(self.hwnd as *mut _)
    }
}

pub(super) fn lock_target() -> MutexGuard<'static, Option<Target>> {
    TARGET
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn paste_to(target: &Target, own_pid: u32, keystrokes: &[Keystroke]) -> Result<Pasted, Error> {
    send_after(target, keystrokes, || reach(target, own_pid))
}

// The keys are worked out first, so that an unusable one moves no window.
fn send_after(
    target: &Target,
    keystrokes: &[Keystroke],
    ready: impl FnOnce() -> Result<(), Blocked>,
) -> Result<Pasted, Error> {
    let layout = layout_of(target.thread);
    let steps = chord_steps(keystrokes, layout)?;
    if let Err(blocked) = ready().and_then(|()| may_get(target, &steps)) {
        return Ok(Pasted::OnlyCopied(blocked));
    }
    type_steps(&steps, layout)?;
    Ok(Pasted::Sent)
}

fn copy_from(target: &Target, own_pid: u32, keystrokes: &[Keystroke]) -> Result<Copied, Error> {
    let layout = layout_of(target.thread);
    let steps = chord_steps(keystrokes, layout)?;
    if let Err(blocked) = reach(target, own_pid).and_then(|()| may_get(target, &steps)) {
        return Ok(Copied::NotSent(blocked));
    }
    copy_after(|| type_steps(&steps, layout))
}

/// `copy_with` for a window that is in front already. An error means that some of
/// the keys may have been sent.
pub(super) fn copy_if_in_front(
    target: &Target,
    own_pid: u32,
    keystrokes: &[Keystroke],
) -> Result<Copied, Error> {
    let layout = layout_of(target.thread);
    // Nothing says better that no key was sent.
    let not_sent = Ok(Copied::NotSent(Blocked::NotInFront));
    let Ok(steps) = chord_steps(keystrokes, layout) else {
        return not_sent;
    };
    if let Err(blocked) = in_front(target, own_pid).and_then(|()| may_get(target, &steps)) {
        return Ok(Copied::NotSent(blocked));
    }
    let steps = with_releases(&held_keys(&steps), &steps);
    let accepted = Cell::new(0);
    let send = |steps: &[Step]| {
        let sent = send_input(steps, layout);
        accepted.set(accepted.get() + sent);
        sent
    };
    let copied = copy_after(|| send_all(&steps, send));
    if accepted.get() == 0 {
        not_sent
    } else {
        copied
    }
}

fn copy_after(send: impl FnOnce() -> Result<(), Error>) -> Result<Copied, Error> {
    // SAFETY: plain query.
    let sequence = || unsafe { GetClipboardSequenceNumber() };
    let before = sequence();
    send()?;
    // Emptying the clipboard counts as a change too, and comes before the data.
    // SAFETY: plain query.
    let arrived = || sequence() != before && unsafe { CountClipboardFormats() } > 0;
    Ok(wait_for_copy(arrived, std::thread::sleep))
}

// Makes sure keys sent now go to the remembered window, or to a dialog that it waits
// for, and nowhere else.
pub(super) fn reach(target: &Target, own_pid: u32) -> Result<(), Blocked> {
    may_be_typed_into(target, own_pid)?;
    if !bring_to_front(target) {
        return Err(Blocked::NotInFront);
    }
    Ok(())
}

pub(super) fn in_front(target: &Target, own_pid: u32) -> Result<(), Blocked> {
    may_be_typed_into(target, own_pid)?;
    if !gets_the_keys(target) {
        return Err(Blocked::NotInFront);
    }
    Ok(())
}

/// Whether the window is in front, or a dialog of the same program that it waits for.
/// Such a dialog has disabled the window. A search box that belongs to it has not.
fn gets_the_keys(target: &Target) -> bool {
    // SAFETY: plain queries, and a stale window is allowed.
    let front = unsafe { GetForegroundWindow() };
    let is_waiting = || !unsafe { IsWindowEnabled(target.handle()) }.as_bool();
    let owner = |&window: &HWND| unsafe { GetWindow(window, GW_OWNER) }.ok();
    front == target.handle()
        || is_waiting()
            && Target::capture(front).is_some_and(|front| front.pid == target.pid)
            && std::iter::successors(Some(front), owner)
                .take(100)
                .any(|window| window == target.handle())
}

// For a target that gets the keys. In a dialog, Enter would answer a question that
// nobody has read.
fn may_get(target: &Target, steps: &[Step]) -> Result<(), Blocked> {
    // SAFETY: plain query.
    let is_dialog = unsafe { GetForegroundWindow() } != target.handle();
    if is_dialog && steps.iter().any(|(key, _)| *key == VK_RETURN) {
        return Err(Blocked::NotInFront);
    }
    Ok(())
}

fn may_be_typed_into(target: &Target, own_pid: u32) -> Result<(), Blocked> {
    let hwnd = target.handle();
    // SAFETY: IsWindow accepts any handle value.
    let alive = unsafe { IsWindow(Some(hwnd)) }.as_bool();
    if !alive || Target::capture(hwnd).as_ref() != Some(target) || !is_usable(hwnd, own_pid) {
        return Err(Blocked::NoTarget);
    }
    if is_elevated_relative_to_us(hwnd) {
        return Err(Blocked::ElevatedTarget);
    }
    Ok(())
}

fn process_start(pid: u32) -> Option<u64> {
    // SAFETY: the handle is closed before returning; the out values live on our stack.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut created, mut exited, mut kernel, mut user) = Default::default();
        let got = GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user);
        let _ = CloseHandle(process);
        got.ok()?;
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }
}

fn is_usable(hwnd: HWND, own_pid: u32) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    // SAFETY: plain queries; `pid` outlives the call.
    unsafe {
        if hwnd == GetDesktopWindow() || hwnd == GetShellWindow() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == own_pid {
            return false;
        }
    }
    !is_shell_class(&class_name(hwnd))
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    // SAFETY: the slice is valid for the call.
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    let len = usize::try_from(len).unwrap_or(0).min(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

// The last two hold the hidden tray icons, in Windows 10 and 11.
fn is_taskbar_class(class: &str) -> bool {
    matches!(
        class,
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
    )
}

fn is_shell_class(class: &str) -> bool {
    is_taskbar_class(class) || matches!(class, "Progman" | "WorkerW")
}

fn is_elevated_relative_to_us(target: HWND) -> bool {
    let mut pid = 0u32;
    // SAFETY: `pid` outlives the call.
    unsafe { GetWindowThreadProcessId(target, Some(&mut pid)) };
    let theirs = process_integrity(pid);
    // SAFETY: the pseudo handle needs no closing.
    let ours = token_integrity(unsafe { GetCurrentProcess() });
    blocks_paste(ours, theirs)
}

// An unreadable level on either side counts as elevated: refusing to type is
// safer than typing into something we cannot reason about.
fn blocks_paste(ours: Option<u32>, theirs: Option<u32>) -> bool {
    match (ours, theirs) {
        (Some(ours), Some(theirs)) => theirs > ours,
        _ => true,
    }
}

fn process_integrity(pid: u32) -> Option<u32> {
    if pid == 0 {
        return None;
    }
    // SAFETY: the handle is closed before returning.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let level = token_integrity(process);
        let _ = CloseHandle(process);
        level
    }
}

fn token_integrity(process: HANDLE) -> Option<u32> {
    // SAFETY: the buffer is sized by the first call and 8-byte aligned for the
    // label struct; the token handle is closed before returning.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        let level = read_integrity_rid(token);
        let _ = CloseHandle(token);
        level
    }
}

unsafe fn read_integrity_rid(token: HANDLE) -> Option<u32> {
    unsafe {
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed);
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            Some(buf.as_mut_ptr().cast()),
            needed,
            &mut needed,
        )
        .ok()?;
        let label = &*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        let sid = label.Label.Sid;
        let count = *GetSidSubAuthorityCount(sid);
        if count == 0 {
            return None;
        }
        Some(*GetSidSubAuthority(sid, u32::from(count) - 1))
    }
}

fn bring_to_front(target: &Target) -> bool {
    let window = target.handle();
    // SAFETY: handle-only calls on a window we just checked exists.
    unsafe {
        if IsIconic(window).as_bool() {
            let _ = ShowWindow(window, SW_RESTORE);
        }
        // A window that waits for its dialog could come to the front, but takes no keys.
        let window = if IsWindowEnabled(window).as_bool() {
            window
        } else {
            GetLastActivePopup(window)
        };
        if !SetForegroundWindow(window).as_bool() {
            force_foreground(window);
        }
    }
    let deadline = Instant::now() + FOCUS_WAIT;
    loop {
        if gets_the_keys(target) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(FOCUS_POLL);
    }
}

// Windows refuses focus changes from a thread that does not own the input
// focus; sharing the current owner's input queue for a moment lifts that.
unsafe fn force_foreground(target: HWND) {
    unsafe {
        let owner = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let ours = GetCurrentThreadId();
        if owner == 0 || owner == ours {
            return;
        }
        let _ = AttachThreadInput(ours, owner, true);
        let _ = SetForegroundWindow(target);
        let _ = AttachThreadInput(ours, owner, false);
    }
}

pub(super) fn layout_of(thread: u32) -> HKL {
    // SAFETY: plain queries.
    unsafe {
        let layout = GetKeyboardLayout(thread);
        if layout.is_invalid() {
            GetKeyboardLayout(0)
        } else {
            layout
        }
    }
}

fn chord_steps(keystrokes: &[Keystroke], layout: HKL) -> Result<Vec<Step>, Error> {
    let mut steps = Vec::new();
    for (key, up) in keystrokes.iter().flat_map(|keystroke| keystroke.steps()) {
        steps.push((virtual_key(key, layout)?, up));
    }
    if steps.is_empty() {
        return Err(Error::Keys("there is no keystroke to send".into()));
    }
    Ok(steps)
}

fn virtual_key(key: Key, layout: HKL) -> Result<VIRTUAL_KEY, Error> {
    Ok(match key {
        Key::Ctrl => VK_LCONTROL,
        Key::Alt => VK_LMENU,
        Key::Shift => VK_LSHIFT,
        Key::Cmd => VK_LWIN,
        // Letters and digits have the same code on every layout.
        Key::Char(c) if c.is_ascii_alphanumeric() => {
            VIRTUAL_KEY(u16::from(c.to_ascii_uppercase() as u8))
        }
        Key::Char(c) => key_typing(c, layout).ok_or_else(|| no_key_types(c))?,
        Key::Function(number) => VIRTUAL_KEY(VK_F1.0 + u16::from(number) - 1),
        Key::Enter => VK_RETURN,
        Key::Escape => VK_ESCAPE,
        Key::Tab => VK_TAB,
        Key::Space => VK_SPACE,
        Key::Backspace => VK_BACK,
        Key::Insert => VK_INSERT,
        Key::Delete => VK_DELETE,
        Key::Home => VK_HOME,
        Key::End => VK_END,
        Key::PageUp => VK_PRIOR,
        Key::PageDown => VK_NEXT,
        Key::Left => VK_LEFT,
        Key::Right => VK_RIGHT,
        Key::Up => VK_UP,
        Key::Down => VK_DOWN,
    })
}

fn key_typing(c: char, layout: HKL) -> Option<VIRTUAL_KEY> {
    let unit = u16::try_from(u32::from(c)).ok()?;
    // SAFETY: plain query.
    let found = unsafe { VkKeyScanExW(unit, layout) };
    // The high byte holds the modifiers the character needs, and is -1 with
    // the rest when no key types it.
    u8::try_from(found).ok().map(|key| VIRTUAL_KEY(key.into()))
}

// A modifier still held from the hotkey would join the chord, and a key of the
// chord that is already down would arrive as a repeat.
pub(super) fn held_keys(chords: &[Step]) -> Vec<VIRTUAL_KEY> {
    let mut keys = MODIFIERS.to_vec();
    for (key, _) in chords {
        if !keys.contains(key) {
            keys.push(*key);
        }
    }
    keys.retain(|key| is_down(*key));
    keys
}

pub(super) fn is_down(key: VIRTUAL_KEY) -> bool {
    // SAFETY: plain query. The top bit means the key is down right now.
    unsafe { GetAsyncKeyState(key.0.into()) < 0 }
}

pub(super) fn with_releases(held: &[VIRTUAL_KEY], chords: &[Step]) -> Vec<Step> {
    let mut steps = Vec::new();
    if held
        .iter()
        .any(|key| matches!(*key, VK_LMENU | VK_RMENU | VK_LWIN | VK_RWIN))
    {
        steps.push((UNASSIGNED_KEY, false));
        steps.push((UNASSIGNED_KEY, true));
    }
    steps.extend(held.iter().map(|key| (*key, true)));
    steps.extend(chords);
    steps
}

// The system takes these for keys of the number pad unless they are marked as
// extended, and with Num Lock on it then lifts Shift around them.
fn is_extended(key: VIRTUAL_KEY) -> bool {
    matches!(
        key,
        VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
            | VK_RCONTROL
            | VK_RMENU
            | VK_LWIN
            | VK_RWIN
    )
}

pub(super) fn key_input(key: VIRTUAL_KEY, up: bool, layout: HKL) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if is_extended(key) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    // Remote desktop windows and some terminals go by the scan code, so it has
    // to be the one the target's own layout gives this key.
    // SAFETY: plain query.
    let scan = unsafe { MapVirtualKeyExW(key.0.into(), MAPVK_VK_TO_VSC, Some(layout)) };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                wScan: scan as u16,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn type_steps(chords: &[Step], layout: HKL) -> Result<(), Error> {
    let steps = with_releases(&held_keys(chords), chords);
    send_all(&steps, |steps| send_input(steps, layout))
}

pub(super) fn send_input(steps: &[Step], layout: HKL) -> usize {
    let inputs: Vec<INPUT> = steps
        .iter()
        .map(|&(key, up)| key_input(key, up, layout))
        .collect();
    // SAFETY: the slice and struct size describe valid INPUT records.
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) as usize }
}

pub(super) fn send_all<K>(
    steps: &[(K, bool)],
    mut send: impl FnMut(&[(K, bool)]) -> usize,
) -> Result<(), Error>
where
    // A key that is none of the system's, such as a Unicode unit, gives `None`.
    K: Copy + PartialEq + From<VIRTUAL_KEY> + Into<Option<VIRTUAL_KEY>>,
{
    let sent = send(steps);
    if sent == steps.len() {
        return Ok(());
    }
    let mut down: Vec<K> = Vec::new();
    for &(key, up) in steps.iter().take(sent) {
        down.retain(|other| *other != key);
        if !up {
            down.insert(0, key);
        }
    }
    // `with_releases` puts the filler tap in front of the keys it is given.
    let keys: Vec<VIRTUAL_KEY> = down.iter().filter_map(|&key| key.into()).collect();
    let mut filler = with_releases(&keys, &[]);
    filler.truncate(filler.len() - keys.len());
    let cleanup: Vec<(K, bool)> = filler
        .into_iter()
        .map(|(key, up)| (K::from(key), up))
        .chain(down.into_iter().map(|key| (key, true)))
        .collect();
    let cleaned = if cleanup.is_empty() {
        0
    } else {
        send(&cleanup)
    };
    Err(Error::Os(format!(
        "the system accepted {sent} of {} key events, and {cleaned} of {} to let go of the rest",
        steps.len(),
        cleanup.len()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Fields;
    use crate::windows::clipboard::{self, CF_UNICODETEXT, set_data};
    use hoardling_core::Wanted;
    use std::cell::RefCell;
    use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        EnableWindow, GetKeyState, KLF_NOTELLSHELL, LoadKeyboardLayoutW, VK_B, VK_C, VK_CONTROL,
        VK_E, VK_OEM_1, VK_SHIFT, VK_V,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassW, SW_SHOW, WM_KEYDOWN, WNDCLASSW, WS_EX_TOPMOST,
        WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOPMOST, SW_MINIMIZE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SetWindowPos, WINDOW_EX_STYLE,
    };
    use windows::core::{PCWSTR, w};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Press {
        key: u16,
        ctrl: bool,
        shift: bool,
        extended: bool,
        scan: bool,
    }

    thread_local! {
        // Filled on the thread that owns the probe window.
        static SEEN: RefCell<Vec<Press>> = const { RefCell::new(Vec::new()) };
    }

    // Keeps every key but the modifiers. Ctrl+C copies like a slow app that
    // lets go of the empty clipboard first, and Ctrl+E only empties it.
    unsafe extern "system" fn probe_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: called by the system on the thread that owns the window.
        unsafe {
            if msg == WM_KEYDOWN {
                let press = Press {
                    key: wparam.0 as u16,
                    ctrl: GetKeyState(VK_CONTROL.0.into()) < 0,
                    shift: GetKeyState(VK_SHIFT.0.into()) < 0,
                    extended: lparam.0 & (1 << 24) != 0,
                    scan: (lparam.0 >> 16) & 0xFF != 0,
                };
                if ![VK_CONTROL.0, VK_SHIFT.0].contains(&press.key) {
                    SEEN.with_borrow_mut(|seen| seen.push(press));
                }
                let copies = press.key == VK_C.0;
                if (copies || press.key == VK_E.0) && press.ctrl {
                    with_clipboard(hwnd, || {
                        let _ = EmptyClipboard();
                    });
                }
                if copies && press.ctrl {
                    std::thread::sleep(Duration::from_millis(100));
                    with_clipboard(hwnd, || {
                        let _ = set_data(CF_UNICODETEXT, b"h\0i\0\0\0");
                    });
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }

    // Other programs look at a changed clipboard too, so it can be busy.
    fn with_clipboard(owner: HWND, work: impl FnOnce()) {
        for _ in 0..50 {
            // SAFETY: the clipboard is closed again on the thread that opened it.
            unsafe {
                if OpenClipboard(Some(owner)).is_ok() {
                    work();
                    let _ = CloseClipboard();
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn press(key: VIRTUAL_KEY, ctrl: bool, shift: bool, extended: bool) -> Press {
        Press {
            key: key.0,
            ctrl,
            shift,
            extended,
            scan: true,
        }
    }

    fn seen() -> Vec<Press> {
        SEEN.with_borrow(|seen| seen.clone())
    }

    fn keys(texts: &[&str]) -> Vec<Keystroke> {
        texts
            .iter()
            .map(|text| Keystroke::parse(text).expect(text))
            .collect()
    }

    fn us_layout() -> HKL {
        load_layout(w!("00000409"), 0x0409)
    }

    // The system can answer with another layout when it lacks the one asked for.
    fn load_layout(name: PCWSTR, language: usize) -> HKL {
        // SAFETY: the name is static.
        let layout = unsafe { LoadKeyboardLayoutW(name, KLF_NOTELLSHELL) }.expect("a layout");
        assert_eq!(layout.0 as usize & 0xFFFF, language, "not installed");
        layout
    }

    fn close(hwnd: HWND) {
        // SAFETY: the window belongs to this thread.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    // The window has to handle messages while the copy waits, as another app would.
    // What was copied is read right after, as the app does.
    fn copy_from_probe(keystroke: &str) -> (Copied, Option<Vec<u8>>, Vec<Press>) {
        let hwnd = open_probe_window();
        let target = Target::capture(hwnd).expect("probe target");
        let keystrokes = keys(&[keystroke]);
        let copying = std::thread::spawn(move || {
            let copied = copy_from(&target, 0, &keystrokes).unwrap();
            let read = || clipboard::read(&|_| Wanted::All, Fields::default());
            let clip = (copied == Copied::Changed).then(|| read().unwrap());
            (copied, clip.flatten())
        });
        pump_until(|| copying.is_finished(), Duration::from_secs(5));
        close(hwnd);
        let (copied, clip) = copying.join().expect("copy thread");
        let text = clip.and_then(|clip| clip.capture.formats.into_iter().next());
        (copied, text.map(|format| format.data), seen())
    }

    fn open_probe_window() -> HWND {
        open_probe(WS_EX_TOPMOST)
    }

    fn open_probe(style: WINDOW_EX_STYLE) -> HWND {
        open_probe_of(None, style)
    }

    fn open_probe_of(owner: Option<HWND>, style: WINDOW_EX_STYLE) -> HWND {
        let class = w!("HoardlingPasteProbe");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(probe_proc),
            lpszClassName: class,
            ..Default::default()
        };
        // SAFETY: the class and title strings are static.
        unsafe {
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                style,
                class,
                w!("probe"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                100,
                100,
                300,
                200,
                owner,
                None,
                None,
                None,
            )
            .expect("probe window");
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            SEEN.with_borrow_mut(Vec::clear);
            hwnd
        }
    }

    fn pump_until(done: impl Fn() -> bool, limit: Duration) {
        let deadline = Instant::now() + limit;
        while !done() && Instant::now() < deadline {
            let mut msg = MSG::default();
            // SAFETY: standard message pump on the creating thread.
            unsafe {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn pastes_into_a_window_we_open() {
        let hwnd = open_probe_window();
        let target = Target::capture(hwnd).expect("probe target");
        let result = paste_to(&target, 0, &[Keystroke::PASTE]);
        pump_until(|| !seen().is_empty(), Duration::from_secs(3));
        close(hwnd);
        assert_eq!(result.unwrap(), Pasted::Sent);
        assert_eq!(seen(), [press(VK_V, true, false, false)]);
    }

    #[test]
    fn pastes_into_the_front_window_without_bringing_one_forward() {
        let hwnd = open_probe_window();
        let target = Target::capture(hwnd).expect("probe target");
        reach(&target, 0).unwrap();
        let sent = send_after(&target, &[Keystroke::PASTE], || in_front(&target, 0));
        pump_until(|| !seen().is_empty(), Duration::from_secs(3));
        assert!(wait_for_modifiers_up(Duration::from_secs(1)));
        let other = open_probe_window();
        reach(&Target::capture(other).expect("second probe"), 0).unwrap();
        let behind = in_front(&target, 0);
        // SAFETY: plain query.
        let front = unsafe { GetForegroundWindow() };
        close(other);
        close(hwnd);
        assert_eq!(sent.unwrap(), Pasted::Sent);
        assert_eq!(behind, Err(Blocked::NotInFront));
        assert_eq!(front, other);
    }

    #[test]
    fn a_dialog_in_front_of_its_window_takes_the_keys_for_it() {
        let hwnd = open_probe_window();
        let target = Target::capture(hwnd).expect("probe target");
        let dialog = open_probe_of(Some(hwnd), WS_EX_TOPMOST);
        let of_dialog = Target::capture(dialog).expect("dialog");
        reach(&of_dialog, 0).unwrap();
        // The person may as well have gone to a search box.
        let of_search_box = in_front(&target, 0);
        // SAFETY: we own the window.
        let _ = unsafe { EnableWindow(hwnd, false) };
        let other = open_probe_window();
        reach(&Target::capture(other).expect("another window"), 0).unwrap();
        let sent = paste_to(&target, 0, &[Keystroke::PASTE]);
        // SAFETY: plain query.
        let front = unsafe { GetForegroundWindow() };
        let entered = send_after(&target, &keys(&["Enter"]), || in_front(&target, 0));
        pump_until(|| !seen().is_empty(), Duration::from_secs(3));
        assert!(wait_for_modifiers_up(Duration::from_secs(1)));
        // The other way round it is another window.
        // SAFETY: we own the window.
        let is_back = unsafe {
            let _ = EnableWindow(hwnd, true);
            SetForegroundWindow(hwnd).as_bool()
        };
        let behind = in_front(&of_dialog, 0);
        close(other);
        // The dialog goes with it.
        close(hwnd);
        assert_eq!(of_search_box, Err(Blocked::NotInFront));
        assert_eq!(sent.unwrap(), Pasted::Sent);
        assert_eq!(front, dialog);
        assert_eq!(entered.unwrap(), Pasted::OnlyCopied(Blocked::NotInFront));
        assert_eq!(seen(), [press(VK_V, true, false, false)]);
        assert!(is_back);
        assert_eq!(behind, Err(Blocked::NotInFront));
    }

    #[test]
    fn a_shift_held_from_the_hotkey_is_let_go_for_good() {
        let hwnd = open_probe_window();
        let target = Target::capture(hwnd).expect("probe target");
        send_input(&[(VK_RSHIFT, false)], us_layout());
        pump_until(|| is_down(VK_RSHIFT), Duration::from_secs(1));
        let held_before = is_down(VK_RSHIFT);
        let result = paste_to(&target, 0, &[Keystroke::PASTE]);
        pump_until(|| !seen().is_empty(), Duration::from_secs(3));
        let held_after = is_down(VK_RSHIFT);
        send_input(&[(VK_RSHIFT, true)], us_layout());
        close(hwnd);
        assert!(held_before, "the test could not hold Shift");
        assert_eq!(result.unwrap(), Pasted::Sent);
        assert_eq!(seen(), [press(VK_V, true, false, false)]);
        assert!(!held_after);
    }

    #[test]
    fn several_chords_arrive_in_order_and_nothing_stays_down() {
        let hwnd = open_probe_window();
        let target = Target::capture(hwnd).expect("probe target");
        let result = paste_to(&target, 0, &keys(&["Ctrl+B", "Shift+Insert"]));
        pump_until(|| seen().len() >= 2, Duration::from_secs(3));
        let stuck: Vec<_> = [VK_LCONTROL, VK_LSHIFT, VK_INSERT]
            .into_iter()
            .filter(|key| is_down(*key))
            .collect();
        close(hwnd);
        assert_eq!(result.unwrap(), Pasted::Sent);
        assert_eq!(
            seen(),
            [
                press(VK_B, true, false, false),
                press(VK_INSERT, false, true, true)
            ]
        );
        assert!(stuck.is_empty(), "{stuck:?}");
    }

    #[test]
    fn a_copy_is_reported_once_it_can_be_read() {
        let (result, text, seen) = copy_from_probe("Ctrl+C");
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(result, Copied::Changed);
        assert_eq!(text.as_deref(), Some(&b"hi"[..]));
    }

    #[test]
    fn a_copy_without_content_is_reported_as_nothing() {
        for keystroke in ["Ctrl+Insert", "Ctrl+E"] {
            let (result, _, seen) = copy_from_probe(keystroke);
            assert_eq!(seen.len(), 1, "{seen:?}");
            assert_eq!(result, Copied::Nothing, "{keystroke}");
        }
    }

    #[test]
    fn copies_only_from_the_window_in_front() {
        let hwnd = open_probe_window();
        let target = Target::capture(hwnd).expect("probe target");
        reach(&target, 0).unwrap();
        let copy = |target: &Target, text: &str| {
            let (target, keystrokes) = (target.clone(), keys(&[text]));
            let copying =
                std::thread::spawn(move || copy_if_in_front(&target, 0, &keystrokes).unwrap());
            pump_until(|| copying.is_finished(), Duration::from_secs(5));
            copying.join().expect("copy thread")
        };
        let in_front = copy(&target, "Ctrl+C");
        let keys_in_front = seen();
        let unusable = copy(&target, "Ctrl+\u{1F600}");
        let keys_unusable = seen();

        let other = open_probe_window();
        reach(&Target::capture(other).expect("second probe"), 0).unwrap();
        let behind = copy(&target, "Ctrl+C");
        // SAFETY: plain query.
        let front = unsafe { GetForegroundWindow() };
        let keys_behind = seen();
        close(other);
        close(hwnd);
        let closed = copy(&target, "Ctrl+C");

        assert_eq!(in_front, Copied::Changed);
        assert_eq!(keys_in_front, [press(VK_C, true, false, false)]);
        assert_eq!(unusable, Copied::NotSent(Blocked::NotInFront));
        assert_eq!(keys_unusable, keys_in_front);
        assert_eq!(behind, Copied::NotSent(Blocked::NotInFront));
        assert_eq!(front, other);
        // Both probes share this list, and opening the second one empties it.
        assert_eq!(keys_behind, []);
        assert_eq!(closed, Copied::NotSent(Blocked::NoTarget));
    }

    #[test]
    fn closed_target_gives_no_target() {
        let hwnd = open_probe_window();
        let target = Target::capture(hwnd).expect("probe target");
        // SAFETY: we own the window.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        assert_eq!(
            paste_to(&target, 0, &[Keystroke::PASTE]).unwrap(),
            Pasted::OnlyCopied(Blocked::NoTarget)
        );
    }

    #[test]
    fn a_reused_handle_with_another_owner_gives_no_target() {
        let hwnd = open_probe_window();
        let mut target = Target::capture(hwnd).expect("probe target");
        target.pid += 1;
        let result = paste_to(&target, 0, &[Keystroke::PASTE]);
        // SAFETY: we own the window.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        assert_eq!(result.unwrap(), Pasted::OnlyCopied(Blocked::NoTarget));
    }

    #[test]
    fn with_nothing_remembered_there_is_no_target() {
        *lock_target() = None;
        assert_eq!(paste().unwrap(), Pasted::OnlyCopied(Blocked::NoTarget));
        assert_eq!(
            copy_with(&keys(&["Ctrl+C"])).unwrap(),
            Copied::NotSent(Blocked::NoTarget)
        );
        assert!(target_app().is_none());
    }

    #[test]
    fn the_target_is_named_until_its_window_closes() {
        let hwnd = open_probe_window();
        *lock_target() = Target::capture(hwnd);
        let open = target_app();
        let target = target().expect("it was just set");
        assert_eq!(app_of(&target), open);
        close(hwnd);
        let closed = target_app();
        assert_eq!(app_of(&target), None);
        *lock_target() = None;
        let exe = std::env::current_exe().unwrap();
        let open = open.unwrap();
        assert_eq!(
            open.program.as_deref(),
            exe.file_name().and_then(|n| n.to_str())
        );
        assert!(open.path.unwrap().ends_with(&open.program.unwrap()));
        assert!(closed.is_none());
    }

    #[test]
    fn a_key_the_layout_lacks_is_an_error() {
        let layout = us_layout();
        assert_eq!(virtual_key(Key::Char(';'), layout).unwrap(), VK_OEM_1);
        for text in ["Ctrl+?", "Ctrl+\u{416}", "Ctrl+\u{1F600}"] {
            let error = chord_steps(&keys(&[text]), layout).unwrap_err();
            assert!(error.to_string().contains("no key"), "{error}");
            assert!(matches!(error, Error::Keys(_)));
        }
    }

    #[test]
    fn scan_codes_come_from_the_layout_that_is_passed() {
        let german = load_layout(w!("00000407"), 0x0407);
        let scan = |key: char, layout| {
            let key = virtual_key(Key::Char(key), layout).unwrap();
            // SAFETY: key_input always fills in the keyboard part.
            unsafe { key_input(key, false, layout).Anonymous.ki.wScan }
        };
        // Y and Z trade places between the two.
        assert_eq!(
            [scan('y', us_layout()), scan('z', us_layout())],
            [0x15, 0x2C]
        );
        assert_eq!([scan('y', german), scan('z', german)], [0x2C, 0x15]);
        // The key right of P, and the one right of that.
        assert_eq!([scan('[', us_layout()), scan('+', german)], [0x1A, 0x1B]);
    }

    #[test]
    fn an_empty_list_is_an_error() {
        let error = chord_steps(&[], us_layout()).unwrap_err();
        assert!(matches!(error, Error::Keys(_)));
    }

    #[test]
    fn function_keys_have_their_own_codes() {
        let layout = us_layout();
        assert_eq!(virtual_key(Key::Function(1), layout).unwrap(), VK_F1);
        assert_eq!(virtual_key(Key::Function(24), layout).unwrap().0, 0x87);
    }

    #[test]
    fn a_partial_send_lets_go_of_what_went_down() {
        let steps = chord_steps(&keys(&["Ctrl+Shift+V", "Alt+B"]), us_layout()).unwrap();
        let ups_after = |accepted: usize| {
            let calls = RefCell::new(Vec::new());
            let result = send_all(&steps, |sent| {
                calls.borrow_mut().push(sent.to_vec());
                if calls.borrow().len() == 1 {
                    accepted
                } else {
                    sent.len()
                }
            });
            // Not `Error::Keys`, after which nothing can have been sent.
            assert!(matches!(result, Err(Error::Os(_))));
            calls.into_inner().split_off(1)
        };
        assert!(ups_after(0).is_empty());
        assert_eq!(ups_after(2), [[(VK_LSHIFT, true), (VK_LCONTROL, true)]]);
        assert_eq!(ups_after(4), [[(VK_LSHIFT, true), (VK_LCONTROL, true)]]);
        assert!(ups_after(6).is_empty());
        // Alt on its own would open the menu bar.
        let filler = [(UNASSIGNED_KEY, false), (UNASSIGNED_KEY, true)];
        assert_eq!(ups_after(7), [[filler[0], filler[1], (VK_LMENU, true)]]);
    }

    #[test]
    fn our_own_windows_are_not_remembered() {
        let hwnd = open_probe_window();
        // SAFETY: plain query.
        assert!(!is_usable(hwnd, unsafe { GetCurrentProcessId() }));
        // SAFETY: we own the window.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    // Puts a probe above every window that does not stay on top.
    fn raise(hwnd: HWND) {
        for band in [HWND_TOPMOST, HWND_NOTOPMOST] {
            let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
            // SAFETY: we own the window.
            unsafe { SetWindowPos(hwnd, Some(band), 0, 0, 0, 0, flags) }.expect("reorder");
        }
    }

    #[test]
    fn the_window_used_last_is_one_that_a_person_can_have_used() {
        let plain = open_probe(WINDOW_EX_STYLE::default());
        raise(plain);
        // Above `plain` in the stack, as every window that stays on top is.
        let pinned = open_probe_window();
        let got = used_last(0);
        let passed_over = [WS_EX_TOOLWINDOW, WS_EX_NOACTIVATE, WS_EX_TRANSPARENT].map(|style| {
            let above = open_probe(style);
            raise(above);
            let got = used_last(0);
            close(above);
            got
        });
        // SAFETY: we own the window.
        unsafe {
            let _ = ShowWindow(plain, SW_MINIMIZE);
        }
        let without = used_last(0);
        close(pinned);
        close(plain);
        assert_eq!(got, Some(plain));
        assert_eq!(passed_over, [Some(plain); 3]);
        // The runner may have windows of its own, which come before `pinned`.
        assert!(
            without == Some(pinned) || without.is_some_and(|w| w != plain && !stays_on_top(w)),
            "{without:?}"
        );
        assert!(is_shell_class("TopLevelWindowForOverflowXamlIsland"));
    }

    #[test]
    fn desktop_and_taskbar_are_not_targets() {
        // SAFETY: plain queries.
        unsafe {
            assert!(!is_usable(GetDesktopWindow(), 0));
            assert!(!is_usable(GetShellWindow(), 0));
        }
        assert!(is_shell_class("Shell_TrayWnd"));
        assert!(is_shell_class("Shell_SecondaryTrayWnd"));
        assert!(is_shell_class("TopLevelWindowForOverflowXamlIsland"));
        assert!(!is_shell_class("Notepad"));
    }

    #[test]
    fn high_or_unknown_integrity_is_an_administrator() {
        assert!(!counts_as_administrator(Some(0x2000)));
        assert!(!counts_as_administrator(Some(0x2100)));
        assert!(counts_as_administrator(Some(0x3000)));
        assert!(counts_as_administrator(Some(0x4000)));
        assert!(counts_as_administrator(None));
    }

    // Our own window has our own rights, whatever the test was started with.
    #[test]
    fn the_target_has_the_rights_of_its_program() {
        let hwnd = open_probe_window();
        let target = Target::capture(hwnd).unwrap();
        let open = target.is_administrator();
        close(hwnd);
        assert_eq!(open, crate::windows::elevate::is_elevated());
        assert!(target.is_administrator());
    }

    #[test]
    fn another_window_of_the_same_program_is_another_target() {
        fn can_be_sent<T: Send + Clone>() {}
        can_be_sent::<Target>();

        *lock_target() = None;
        assert_eq!(target(), None);

        let (first, second) = (open_probe_window(), open_probe_window());
        *lock_target() = Target::capture(first);
        let remembered = target().unwrap();
        assert_eq!(target().as_ref(), Some(&remembered));
        *lock_target() = Target::capture(second);
        assert_ne!(target().as_ref(), Some(&remembered));
        // Our own window is not one to bring forward.
        assert_eq!(bring_forward(&remembered), Err(Blocked::NoTarget));
        assert_eq!(
            paste_if_in_front(&remembered, &[Keystroke::PASTE]).unwrap(),
            Pasted::OnlyCopied(Blocked::NoTarget)
        );
        let shown = format!("{remembered:?}");
        assert_eq!(
            shown,
            format!("Target {{ pid: {}, .. }}", std::process::id())
        );
        close(first);
        close(second);
        *lock_target() = None;
    }

    #[test]
    fn higher_or_unknown_integrity_blocks() {
        assert!(!blocks_paste(Some(0x2000), Some(0x2000)));
        assert!(!blocks_paste(Some(0x3000), Some(0x2000)));
        assert!(blocks_paste(Some(0x2000), Some(0x3000)));
        assert!(blocks_paste(Some(0x2000), None));
        assert!(blocks_paste(None, Some(0x2000)));
    }

    fn paste_steps() -> Vec<Step> {
        chord_steps(&[Keystroke::PASTE], us_layout()).unwrap()
    }

    #[test]
    fn plain_paste_is_four_events() {
        assert_eq!(
            with_releases(&[], &paste_steps()),
            [
                (VK_LCONTROL, false),
                (VK_V, false),
                (VK_V, true),
                (VK_LCONTROL, true)
            ]
        );
    }

    #[test]
    fn held_keys_are_released_first_and_not_pressed_again() {
        let steps = with_releases(&[VK_LSHIFT, VK_LMENU], &paste_steps());
        assert_eq!(
            steps[..4],
            [
                (UNASSIGNED_KEY, false),
                (UNASSIGNED_KEY, true),
                (VK_LSHIFT, true),
                (VK_LMENU, true)
            ]
        );
        assert_eq!(steps[4..], paste_steps());
    }

    #[test]
    fn shift_alone_needs_no_filler_key() {
        let steps = with_releases(&[VK_RSHIFT], &paste_steps());
        assert_eq!(steps[0], (VK_RSHIFT, true));
        assert!(!steps.iter().any(|&(key, _)| key == UNASSIGNED_KEY));
    }
}
