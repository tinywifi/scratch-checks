use super::clipboard;
use super::front::names_of;
use super::type_text::{ANSWER, focused_window};
use crate::keystroke::{Copied, Key, Keystroke, may_get, no_key_types, wait_for_copy};
use crate::place::{Asking, PATIENCE};
use crate::type_text::wait_until_up;
use crate::{Blocked, Error, Pasted};
use hoardling_core::App;
use objc2::MainThreadMarker;
use objc2::rc::autoreleasepool;
use objc2::runtime::NSObjectProtocol;
use objc2::{msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSRunningApplication, NSWorkspace,
};
use objc2_application_services::{
    AXIsProcessTrusted, AXIsProcessTrustedWithOptions, kAXTrustedCheckOptionPrompt,
};
use objc2_core_foundation::{CFBoolean, CFData, CFDictionary, CFRetained, CFString, CFType};
use objc2_core_graphics::{
    CGEvent, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
};
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

type Pid = i32;

static TARGET: Mutex<Option<Target>> = Mutex::new(None);
static APP: Asking = Asking::new();

const POLL: Duration = Duration::from_millis(10);
// Two waits of this length, so about 300 ms in the worst case.
const POLLS: u32 = 15;
const SETTLE: Duration = Duration::from_millis(20);

// What each key types with Command held, by virtual key code. The letter keys
// and the punctuation among them all sit below 0x33.
type Layout = [Option<char>; 0x33];

static LAYOUT: Mutex<Option<Layout>> = Mutex::new(None);

/// A character that one key press types, with that key and its modifiers.
pub(super) type Typing = (char, u16, CGEventFlags);

// Read along with `LAYOUT`, for typing text. Keys with fewer modifiers come first.
pub(super) static TYPING: Mutex<Vec<Typing>> = Mutex::new(Vec::new());

// The same for a US keyboard, used until a layout has been read. The gap is
// the extra key of ISO keyboards.
const US_KEYS: &str = "asdfhgzxcv\0bqweryt123465=97-80]ou[ip\rlj'k;\\,/nm.\t `";

// Left and right of Shift, Control, Option and Command.
const MODIFIERS: [u16; 8] = [0x38, 0x3C, 0x3B, 0x3E, 0x3A, 0x3D, 0x37, 0x36];

const FUNCTION_KEYS: [u16; 20] = [
    0x7A, 0x78, 0x63, 0x76, 0x60, 0x61, 0x62, 0x64, 0x65, 0x6D, 0x67, 0x6F, 0x69, 0x6B, 0x71, 0x6A,
    0x40, 0x4F, 0x50, 0x5A,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Step {
    pub(super) code: u16,
    pub(super) up: bool,
    pub(super) flags: CGEventFlags,
}

pub(super) trait Desktop {
    fn trusted(&self) -> bool;
    fn frontmost(&self) -> Option<Pid>;
    fn running(&self, pid: Pid) -> bool;
    /// When the process started.
    fn started(&self, pid: Pid) -> Option<(u64, u64)>;
    /// The window that gets the keys of this app, if it says so within `limit`.
    fn window(&self, pid: Pid, limit: Duration) -> Option<Window>;
    /// False when the system did not take the request.
    fn activate(&self, pid: Pid) -> bool;
    fn change_count(&self) -> isize;
    fn clipboard_is_empty(&self) -> bool;
    fn type_steps(&self, chords: &[Step]) -> Result<(), Error>;
    fn pause(&self, time: Duration);
}

/// Main thread only: it reads the keyboard layout, which the system insists
/// on being done there. Answers `false` when no app is in front, and the target
/// from before is then forgotten. With our own app in front it is kept, and the
/// answer says whether there is one.
pub fn remember_target() -> bool {
    refresh_layout();
    remember(&System, own_pid())
}

fn remember(desktop: &dyn Desktop, own: Pid) -> bool {
    let front = desktop.frontmost();
    if front == Some(own) {
        return lock_target().is_some();
    }
    let target = front.map(|pid| Target {
        pid,
        started: desktop.started(pid),
        // Our window opens after this, so the app gets little time to answer.
        window: desktop
            .trusted()
            .then(|| desktop.window(pid, PATIENCE))
            .flatten(),
    });
    let found = target.is_some();
    *lock_target() = target;
    found
}

/// Main thread only. Call it when the user picks a clip, before `paste`.
/// Hiding our app hands the front back, and on macOS 14 and later we also
/// yield activation to the remembered app, which newer systems require
/// before they let another app be brought forward.
pub fn give_way() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    // The layout may have changed while our window was open.
    refresh_layout();
    let app = NSApplication::sharedApplication(mtm);
    let target = lock_target().as_ref().map(|target| target.pid);
    let running = target.and_then(NSRunningApplication::runningApplicationWithProcessIdentifier);
    if let Some(running) = running
        && app.respondsToSelector(sel!(yieldActivationToApplication:))
    {
        app.yieldActivationToApplication(&running);
    }
    app.hide(None);
}

/// For a worker thread, since it waits for the other app to come forward and
/// may block for a fraction of a second. It never reads the layout.
pub fn paste() -> Result<Pasted, Error> {
    paste_with(&[Keystroke::PASTE])
}

/// `paste_with` for an app that is in front already. It never brings one
/// forward, and answers `NotInFront` when the person has gone to another. Every
/// window of the app takes the keys, but Enter only the one that was in front when
/// the app was remembered.
pub fn paste_if_in_front(target: &Target, keystrokes: &[Keystroke]) -> Result<Pasted, Error> {
    let target = Some(target);
    autoreleasepool(|_| send_after(&System, target, keystrokes, || in_front(&System, target)))
}

/// Waits up to `limit` until Shift, Control, Option and Command are all up, and
/// answers whether they are.
pub fn wait_for_modifiers_up(limit: Duration) -> bool {
    let down = |code| CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, code);
    wait_until_up(|| MODIFIERS.into_iter().any(down), limit, &mut || false)
}

/// Brings the remembered app to the front and sends nothing: the first half of
/// `paste`, with the same waiting.
pub fn bring_forward(target: &Target) -> Result<(), Blocked> {
    autoreleasepool(|_| reach(&System, Some(target)))
}

/// The remembered app's process, so that a later one of the same program, or one
/// that got its id, is told apart. Windows of one process are not, except for Enter.
#[derive(Debug, Clone)]
pub struct Target {
    pub(super) pid: Pid,
    /// Seconds and microseconds, read when the app was remembered. `None` if the
    /// system did not tell.
    started: Option<(u64, u64)>,
    /// `None` if the app did not tell in time, or without the permission.
    window: Option<Window>,
}

// Without the window, because an app that was too busy to name it is still the same.
impl PartialEq for Target {
    fn eq(&self, other: &Target) -> bool {
        (self.pid, self.started) == (other.pid, other.started)
    }
}

impl Eq for Target {}

/// The name that the accessibility interface has for a window.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Window(CFRetained<CFType>);

// SAFETY: nothing changes the name once it is made, and the counting of references in
// Core Foundation is safe across threads.
unsafe impl Send for Window {}
// SAFETY: as above.
unsafe impl Sync for Window {}

impl Target {
    /// One that no app has, for the fake platform.
    pub(crate) fn made_up(number: u32) -> Target {
        Target {
            pid: -1 - number as Pid,
            started: None,
            window: None,
        }
    }
}

pub fn target() -> Option<Target> {
    lock_target().clone()
}

fn process_start(pid: Pid) -> Option<(u64, u64)> {
    let mut info = MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` has room for `size` bytes, and is read only when the call
    // says that it has filled all of them.
    unsafe {
        let filled = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        );
        (filled == size).then(|| {
            let info = info.assume_init();
            (info.pbi_start_tvsec, info.pbi_start_tvusec)
        })
    }
}

/// `paste` for an app that takes other keys. They are sent in the order given.
pub fn paste_with(keystrokes: &[Keystroke]) -> Result<Pasted, Error> {
    let target = target();
    autoreleasepool(|_| paste_into(&System, target.as_ref(), keystrokes))
}

/// Asks the remembered app to copy, and waits up to a second for something new
/// that can be read. Call it from the worker thread, like `paste`.
pub fn copy_with(keystrokes: &[Keystroke]) -> Result<Copied, Error> {
    let target = target();
    autoreleasepool(|_| copy_from(&System, target.as_ref(), keystrokes))
}

/// The remembered app, for an `AppList`. `None` once it has quit.
pub fn target_app() -> Option<App> {
    app_of(&target()?)
}

/// `target_app` for any app.
pub fn app_of(target: &Target) -> Option<App> {
    if process_start(target.pid) != target.started {
        return None;
    }
    autoreleasepool(|_| {
        let app = NSRunningApplication::runningApplicationWithProcessIdentifier(target.pid)?;
        Some(names_of(&app))
    })
}

/// `copy_with` for an app that is in front already. All events are made before the
/// first of them is posted, so whatever goes wrong, no key was sent.
pub(super) fn copy_if_in_front(target: &Target, keystrokes: &[Keystroke]) -> Copied {
    autoreleasepool(|_| copy_in_front(&System, target, keystrokes))
}

fn copy_in_front(desktop: &dyn Desktop, target: &Target, keystrokes: &[Keystroke]) -> Copied {
    // Nothing says better that no key was sent.
    const NOT_SENT: Copied = Copied::NotSent(Blocked::NotInFront);
    let Ok(steps) = chord_steps(keystrokes, lock_layout().as_ref()) else {
        return NOT_SENT;
    };
    let target = Some(target);
    if let Err(blocked) =
        in_front(desktop, target).and_then(|()| check(desktop, target, keystrokes))
    {
        return Copied::NotSent(blocked);
    }
    copy_by(desktop, &steps).unwrap_or(NOT_SENT)
}

/// Shows the system's Accessibility prompt. Returns whether access is already granted.
pub fn request_permission() -> bool {
    let Some(yes) = (unsafe { objc2_core_foundation::kCFBooleanTrue }) else {
        return false;
    };
    let key: &CFString = unsafe { kAXTrustedCheckOptionPrompt };
    let options = CFDictionary::<CFString, CFBoolean>::from_slices(&[key], &[yes]);
    unsafe { AXIsProcessTrustedWithOptions(Some(options.as_opaque())) }
}

fn paste_into(
    desktop: &dyn Desktop,
    target: Option<&Target>,
    keystrokes: &[Keystroke],
) -> Result<Pasted, Error> {
    send_after(desktop, target, keystrokes, || reach(desktop, target))
}

// The keys are worked out first, so that an unusable one moves no window.
fn send_after(
    desktop: &dyn Desktop,
    target: Option<&Target>,
    keystrokes: &[Keystroke],
    ready: impl FnOnce() -> Result<(), Blocked>,
) -> Result<Pasted, Error> {
    let steps = chord_steps(keystrokes, lock_layout().as_ref())?;
    if let Err(blocked) = ready().and_then(|()| check(desktop, target, keystrokes)) {
        return Ok(Pasted::OnlyCopied(blocked));
    }
    desktop.type_steps(&steps)?;
    Ok(Pasted::Sent)
}

fn copy_from(
    desktop: &dyn Desktop,
    target: Option<&Target>,
    keystrokes: &[Keystroke],
) -> Result<Copied, Error> {
    let steps = chord_steps(keystrokes, lock_layout().as_ref())?;
    if let Err(blocked) = reach(desktop, target).and_then(|()| check(desktop, target, keystrokes)) {
        return Ok(Copied::NotSent(blocked));
    }
    copy_by(desktop, &steps)
}

fn copy_by(desktop: &dyn Desktop, steps: &[Step]) -> Result<Copied, Error> {
    let before = desktop.change_count();
    desktop.type_steps(steps)?;
    // Clearing the clipboard is what moves the count, and the data comes after.
    let arrived = || desktop.change_count() != before && !desktop.clipboard_is_empty();
    let copied = wait_for_copy(arrived, |time| desktop.pause(time));
    if copied == Copied::Changed {
        // Some apps name the types just before they add the data. Only reading
        // it would show that, and reading can make the system ask the user.
        desktop.pause(POLL);
    }
    Ok(copied)
}

// Makes sure keys sent now go to the remembered app and nowhere else.
fn reach(desktop: &dyn Desktop, target: Option<&Target>) -> Result<(), Blocked> {
    let pid = may_be_typed_into(desktop, target)?;
    if !wait_for_front(desktop, pid) {
        // Hiding our app usually did it already; ask directly only if it did not.
        if !desktop.activate(pid) || !wait_for_front(desktop, pid) {
            return Err(Blocked::NotInFront);
        }
    }
    desktop.pause(SETTLE);
    Ok(())
}

pub(super) fn in_front(desktop: &dyn Desktop, target: Option<&Target>) -> Result<(), Blocked> {
    let pid = may_be_typed_into(desktop, target)?;
    if desktop.frontmost() != Some(pid) {
        return Err(Blocked::NotInFront);
    }
    Ok(())
}

// For a target that is in front.
fn check(
    desktop: &dyn Desktop,
    target: Option<&Target>,
    keystrokes: &[Keystroke],
) -> Result<(), Blocked> {
    let target = target.ok_or(Blocked::NoTarget)?;
    let window = || {
        let window = desktop.window(target.pid, ANSWER);
        // The answer can take a moment, so the app is looked at once more.
        window.filter(|_| desktop.frontmost() == Some(target.pid))
    };
    if !may_get(keystrokes, target.window.as_ref(), window) {
        return Err(Blocked::NotInFront);
    }
    Ok(())
}

fn may_be_typed_into(desktop: &dyn Desktop, target: Option<&Target>) -> Result<Pid, Blocked> {
    if !desktop.trusted() {
        return Err(Blocked::NeedsPermission);
    }
    // Another start time means that the id has gone to another process.
    target
        .filter(|t| desktop.running(t.pid) && desktop.started(t.pid) == t.started)
        .map(|t| t.pid)
        .ok_or(Blocked::NoTarget)
}

fn wait_for_front(desktop: &dyn Desktop, pid: Pid) -> bool {
    for _ in 0..POLLS {
        if desktop.frontmost() == Some(pid) {
            return true;
        }
        desktop.pause(POLL);
    }
    false
}

fn lock_target() -> MutexGuard<'static, Option<Target>> {
    TARGET.lock().unwrap_or_else(|e| e.into_inner())
}

fn lock_layout() -> MutexGuard<'static, Option<Layout>> {
    LAYOUT.lock().unwrap_or_else(|e| e.into_inner())
}

fn chord_steps(keystrokes: &[Keystroke], layout: Option<&Layout>) -> Result<Vec<Step>, Error> {
    let mut steps = Vec::new();
    let mut flags = CGEventFlags::empty();
    for (key, up) in keystrokes.iter().flat_map(|keystroke| keystroke.steps()) {
        flags.set(flag_of(key), !up);
        let code = key_code(key, layout)?;
        steps.push(Step { code, up, flags });
    }
    if steps.is_empty() {
        return Err(Error::Keys("there is no keystroke to send".into()));
    }
    Ok(steps)
}

fn flag_of(key: Key) -> CGEventFlags {
    match key {
        Key::Ctrl => CGEventFlags::MaskControl,
        Key::Alt => CGEventFlags::MaskAlternate,
        Key::Shift => CGEventFlags::MaskShift,
        Key::Cmd => CGEventFlags::MaskCommand,
        _ => CGEventFlags::empty(),
    }
}

fn key_code(key: Key, layout: Option<&Layout>) -> Result<u16, Error> {
    Ok(match key {
        Key::Ctrl => 0x3B,
        Key::Alt => 0x3A,
        Key::Shift => 0x38,
        Key::Cmd => 0x37,
        Key::Char(c) => key_typing(c, layout).ok_or_else(|| no_key_types(c))?,
        Key::Function(number) => *FUNCTION_KEYS
            .get(usize::from(number) - 1)
            .ok_or_else(|| Error::Keys(format!("Macs have no F{number} key; use F1 to F20")))?,
        Key::Enter => 0x24,
        Key::Escape => 0x35,
        Key::Tab => 0x30,
        Key::Space => 0x31,
        Key::Backspace => 0x33,
        // Help on Apple keyboards, in the place of Insert.
        Key::Insert => 0x72,
        Key::Delete => 0x75,
        Key::Home => 0x73,
        Key::End => 0x77,
        Key::PageUp => 0x74,
        Key::PageDown => 0x79,
        Key::Left => 0x7B,
        Key::Right => 0x7C,
        Key::Up => 0x7E,
        Key::Down => 0x7D,
    })
}

// A shortcut goes to whichever key makes its letter while Command is held,
// which for V is not key 9 on Dvorak, Colemak and similar layouts. Letters and
// digits a layout does not have there keep their place on a US keyboard.
fn key_typing(c: char, layout: Option<&Layout>) -> Option<u16> {
    let on_us = || US_KEYS.chars().position(|key| key == c);
    let code = match layout {
        Some(layout) => layout
            .iter()
            .position(|key| *key == Some(c))
            .or_else(|| on_us().filter(|_| c.is_ascii_alphanumeric())),
        None => on_us(),
    };
    code.and_then(|code| u16::try_from(code).ok())
}

/// What the key types that has this sign on a US keyboard. Main thread only. A layout that was switched on
/// while our window is open counts from the next time.
pub(crate) fn printed(key: char) -> Option<char> {
    if lock_layout().is_none() {
        refresh_layout();
    }
    sign_at(key, lock_layout().as_ref()?)
}

fn sign_at(key: char, layout: &Layout) -> Option<char> {
    let place = US_KEYS.chars().position(|sign| sign == key)?;
    layout[place]
}

fn own_pid() -> Pid {
    std::process::id() as Pid
}

pub(super) struct System;

impl Desktop for System {
    fn started(&self, pid: Pid) -> Option<(u64, u64)> {
        process_start(pid)
    }

    fn trusted(&self) -> bool {
        unsafe { AXIsProcessTrusted() }
    }

    fn frontmost(&self) -> Option<Pid> {
        let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
        Some(app.processIdentifier())
    }

    fn running(&self, pid: Pid) -> bool {
        NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
            .is_some_and(|app| !app.isTerminated())
    }

    fn window(&self, pid: Pid, limit: Duration) -> Option<Window> {
        APP.ask(Instant::now() + limit, move || {
            focused_window(pid, limit).map(Window)
        })
    }

    fn activate(&self, pid: Pid) -> bool {
        let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) else {
            return false;
        };
        // `activate` arrived in macOS 14, where the options of the old call stopped working.
        if app.respondsToSelector(sel!(activate)) {
            let _: () = unsafe { msg_send![&*app, activate] };
            true
        } else {
            #[allow(deprecated)]
            let options = NSApplicationActivationOptions::ActivateAllWindows
                | NSApplicationActivationOptions::ActivateIgnoringOtherApps;
            app.activateWithOptions(options)
        }
    }

    fn change_count(&self) -> isize {
        clipboard::change_count()
    }

    fn clipboard_is_empty(&self) -> bool {
        clipboard::is_empty()
    }

    fn type_steps(&self, chords: &[Step]) -> Result<(), Error> {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        // All are made before the first is posted, so a failure leaves no key down.
        let events = releases(chords, |code| {
            CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, code)
        })
        .iter()
        .chain(chords)
        .map(|step| {
            let event = CGEvent::new_keyboard_event(source.as_deref(), step.code, !step.up)
                .ok_or_else(|| Error::Os("could not create a key event".into()))?;
            CGEvent::set_flags(Some(&event), step.flags);
            Ok(event)
        })
        .collect::<Result<Vec<_>, Error>>()?;
        for event in &events {
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
        }
        Ok(())
    }

    fn pause(&self, time: Duration) {
        std::thread::sleep(time);
    }
}

// A modifier still held from the hotkey would join the chord, and a key of the
// chord that is already down would arrive as a repeat.
pub(super) fn releases(chords: &[Step], is_down: impl Fn(u16) -> bool) -> Vec<Step> {
    let mut codes = MODIFIERS.to_vec();
    for step in chords {
        if !codes.contains(&step.code) {
            codes.push(step.code);
        }
    }
    codes.retain(|code| is_down(*code));
    let release = |code| Step {
        code,
        up: true,
        flags: CGEventFlags::empty(),
    };
    codes.into_iter().map(release).collect()
}

fn refresh_layout() {
    // The input source calls assert that they run on the main thread, and
    // that assertion aborts the process on recent systems.
    if unsafe { pthread_main_np() } == 0 {
        return;
    }
    // A failed read clears it rather than keeping a layout the user may have
    // switched away from.
    TYPING.lock().unwrap_or_else(|e| e.into_inner()).clear();
    *lock_layout() = read_layout();
}

// An input method that is neither a plain layout nor in its letters mode takes
// key presses to compose with. Main thread only.
pub(super) fn input_method_composes() -> bool {
    let Some(source) = NonNull::new(unsafe { TISCopyCurrentKeyboardInputSource() }) else {
        return false;
    };
    // Copy rule: we own the source and release it when this drops.
    let source: CFRetained<CFType> = unsafe { CFRetained::from_raw(source) };
    let property = |key| unsafe { TISGetInputSourceProperty(&source, key) };
    let kind = unsafe {
        property(kTISPropertyInputSourceType)
            .cast::<CFString>()
            .as_ref()
    };
    let ascii = unsafe {
        property(kTISPropertyInputSourceIsASCIICapable)
            .cast::<CFBoolean>()
            .as_ref()
    };
    composes(
        kind == Some(unsafe { kTISTypeKeyboardLayout }),
        ascii.is_some_and(CFBoolean::as_bool),
    )
}

fn composes(is_layout: bool, types_ascii: bool) -> bool {
    !is_layout && !types_ascii
}

// Layouts without Latin letters give way to the ASCII-capable one the system
// uses for shortcuts.
fn read_layout() -> Option<Layout> {
    let source = NonNull::new(unsafe { TISCopyCurrentASCIICapableKeyboardLayoutInputSource() })?;
    // Copy rule: we own the source and release it when this drops.
    let source: CFRetained<CFType> = unsafe { CFRetained::from_raw(source) };
    let data = unsafe { TISGetInputSourceProperty(&source, kTISPropertyUnicodeKeyLayoutData) };
    let layout = unsafe { data.as_ref()? };
    let bytes = unsafe { layout.as_bytes_unchecked() };
    if bytes.is_empty() {
        return None;
    }
    let keyboard = CGEventSource::keyboard_type(None);
    let translate = |code, action, state, options| {
        let mut dead = 0u32;
        let mut length = 0usize;
        let mut text = [0u16; 4];
        let status = unsafe {
            UCKeyTranslate(
                bytes.as_ptr(),
                code,
                action,
                state,
                keyboard,
                options,
                &mut dead,
                text.len(),
                &mut length,
                text.as_mut_ptr(),
            )
        };
        if status != 0 || length != 1 {
            return None;
        }
        char::from_u32(u32::from(text[0]))
    };
    // Dead keys give nothing here, so they are not used for typing.
    let states = [
        (0, CGEventFlags::empty()),
        (SHIFT_STATE, CGEventFlags::MaskShift),
        (OPTION_STATE, CGEventFlags::MaskAlternate),
        (
            SHIFT_STATE | OPTION_STATE,
            CGEventFlags::MaskShift | CGEventFlags::MaskAlternate,
        ),
    ];
    *TYPING.lock().unwrap_or_else(|e| e.into_inner()) = states
        .into_iter()
        .flat_map(|(state, flags)| {
            // 0x5D and 0x5E are the yen and underscore keys of Japanese keyboards.
            (0..0x33).chain([0x5D, 0x5E]).filter_map(move |code| {
                let c = translate(code, KEY_ACTION_DOWN, state, 0)?;
                (!c.is_control()).then_some((c, code, flags))
            })
        })
        .collect();
    let typed_by = |code| {
        translate(code, KEY_ACTION_DISPLAY, COMMAND_STATE, NO_DEAD_KEYS)
            .map(|c| c.to_ascii_lowercase())
    };
    Some(std::array::from_fn(|code| typed_by(code as u16)))
}

const KEY_ACTION_DOWN: u16 = 0;
const KEY_ACTION_DISPLAY: u16 = 3;
const SHIFT_STATE: u32 = 2;
const OPTION_STATE: u32 = 8;
// cmdKey is 0x100 in event modifiers, and UCKeyTranslate takes them shifted right by 8.
const COMMAND_STATE: u32 = 1;
const NO_DEAD_KEYS: u32 = 1;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    static kTISPropertyUnicodeKeyLayoutData: &'static CFString;
    static kTISPropertyInputSourceType: &'static CFString;
    static kTISPropertyInputSourceIsASCIICapable: &'static CFString;
    static kTISTypeKeyboardLayout: &'static CFString;
    fn TISCopyCurrentKeyboardInputSource() -> *mut CFType;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *mut CFType;
    fn TISGetInputSourceProperty(source: &CFType, key: &CFString) -> *const CFData;
    #[allow(clippy::too_many_arguments)]
    fn UCKeyTranslate(
        layout: *const u8,
        key_code: u16,
        key_action: u16,
        modifier_state: u32,
        keyboard_type: u32,
        options: u32,
        dead_key_state: *mut u32,
        max_length: usize,
        actual_length: *mut usize,
        text: *mut u16,
    ) -> i32;
}

unsafe extern "C" {
    fn pthread_main_np() -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macos::type_text::window_to_type_into;
    use objc2_app_kit::NSPasteboard;
    use objc2_application_services::AXUIElement;
    use std::cell::{Cell, RefCell};

    const TARGET_PID: Pid = 42;
    const WINDOW: Pid = 1;
    const DIALOG: Pid = 2;
    const STARTED: (u64, u64) = (7, 0);

    fn remembered() -> Target {
        Target {
            pid: TARGET_PID,
            started: Some(STARTED),
            window: Some(window(WINDOW)),
        }
    }

    // Any two names that differ will do, so these are names of whole apps.
    fn window(number: Pid) -> Window {
        // SAFETY: any process id is accepted, and nobody is asked.
        Window(unsafe { AXUIElement::new_application(number) }.into())
    }

    struct Fake {
        trusted: bool,
        running: bool,
        // Target shows up in front on this call of frontmost(), if ever.
        comes_by_itself_on_call: Option<u32>,
        activation_works: bool,
        /// Whether the system makes key events.
        types: bool,
        front: Cell<Option<Pid>>,
        window: Cell<Option<Pid>>,
        // Another app comes to the front while this one says which window it is.
        is_left_meanwhile: bool,
        calls: Cell<u32>,
        log: RefCell<Vec<&'static str>>,
        typed: RefCell<Vec<Step>>,
        // What the app does with the clipboard when keys arrive.
        clears: bool,
        fills_after: Option<Duration>,
        clipboard: Cell<isize>,
        cleared_at: Cell<Option<Duration>>,
        slept: Cell<Duration>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake {
                trusted: true,
                running: true,
                comes_by_itself_on_call: None,
                activation_works: true,
                types: true,
                front: Cell::new(Some(1)),
                window: Cell::new(Some(WINDOW)),
                is_left_meanwhile: false,
                calls: Cell::new(0),
                log: RefCell::new(Vec::new()),
                typed: RefCell::new(Vec::new()),
                clears: true,
                fills_after: Some(Duration::ZERO),
                clipboard: Cell::new(7),
                cleared_at: Cell::new(None),
                slept: Cell::new(Duration::ZERO),
            }
        }

        fn log(&self) -> Vec<&'static str> {
            self.log.borrow().clone()
        }
    }

    impl Desktop for Fake {
        fn trusted(&self) -> bool {
            self.trusted
        }

        fn frontmost(&self) -> Option<Pid> {
            self.calls.set(self.calls.get() + 1);
            if self.comes_by_itself_on_call == Some(self.calls.get()) {
                self.front.set(Some(TARGET_PID));
            }
            self.front.get()
        }

        fn running(&self, _pid: Pid) -> bool {
            self.running
        }

        fn started(&self, _pid: Pid) -> Option<(u64, u64)> {
            Some(STARTED)
        }

        fn window(&self, _pid: Pid, _limit: Duration) -> Option<Window> {
            self.log.borrow_mut().push("window");
            if self.is_left_meanwhile {
                self.front.set(Some(1));
            }
            self.window.get().map(window)
        }

        fn activate(&self, _pid: Pid) -> bool {
            self.log.borrow_mut().push("activate");
            if self.activation_works {
                self.front.set(Some(TARGET_PID));
            }
            self.activation_works
        }

        fn change_count(&self) -> isize {
            self.clipboard.get()
        }

        fn clipboard_is_empty(&self) -> bool {
            self.cleared_at.get().is_some_and(|cleared| {
                self.fills_after
                    .is_none_or(|wait| self.slept.get() < cleared + wait)
            })
        }

        fn type_steps(&self, chords: &[Step]) -> Result<(), Error> {
            if !self.types {
                return Err(Error::Os("could not create a key event".into()));
            }
            self.log.borrow_mut().push("type");
            self.typed.borrow_mut().extend(chords);
            if self.clears {
                self.clipboard.set(self.clipboard.get() + 1);
                self.cleared_at.set(Some(self.slept.get()));
            }
            Ok(())
        }

        fn pause(&self, time: Duration) {
            self.slept.set(self.slept.get() + time);
        }
    }

    fn paste(fake: &Fake) -> Result<Pasted, Error> {
        paste_into(fake, Some(&remembered()), &[Keystroke::PASTE])
    }

    fn copy(fake: &Fake) -> Copied {
        copy_from(fake, Some(&remembered()), &keys(&["Cmd+C"])).unwrap()
    }

    fn keys(texts: &[&str]) -> Vec<Keystroke> {
        texts
            .iter()
            .map(|text| Keystroke::parse(text).expect(text))
            .collect()
    }

    fn step(code: u16, up: bool, flags: CGEventFlags) -> Step {
        Step { code, up, flags }
    }

    #[test]
    fn already_in_front_is_pasted_without_activating() {
        let fake = Fake::new();
        fake.front.set(Some(TARGET_PID));
        assert_eq!(paste(&fake).unwrap(), Pasted::Sent);
        assert_eq!(fake.log(), ["type"]);
    }

    #[test]
    fn target_that_comes_forward_after_give_way_is_not_activated() {
        let mut fake = Fake::new();
        fake.comes_by_itself_on_call = Some(4);
        assert_eq!(paste(&fake).unwrap(), Pasted::Sent);
        assert_eq!(fake.log(), ["type"]);
    }

    #[test]
    fn keys_for_the_front_app_move_nothing() {
        let send = |fake: &Fake, target: Option<&Target>| {
            let ready = || in_front(fake, target);
            send_after(fake, target, &[Keystroke::PASTE], ready).unwrap()
        };
        let mut fake = Fake::new();
        let behind = send(&fake, Some(&remembered()));
        assert_eq!(behind, Pasted::OnlyCopied(Blocked::NotInFront));
        assert!(fake.log().is_empty());
        let nothing = send(&fake, None);
        assert_eq!(nothing, Pasted::OnlyCopied(Blocked::NoTarget));
        fake.front.set(Some(TARGET_PID));
        assert_eq!(send(&fake, Some(&remembered())), Pasted::Sent);
        assert_eq!(fake.log(), ["type"]);
        fake.trusted = false;
        let untrusted = send(&fake, Some(&remembered()));
        assert_eq!(untrusted, Pasted::OnlyCopied(Blocked::NeedsPermission));
    }

    #[test]
    fn a_dialog_takes_a_paste_but_no_enter() {
        let send = |fake: &Fake, target: &Target, texts: &[&str]| {
            let target = Some(target);
            let ready = || in_front(fake, target);
            send_after(fake, target, &keys(texts), ready).unwrap()
        };
        let refused = Pasted::OnlyCopied(Blocked::NotInFront);
        let mut fake = Fake::new();
        fake.front.set(Some(TARGET_PID));
        assert_eq!(send(&fake, &remembered(), &["Enter"]), Pasted::Sent);
        let unknown = Target {
            window: None,
            ..remembered()
        };
        assert_eq!(send(&fake, &unknown, &["Enter"]), refused);
        fake.typed.borrow_mut().clear();
        // The second is an app that gave no answer in time.
        for window in [Some(DIALOG), None] {
            fake.window.set(window);
            for texts in [&["Enter"][..], &["Cmd+V", "Enter"]] {
                assert_eq!(send(&fake, &remembered(), texts), refused);
                let copied = copy_from(&fake, Some(&remembered()), &keys(texts)).unwrap();
                assert_eq!(copied, Copied::NotSent(Blocked::NotInFront));
                let copied = copy_in_front(&fake, &remembered(), &keys(texts));
                assert_eq!(copied, Copied::NotSent(Blocked::NotInFront));
            }
            assert!(fake.typed.borrow().is_empty());
            assert_eq!(send(&fake, &remembered(), &["Cmd+V"]), Pasted::Sent);
            fake.typed.borrow_mut().clear();
        }
        fake.window.set(Some(WINDOW));
        fake.is_left_meanwhile = true;
        assert_eq!(send(&fake, &remembered(), &["Enter"]), refused);
        assert!(fake.typed.borrow().is_empty());
    }

    #[test]
    fn typing_moves_no_app_either() {
        let refusal = |fake: &Fake| {
            let window = window_to_type_into(fake, &remembered());
            window.err().unwrap().to_string()
        };
        let mut fake = Fake::new();
        assert!(refusal(&fake).contains("not in front"));
        fake.trusted = false;
        assert!(refusal(&fake).contains("Accessibility"));
        assert!(fake.log().is_empty());
    }

    #[test]
    fn activates_only_when_waiting_did_not_work() {
        let fake = Fake::new();
        assert_eq!(paste(&fake).unwrap(), Pasted::Sent);
        assert_eq!(fake.log(), ["activate", "type"]);
    }

    #[test]
    fn refusal_gives_not_in_front_and_no_keystroke() {
        let mut fake = Fake::new();
        fake.activation_works = false;
        let result = paste(&fake).unwrap();
        assert_eq!(result, Pasted::OnlyCopied(Blocked::NotInFront));
        assert_eq!(fake.log(), ["activate"]);
        assert!(fake.slept.get() <= Duration::from_millis(350));
    }

    #[test]
    fn closed_target_gives_no_target_without_waiting() {
        let mut fake = Fake::new();
        fake.running = false;
        let result = paste(&fake).unwrap();
        assert_eq!(result, Pasted::OnlyCopied(Blocked::NoTarget));
        assert!(fake.log().is_empty());
        assert_eq!(fake.slept.get(), Duration::ZERO);
    }

    #[test]
    fn nothing_remembered_gives_no_target() {
        let fake = Fake::new();
        let result = paste_into(&fake, None, &[Keystroke::PASTE]).unwrap();
        assert_eq!(result, Pasted::OnlyCopied(Blocked::NoTarget));
        assert!(fake.log().is_empty());
    }

    #[test]
    fn without_trust_nothing_is_activated_or_typed() {
        let mut fake = Fake::new();
        fake.trusted = false;
        let result = paste(&fake).unwrap();
        assert_eq!(result, Pasted::OnlyCopied(Blocked::NeedsPermission));
        assert!(fake.log().is_empty());
    }

    #[test]
    fn a_copy_is_reported_once_it_has_content() {
        let mut fake = Fake::new();
        fake.front.set(Some(TARGET_PID));
        fake.fills_after = Some(Duration::from_millis(100));
        assert_eq!(copy(&fake), Copied::Changed);
        assert_eq!(fake.log(), ["type"]);
        assert_eq!(fake.slept.get(), SETTLE + Duration::from_millis(100) + POLL);
    }

    #[test]
    fn a_copy_without_content_is_reported_as_nothing() {
        for clears in [false, true] {
            let mut fake = Fake::new();
            fake.front.set(Some(TARGET_PID));
            fake.clears = clears;
            fake.fills_after = None;
            assert_eq!(copy(&fake), Copied::Nothing);
            assert_eq!(fake.slept.get(), SETTLE + Duration::from_secs(1));
        }
    }

    #[test]
    fn the_real_clipboard_is_empty_until_it_has_types() {
        let before = clipboard::change_count();
        NSPasteboard::generalPasteboard().clearContents();
        assert_ne!(clipboard::change_count(), before);
        assert!(clipboard::is_empty());
        let text = hoardling_core::Format {
            name: "text/plain".into(),
            data: b"hi".to_vec(),
        };
        clipboard::write(&[text]).unwrap();
        assert!(!clipboard::is_empty());
    }

    #[test]
    fn a_blocked_copy_types_nothing() {
        let mut fake = Fake::new();
        fake.activation_works = false;
        assert_eq!(copy(&fake), Copied::NotSent(Blocked::NotInFront));
        fake.trusted = false;
        assert_eq!(copy(&fake), Copied::NotSent(Blocked::NeedsPermission));
        assert!(fake.typed.borrow().is_empty());
    }

    #[test]
    fn copies_only_from_the_app_in_front() {
        let copy = |fake: &Fake, text: &str| copy_in_front(fake, &remembered(), &keys(&[text]));
        let mut fake = Fake::new();
        let not_sent = Copied::NotSent(Blocked::NotInFront);
        assert_eq!(copy(&fake, "Cmd+C"), not_sent);
        fake.front.set(Some(TARGET_PID));
        // Macs have no such key.
        assert_eq!(copy(&fake, "F21"), not_sent);
        fake.types = false;
        assert_eq!(copy(&fake, "Cmd+C"), not_sent);
        assert!(fake.log().is_empty());
        fake.types = true;
        assert_eq!(copy(&fake, "Cmd+C"), Copied::Changed);
        assert_eq!(fake.log(), ["type"]);
        fake.running = false;
        assert_eq!(copy(&fake, "Cmd+C"), Copied::NotSent(Blocked::NoTarget));
    }

    #[test]
    fn chords_carry_the_modifiers_down_at_each_step() {
        let command = CGEventFlags::MaskCommand;
        let shift = CGEventFlags::MaskShift;
        let none = CGEventFlags::empty();
        assert_eq!(
            chord_steps(&keys(&["Shift+Cmd+V", "Insert"]), None).unwrap(),
            [
                step(0x38, false, shift),
                step(0x37, false, shift | command),
                step(9, false, shift | command),
                step(9, true, shift | command),
                step(0x37, true, shift),
                step(0x38, true, none),
                step(0x72, false, none),
                step(0x72, true, none),
            ]
        );
    }

    #[test]
    fn an_unusable_keystroke_is_an_error_before_anything_happens() {
        let fake = Fake::new();
        for texts in [&["Cmd+V", "F21"][..], &["Cmd+?"], &[]] {
            let result = paste_into(&fake, Some(&remembered()), &keys(texts));
            assert!(matches!(result, Err(Error::Keys(_))));
        }
        assert!(fake.log().is_empty());
    }

    #[test]
    fn held_keys_are_released_without_being_pressed_again() {
        let chords = chord_steps(&[Keystroke::PASTE], None).unwrap();
        let none = CGEventFlags::empty();
        // Right Shift, V and an unrelated key are down.
        let released = releases(&chords, |code| [0x3C, 9, 0x24].contains(&code));
        assert_eq!(released, [step(0x3C, true, none), step(9, true, none)]);
        assert!(releases(&chords, |_| false).is_empty());
    }

    #[test]
    fn only_a_composing_input_method_is_refused() {
        assert!(composes(false, false));
        // A Russian layout, and the letters mode of a Japanese input method.
        assert!(!composes(true, false) && !composes(false, true));
    }

    #[test]
    fn letters_follow_the_layout() {
        let mut dvorak: Layout = [None; 0x33];
        dvorak[47] = Some('v');
        assert_eq!(key_typing('v', Some(&dvorak)), Some(47));
        // Not on this layout, so the US place is the best guess for a digit
        // and there is none for punctuation.
        assert_eq!(key_typing('1', Some(&dvorak)), Some(18));
        assert_eq!(key_typing(';', Some(&dvorak)), None);
        assert_eq!(sign_at('.', &dvorak), Some('v'));
        assert_eq!(sign_at('v', &dvorak), None);
    }

    #[test]
    fn without_a_layout_keys_are_those_of_a_us_keyboard() {
        assert_eq!(US_KEYS.chars().count(), 0x33);
        for (c, code) in [
            ('a', 0),
            ('v', 9),
            ('b', 11),
            ('0', 29),
            (';', 41),
            ('.', 47),
            ('`', 50),
        ] {
            assert_eq!(key_typing(c, None), Some(code), "{c}");
        }
        assert_eq!(key_typing('?', None), None);
    }

    #[test]
    fn remembered_target_is_never_us() {
        remember_target();
        assert_ne!(target().map(|t| t.pid), Some(own_pid()));
    }

    #[test]
    fn an_app_that_is_not_there_forgets_the_target() {
        let mut fake = Fake::new();
        fake.front.set(Some(TARGET_PID));
        assert!(remember(&fake, 1));
        assert_eq!(target(), Some(remembered()));
        assert_eq!(target().unwrap().window, Some(window(WINDOW)));
        assert_eq!(fake.log(), ["window"]);
        // Without the permission nobody is asked.
        fake.trusted = false;
        assert!(remember(&fake, 1));
        assert_eq!(target().unwrap().window, None);
        assert_eq!(fake.log(), ["window"]);
        // Our own app in front keeps it.
        fake.front.set(Some(1));
        assert!(remember(&fake, 1));
        assert_eq!(target(), Some(remembered()));
        fake.front = Cell::new(None);
        assert!(!remember(&fake, 1));
        assert_eq!(target(), None);
        assert!(!remember(&fake, 1) && target().is_none());
    }

    #[test]
    fn an_id_that_was_used_again_is_no_target() {
        let fake = Fake::new();
        let earlier = Target {
            started: Some((6, 0)),
            ..remembered()
        };
        let result = paste_into(&fake, Some(&earlier), &[Keystroke::PASTE]).unwrap();
        assert_eq!(result, Pasted::OnlyCopied(Blocked::NoTarget));
        assert!(fake.log().is_empty());
    }

    #[test]
    fn real_paste_with_nothing_remembered_types_nothing() {
        let result = paste_into(&System, None, &[Keystroke::PASTE]).unwrap();
        assert_ne!(result, Pasted::Sent);
    }

    #[test]
    fn a_process_has_a_start_time_of_its_own() {
        fn can_be_sent<T: Send + Sync + Clone>() {}
        can_be_sent::<Target>();

        let ours = process_start(own_pid()).expect("our own start");
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id() as Pid;
        let theirs = process_start(pid).expect("the start of a child");
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(theirs > ours);
        assert_eq!(process_start(pid), None);
    }

    #[test]
    fn the_target_is_named_by_its_name_and_bundle() {
        *lock_target() = None;
        assert!(target_app().is_none());
        let apps = NSWorkspace::sharedWorkspace().runningApplications();
        let app = apps
            .iter()
            .find(|app| app.bundleIdentifier().is_some())
            .expect("the desktop session runs some app");
        let pid = app.processIdentifier();
        let target = Target {
            pid,
            started: process_start(pid),
            window: None,
        };
        *lock_target() = Some(target.clone());
        let named = target_app().unwrap();
        *lock_target() = None;
        assert_eq!(named.path, app.bundleIdentifier().map(|id| id.to_string()));
        assert_eq!(
            named.program,
            app.localizedName().map(|name| name.to_string())
        );
        assert!(app_of(&target) == Some(named));
        // The id has gone to another process.
        let started = Some((6, 0));
        assert!(app_of(&Target { started, ..target }).is_none());
    }
}
