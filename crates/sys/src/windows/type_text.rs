use super::paste::{
    Step, Target, held_keys, in_front, is_down, key_input, layout_of, send_all, with_releases,
};
use crate::type_text::{Keys, Piece, Typed, drive, input_method_composes, only_one};
use crate::{Blocked, Error};
use std::time::Duration;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MapVirtualKeyExW, SendInput, ToUnicodeEx,
    VIRTUAL_KEY, VK_CAPITAL, VK_CONTROL, VK_ESCAPE, VK_LCONTROL, VK_LSHIFT, VK_MENU, VK_RETURN,
    VK_RMENU, VK_SHIFT, VK_SPACE, VK_TAB, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetForegroundWindow, GetGUIThreadInfo, SMTO_ABORTIFHUNG, SendMessageTimeoutW,
    WM_IME_CONTROL,
};

// The modifiers in the high byte of what `VkKeyScanExW` returns. Ctrl with Alt
// is how AltGr is reported.
const SHIFT: u8 = 1;
const ALT_GR: u8 = 2 | 4;

// Without this `ToUnicodeEx` would disturb a dead key the person has begun.
const LEAVE_STATE: u32 = 4;

// Questions for an input method window, and the answers' bits: native script
// and full width. With either, letter keys are composed and not typed.
const IMC_GETCONVERSIONMODE: usize = 1;
const IMC_GETOPENSTATUS: usize = 5;
const COMPOSING_MODES: usize = 1 | 8;
// A busy program can take a while, and giving up leaves half of the text there.
const ANSWER_MS: u32 = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stroke {
    Key(VIRTUAL_KEY),
    /// A UTF-16 unit, sent as itself and not as any key.
    Unit(u16),
}

// For the paste module's cleanup after a partial send.
impl From<VIRTUAL_KEY> for Stroke {
    fn from(key: VIRTUAL_KEY) -> Stroke {
        Stroke::Key(key)
    }
}

impl From<Stroke> for Option<VIRTUAL_KEY> {
    fn from(stroke: Stroke) -> Option<VIRTUAL_KEY> {
        match stroke {
            Stroke::Key(key) => Some(key),
            Stroke::Unit(_) => None,
        }
    }
}

/// Types into `target` if it is in front, and never brings it there. It blocks
/// until the end, so call it from a worker thread. An error before the first key
/// means nothing was typed.
///
/// Typing is refused while an input method composes. Some cannot be asked, and
/// may rewrite the text: tools that work through a keyboard hook, such as UniKey,
/// EVKey and OpenKey, and input methods that exist only in the Text Services
/// Framework.
pub fn type_text(
    target: &Target,
    text: &str,
    delay: Duration,
    stop: &mut dyn FnMut() -> bool,
) -> Result<Typed, Error> {
    let _alone = only_one()?;
    // SAFETY: plain query.
    type_into(target, unsafe { GetCurrentProcessId() }, text, delay, stop)
}

fn type_into(
    target: &Target,
    own_pid: u32,
    text: &str,
    delay: Duration,
    stop: &mut dyn FnMut() -> bool,
) -> Result<Typed, Error> {
    in_front(target, own_pid).map_err(Error::Blocked)?;
    // All of the text is for this one window, so a dialog in front of it will not do.
    // SAFETY: plain query.
    if unsafe { GetForegroundWindow() } != target.handle() {
        return Err(Error::Blocked(Blocked::NotInFront));
    }
    // Forgets an Escape pressed before now.
    escape_pressed();
    // Without a focused control there is nothing to hold the rest of the text to.
    let focus = focused().ok_or(Error::Blocked(Blocked::NoTarget))?;
    let mut keyboard = Keyboard {
        target,
        focus: Some(focus),
    };
    drive(text, delay, stop, &mut keyboard)
}

// The control that takes the keys, in whichever program is in front.
fn focused() -> Option<HWND> {
    let mut info = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` outlives the call and states its size.
    unsafe { GetGUIThreadInfo(0, &mut info) }.ok()?;
    (!info.hwndFocus.is_invalid()).then_some(info.hwndFocus)
}

fn refuse_composing(focus: HWND) -> Result<(), Error> {
    // SAFETY: plain query.
    let ime = unsafe { ImmGetDefaultIMEWnd(focus) };
    if ime.is_invalid() {
        return Ok(());
    }
    let ask = |question| {
        let mut answer = 0;
        // SAFETY: the message carries no pointers, and `answer` outlives the call.
        let sent = unsafe {
            SendMessageTimeoutW(
                ime,
                WM_IME_CONTROL,
                WPARAM(question),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                ANSWER_MS,
                Some(&mut answer),
            )
        };
        if sent.0 == 0 {
            return Err(Error::Os("the other program did not answer".into()));
        }
        Ok(answer)
    };
    if composes(ask(IMC_GETOPENSTATUS)?, ask(IMC_GETCONVERSIONMODE)?) {
        return Err(input_method_composes());
    }
    Ok(())
}

// Chinese input methods stay open while they type plain letters.
fn composes(open: usize, mode: usize) -> bool {
    open != 0 && mode & COMPOSING_MODES != 0
}

struct Keyboard<'a> {
    target: &'a Target,
    /// `None` after Enter or Tab, until the next key shows where they led.
    focus: Option<HWND>,
}

impl Keys for Keyboard<'_> {
    fn may_go_on(&mut self) -> bool {
        // SAFETY: plain query.
        let front = unsafe { GetForegroundWindow() };
        !escape_pressed()
            && focused().is_some_and(|now| self.focus.is_none_or(|then| now == then))
            && front == self.target.handle()
            && Target::capture(front).as_ref() == Some(self.target)
    }

    fn ready(&mut self) -> Result<(), Error> {
        // With nothing focused `may_go_on` ends the run.
        if let Some(focus) = focused() {
            refuse_composing(focus)?;
            self.focus = Some(focus);
        }
        Ok(())
    }

    fn holding(&mut self) -> bool {
        // From Backspace up, past the mouse buttons. Modifiers are let go of
        // with each key instead.
        (8..=0xFE)
            .map(VIRTUAL_KEY)
            .any(|key| !matches!(key.0, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5) && is_down(key))
    }

    fn press(&mut self, piece: Piece) -> Result<(), Error> {
        self.focus = match piece {
            Piece::Enter | Piece::Tab => None,
            Piece::Char(_) => self.focus.or_else(focused),
        };
        let layout = layout_of(self.target.thread);
        let chord = strokes(piece, layout, caps_lock());
        // The modifiers are let go in the same call as the key, so that nothing
        // the person presses can come between.
        let keys: Vec<Step> = chord
            .iter()
            .filter_map(|&(stroke, up)| Option::from(stroke).map(|key| (key, up)))
            .collect();
        let held = held_keys(&keys);
        let mut steps: Vec<(Stroke, bool)> = with_releases(&held, &[])
            .into_iter()
            .map(|(key, up)| (Stroke::Key(key), up))
            .collect();
        steps.extend(chord);
        // The message of a partial send counts events, which would tell the
        // length of a password.
        send_all(&steps, |steps| send(steps, layout))
            .map_err(|_| Error::Os("the system did not accept the typed keys".into()))
    }
}

// A tap between two calls shows in the lowest bit.
fn escape_pressed() -> bool {
    // SAFETY: plain query.
    unsafe { GetAsyncKeyState(VK_ESCAPE.0.into()) != 0 }
}

fn caps_lock() -> bool {
    // A thread that reads no messages can hold on to an old state, and a new
    // thread starts with the current one.
    // SAFETY: plain query.
    let read = || unsafe { GetKeyState(VK_CAPITAL.0.into()) & 1 != 0 };
    std::thread::scope(|scope| scope.spawn(read).join().unwrap_or(false))
}

fn strokes(piece: Piece, layout: HKL, caps: bool) -> Vec<(Stroke, bool)> {
    let tap = |key| [(Stroke::Key(key), false), (Stroke::Key(key), true)];
    let c = match piece {
        Piece::Enter => return tap(VK_RETURN).into(),
        Piece::Tab => return tap(VK_TAB).into(),
        Piece::Char(c) => c,
    };
    let mut units = [0u16; 2];
    let units = c.encode_utf16(&mut units);
    if let &mut [unit] = units
        && let Some((key, modifiers, dead)) = key_for(unit, layout, caps)
    {
        let mut held = Vec::new();
        if modifiers & SHIFT != 0 {
            held.push(VK_LSHIFT);
        }
        if modifiers & ALT_GR != 0 {
            held.extend([VK_LCONTROL, VK_RMENU]);
        }
        let mut steps: Vec<_> = held.iter().map(|&m| (Stroke::Key(m), false)).collect();
        steps.extend(tap(key));
        steps.extend(held.iter().rev().map(|&m| (Stroke::Key(m), true)));
        // A dead key followed by Space types its own mark.
        if dead {
            steps.extend(tap(VK_SPACE));
        }
        return steps;
    }
    units
        .iter()
        .flat_map(|&unit| [(Stroke::Unit(unit), false), (Stroke::Unit(unit), true)])
        .collect()
}

/// The key and modifiers that type `unit` on this layout, and whether it is a
/// dead key there.
fn key_for(unit: u16, layout: HKL, caps: bool) -> Option<(VIRTUAL_KEY, u8, bool)> {
    // SAFETY: plain query.
    let found = unsafe { VkKeyScanExW(unit, layout) };
    let [key, modifiers] = found.to_le_bytes();
    // Other bits are for keys of some East Asian layouts, and Ctrl or Alt alone
    // would be a shortcut.
    if found == -1 || !matches!(modifiers & !SHIFT, 0 | ALT_GR) {
        return None;
    }
    let key = VIRTUAL_KEY(key.into());
    // Caps Lock can turn the answer round, so both Shift states are tried.
    [modifiers, modifiers ^ SHIFT]
        .into_iter()
        .find_map(|modifiers| {
            let mut state = [0u8; 256];
            let mut hold = |key: VIRTUAL_KEY| state[usize::from(key.0)] = 0x80;
            if modifiers & SHIFT != 0 {
                hold(VK_SHIFT);
                hold(VK_LSHIFT);
            }
            if modifiers & ALT_GR != 0 {
                for key in [VK_CONTROL, VK_LCONTROL, VK_MENU, VK_RMENU] {
                    hold(key);
                }
            }
            state[usize::from(VK_CAPITAL.0)] = u8::from(caps);
            let mut text = [0u16; 8];
            // SAFETY: the buffers are valid for the call.
            let length = unsafe {
                let scan = MapVirtualKeyExW(key.0.into(), MAPVK_VK_TO_VSC, Some(layout));
                ToUnicodeEx(
                    key.0.into(),
                    scan,
                    &state,
                    &mut text,
                    LEAVE_STATE,
                    Some(layout),
                )
            };
            (matches!(length, 1 | -1) && text[0] == unit).then_some((key, modifiers, length == -1))
        })
}

fn input((stroke, up): (Stroke, bool), layout: HKL) -> INPUT {
    match stroke {
        Stroke::Key(key) => key_input(key, up, layout),
        Stroke::Unit(unit) => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: if up {
                        KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                    } else {
                        KEYEVENTF_UNICODE
                    },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    }
}

fn send(steps: &[(Stroke, bool)], layout: HKL) -> usize {
    let inputs: Vec<INPUT> = steps.iter().map(|&step| input(step, layout)).collect();
    // SAFETY: the slice and struct size describe valid INPUT records.
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) as usize }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::paste::{reach, send_input};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Instant;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        ActivateKeyboardLayout, EnableWindow, GetKeyboardLayout, KLF_NOTELLSHELL,
        LoadKeyboardLayoutW, SetFocus, VK_2, VK_LWIN, VK_OEM_5, VK_Q, VK_RSHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, ES_AUTOVSCROLL, ES_MULTILINE,
        ES_WANTRETURN, GetWindowTextW, IsDialogMessageW, MSG, PM_REMOVE, PeekMessageW,
        TranslateMessage, WINDOW_STYLE, WS_BORDER, WS_CHILD, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW,
        WS_TABSTOP, WS_VISIBLE,
    };
    use windows::core::{PCWSTR, w};

    fn hold(steps: &[Step]) {
        // SAFETY: plain query.
        send_input(steps, unsafe { GetKeyboardLayout(0) });
    }

    const US: PCWSTR = w!("00000409");
    const GERMAN: PCWSTR = w!("00000407");
    const US_INTERNATIONAL: PCWSTR = w!("00020409");

    const MIXED: &str = "Abc XYZ 123 !@#$%^&*() ^~`'\" {[]}\\|<> \u{e4}\u{df}\u{e9} \u{b2}\u{20ac} \
                         \u{416}\u{6f22} \u{1f600}\ttab\r\nline two\nend\u{b4}";

    // Loads the layout on this thread, which owns the edit windows, and puts the
    // old one back.
    struct Layout {
        ours: HKL,
        before: HKL,
    }

    impl Layout {
        fn load(name: PCWSTR) -> Layout {
            // SAFETY: the name is static and the handle stays loaded.
            unsafe {
                let before = GetKeyboardLayout(0);
                let ours = LoadKeyboardLayoutW(name, KLF_NOTELLSHELL).expect("layout");
                ActivateKeyboardLayout(ours, Default::default()).expect("layout");
                Layout { ours, before }
            }
        }
    }

    impl Drop for Layout {
        fn drop(&mut self) {
            // SAFETY: the handle came from the system.
            unsafe {
                let _ = ActivateKeyboardLayout(self.before, Default::default());
            }
        }
    }

    struct Edit(HWND);

    impl Edit {
        fn open() -> Edit {
            let style = WS_OVERLAPPEDWINDOW
                | WS_VISIBLE
                | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32);
            let edit = Edit(Edit::window(w!("EDIT"), style, None, 100));
            edit.bring_forward();
            pump();
            edit
        }

        fn bring_forward(&self) {
            reach(&Target::capture(self.0).expect("window"), 0).expect("in front");
        }

        fn window(class: PCWSTR, style: WINDOW_STYLE, parent: Option<HWND>, top: i32) -> HWND {
            let topmost = if parent.is_none() {
                WS_EX_TOPMOST
            } else {
                Default::default()
            };
            let (width, height) = if parent.is_none() {
                (600, 300)
            } else {
                (400, 40)
            };
            // SAFETY: the class names are the system's own.
            unsafe {
                CreateWindowExW(
                    topmost, class, None, style, 100, top, width, height, parent, None, None, None,
                )
                .expect("window")
            }
        }

        fn text(&self) -> String {
            window_text(self.0)
        }
    }

    fn window_text(hwnd: HWND) -> String {
        let mut buffer = [0u16; 4096];
        // SAFETY: the buffer is valid for the call.
        let length = unsafe { GetWindowTextW(hwnd, &mut buffer) };
        String::from_utf16_lossy(&buffer[..length as usize])
    }

    // As `pump`, with Tab moving between the fields as it does in a dialog.
    fn pump_dialog(form: HWND) {
        let mut msg = MSG::default();
        // SAFETY: standard message pump on the creating thread.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if !IsDialogMessageW(form, &msg).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }

    impl Drop for Edit {
        fn drop(&mut self) {
            // SAFETY: the window belongs to this thread.
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    fn pump() {
        let mut msg = MSG::default();
        // SAFETY: standard message pump on the creating thread.
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    // Types on another thread while this one reads the keys, as another app
    // would. `meanwhile` runs once, as soon as five characters have arrived.
    fn type_and_watch(
        edit: &Edit,
        text: &str,
        delay: u64,
        meanwhile: impl FnOnce(&Arc<AtomicBool>),
    ) -> Typed {
        let target = Target::capture(edit.0).expect("edit target");
        let stop = Arc::new(AtomicBool::new(false));
        let typing = {
            let (text, stop) = (text.to_owned(), stop.clone());
            let delay = Duration::from_millis(delay);
            std::thread::spawn(move || {
                let mut stop = || stop.load(Ordering::Relaxed);
                type_into(&target, 0, &text, delay, &mut stop)
            })
        };
        let mut meanwhile = Some(meanwhile);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !typing.is_finished() && Instant::now() < deadline {
            pump();
            if edit.text().len() >= 5
                && let Some(meanwhile) = meanwhile.take()
            {
                meanwhile(&stop);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let typed = typing.join().expect("typing thread").expect("typing");
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            pump();
            std::thread::sleep(Duration::from_millis(5));
        }
        typed
    }

    // What a multiline edit control holds after `text` was typed into it.
    fn in_edit(text: &str) -> String {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    }

    #[test]
    fn types_mixed_text() {
        for name in [US, GERMAN, US_INTERNATIONAL] {
            let _layout = Layout::load(name);
            let edit = Edit::open();
            let result = type_and_watch(&edit, MIXED, 0, |_| {});
            assert_eq!(result.typed, MIXED.chars().count());
            assert!(result.finished);
            // SAFETY: the names are static.
            assert_eq!(edit.text(), in_edit(MIXED), "{}", unsafe { name.display() });
        }
    }

    #[test]
    fn a_dialog_in_front_of_the_window_is_not_typed_into() {
        let edit = Edit::open();
        let target = Target::capture(edit.0).expect("edit target");
        let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
        let dialog = Edit(Edit::window(w!("EDIT"), style, Some(edit.0), 200));
        dialog.bring_forward();
        // SAFETY: we own the window.
        let _ = unsafe { EnableWindow(edit.0, false) };
        assert!(type_into(&target, 0, "abc", Duration::ZERO, &mut || false).is_err());
        pump();
        assert_eq!([edit.text(), dialog.text()], ["", ""]);
    }

    #[test]
    fn caps_lock_does_not_change_the_text() {
        let _layout = Layout::load(US);
        let edit = Edit::open();
        let target = Target::capture(edit.0).expect("edit target");
        let (go, wait) = std::sync::mpsc::channel::<()>();
        // One thread for both runs, as the app's worker is.
        let typing = std::thread::spawn(move || {
            for () in wait {
                type_into(&target, 0, "aBc 12!", Duration::ZERO, &mut || false).expect("typing");
            }
        });
        let tap = [(VK_CAPITAL, false), (VK_CAPITAL, true)];
        let settle = |length| {
            let until = Instant::now() + Duration::from_secs(5);
            while edit.text().len() < length && Instant::now() < until {
                pump();
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        go.send(()).expect("typing thread");
        settle(7);
        hold(&tap);
        pump();
        go.send(()).expect("typing thread");
        settle(14);
        hold(&tap);
        drop(go);
        typing.join().expect("typing thread");
        assert_eq!(edit.text(), "aBc 12!aBc 12!");
    }

    #[test]
    fn held_shift_does_not_change_the_text() {
        let _layout = Layout::load(US);
        let edit = Edit::open();
        hold(&[(VK_RSHIFT, false), (VK_LWIN, false)]);
        let result = type_and_watch(&edit, "abc 123 abc", 2, |_| {
            hold(&[(VK_RSHIFT, false)]);
        });
        let held = [VK_RSHIFT, VK_LWIN].map(is_down);
        hold(&[(VK_RSHIFT, true), (VK_LWIN, true)]);
        assert!(result.finished);
        assert_eq!(edit.text(), "abc 123 abc");
        assert_eq!(held, [false, false]);
    }

    #[test]
    fn no_key_stays_down() {
        let _layout = Layout::load(GERMAN);
        let edit = Edit::open();
        let result = type_and_watch(&edit, "A@\u{20ac}^\n\t\u{1f600}", 0, |_| {});
        assert!(result.finished);
        let keys = [
            VK_LSHIFT,
            VK_LCONTROL,
            VK_RMENU,
            VK_Q,
            VK_RETURN,
            VK_TAB,
            VK_SPACE,
        ];
        let stuck: Vec<_> = keys.into_iter().filter(|key| is_down(*key)).collect();
        assert!(stuck.is_empty(), "{stuck:?}");
    }

    #[test]
    fn stops_when_the_target_changes() {
        let _layout = Layout::load(US);
        let edit = Edit::open();
        let text = "abcdefghij".repeat(20);
        let mut other = None;
        let result = type_and_watch(&edit, &text, 20, |_| other = Some(Edit::open()));
        assert!(!result.finished);
        assert!(result.typed < 50, "{result:?}");
        assert_eq!(other.expect("second window").text(), "");
        assert!(text.starts_with(&edit.text()));
    }

    #[test]
    fn stop_flag_ends_it() {
        let _layout = Layout::load(US);
        let edit = Edit::open();
        let text = "abcdefghij".repeat(20);
        let result = type_and_watch(&edit, &text, 20, |stop| stop.store(true, Ordering::Relaxed));
        assert!(!result.finished);
        assert!(result.typed < 50, "{result:?}");
        assert_eq!(edit.text(), text[..result.typed]);
    }

    #[test]
    fn a_tap_on_escape_ends_it_during_a_long_pause() {
        let _layout = Layout::load(US);
        let edit = Edit::open();
        let result = type_and_watch(&edit, "abcdefghij", 300, |_| {
            hold(&[(VK_ESCAPE, false), (VK_ESCAPE, true)]);
        });
        assert!(!result.finished);
        assert!(result.typed < 10, "{result:?}");
    }

    // Two fields in one window, as a sign-in form has.
    fn two_fields() -> (Edit, HWND, HWND) {
        let form = Edit::window(w!("STATIC"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, None, 100);
        let field = |top| {
            let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER;
            Edit::window(w!("EDIT"), style, Some(form), top)
        };
        let (first, second) = (field(10), field(100));
        let form = Edit(form);
        form.bring_forward();
        // SAFETY: the window belongs to this thread.
        unsafe {
            let _ = SetFocus(Some(first));
        }
        pump();
        (form, first, second)
    }

    fn type_into_form(text: &str, meanwhile: impl FnOnce(HWND)) -> (Typed, String, String) {
        let (form, first, second) = two_fields();
        let target = Target::capture(form.0).expect("form target");
        let text = text.to_owned();
        let typing = std::thread::spawn(move || {
            type_into(&target, 0, &text, Duration::from_millis(20), &mut || false)
        });
        let mut meanwhile = Some(meanwhile);
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut after = None;
        while Instant::now() < deadline && after.is_none_or(|end| Instant::now() < end) {
            pump_dialog(form.0);
            if window_text(first).len() >= 5
                && let Some(meanwhile) = meanwhile.take()
            {
                meanwhile(second);
            }
            if typing.is_finished() && after.is_none() {
                after = Some(Instant::now() + Duration::from_millis(300));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        let typed = typing.join().expect("typing thread").expect("typing");
        (typed, window_text(first), window_text(second))
    }

    #[test]
    fn a_tab_in_the_text_moves_to_the_next_field() {
        let _layout = Layout::load(US);
        let (result, first, second) = type_into_form("user\tsecret", |_| {});
        assert!(result.finished);
        assert_eq!((first.as_str(), second.as_str()), ("user", "secret"));
    }

    #[test]
    fn stops_when_another_field_takes_the_focus() {
        let _layout = Layout::load(US);
        let text = "abcdefghij".repeat(20);
        let (result, _, second) = type_into_form(&text, |second| {
            // SAFETY: the window belongs to this thread.
            unsafe {
                let _ = SetFocus(Some(second));
            }
        });
        assert!(!result.finished);
        assert_eq!(second, "");
    }

    #[test]
    fn a_target_that_does_not_answer_is_refused() {
        let edit = Edit::open();
        let target = Target::capture(edit.0).expect("edit target");
        // Nothing reads this thread's messages while the other one asks.
        let typing =
            std::thread::spawn(move || type_into(&target, 0, "a", Duration::ZERO, &mut || false));
        std::thread::sleep(Duration::from_secs(1));
        let error = typing.join().expect("typing thread").unwrap_err();
        assert!(error.to_string().contains("did not answer"), "{error}");
    }

    #[test]
    fn only_a_composing_input_method_is_refused() {
        // Japanese hiragana and full-width letters, Chinese in Chinese mode.
        assert!(composes(1, 9) && composes(1, 8) && composes(1, 1));
        // Chinese in English mode, and a closed input method.
        assert!(!composes(1, 0) && !composes(0, 9));
    }

    #[test]
    fn a_closed_target_is_refused() {
        let edit = Edit::open();
        let target = Target::capture(edit.0).expect("edit target");
        drop(edit);
        assert!(type_into(&target, 0, "a", Duration::ZERO, &mut || false).is_err());
    }

    #[test]
    fn a_window_behind_another_stays_there_and_gets_nothing() {
        let _layout = Layout::load(US);
        let edit = Edit::open();
        let target = Target::capture(edit.0).expect("edit target");
        let other = Edit::open();
        let result = type_into(&target, 0, "a", Duration::ZERO, &mut || false);
        // SAFETY: plain query.
        let front = unsafe { GetForegroundWindow() };
        pump();
        let error = result.unwrap_err();
        assert!(error.to_string().contains("not in front"), "{error}");
        assert_eq!(front, other.0);
        assert_eq!((edit.text(), other.text()), Default::default());
    }

    #[test]
    fn keys_of_the_layout_are_real_presses() {
        let german = Layout::load(GERMAN);
        let strokes = |c| strokes(Piece::Char(c), german.ours, false);
        let down = |key| (Stroke::Key(key), false);
        let up = |key| (Stroke::Key(key), true);
        assert_eq!(
            strokes('@'),
            [
                down(VK_LCONTROL),
                down(VK_RMENU),
                down(VK_Q),
                up(VK_Q),
                up(VK_RMENU),
                up(VK_LCONTROL)
            ]
        );
        // A dead key on this layout.
        assert_eq!(
            strokes('^'),
            [down(VK_OEM_5), up(VK_OEM_5), down(VK_SPACE), up(VK_SPACE)]
        );
        assert_eq!(strokes('2'), [down(VK_2), up(VK_2)]);
        // Z and Y trade places on a German keyboard, scan codes and all, also
        // when the thread that types has another layout.
        let _us = Layout::load(US);
        for (c, scan) in [('z', 0x15), ('y', 0x2c)] {
            let sent = input(strokes(c)[0], german.ours);
            // SAFETY: a keyboard event was made.
            assert_eq!(unsafe { sent.Anonymous.ki.wScan }, scan, "{c}");
        }
        assert_eq!(
            strokes('\u{1f600}'),
            [0xd83d, 0xde00]
                .map(|unit| [(Stroke::Unit(unit), false), (Stroke::Unit(unit), true)])
                .concat()
        );
    }
}
