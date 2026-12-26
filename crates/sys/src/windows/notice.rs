use crate::Error;
use crate::notice::{QUIET_FOR, SHOWN_FOR, layout};
use crate::windows::contrast::high_contrast;
use std::cell::Cell;
use std::ffi::c_void;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, COLOR_WINDOW, COLOR_WINDOWFRAME, COLOR_WINDOWTEXT, CreateFontIndirectW,
    CreateSolidBrush, DRAW_TEXT_FORMAT, DT_CALCRECT, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FillRect, FrameRect, GetDC, GetMonitorInfoW,
    GetSysColor, HDC, HFONT, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromRect, MonitorFromWindow, PAINTSTRUCT,
    ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT, UpdateWindow,
};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SystemParametersInfoForDpi};
use windows::Win32::UI::WindowsAndMessaging::{
    CHILDID_SELF, CreateWindowExW, DefWindowProcW, DestroyWindow, EVENT_SYSTEM_ALERT,
    GetClientRect, GetForegroundWindow, GetWindowTextW, HWND_TOPMOST, KillTimer, LWA_ALPHA, MB_OK,
    NONCLIENTMETRICSW, OBJID_ALERT, RegisterClassW, SPI_GETNONCLIENTMETRICS, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetLayeredWindowAttributes, SetTimer, SetWindowPos,
    SetWindowTextW, WM_NCDESTROY, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{HSTRING, PCWSTR, w};

const CLASS: PCWSTR = w!("HoardlingNotice");
const LINE: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_SINGLELINE.0 | DT_NOPREFIX.0);

/// The numbers of the two timers.
const OVER: usize = 1;
const PAUSED: usize = 2;

thread_local! {
    static SHOWN: Cell<Option<HWND>> = const { Cell::new(None) };
}

/// A notice that is still on the screen gets the new text and two more seconds.
/// A screen reader hears the first text, and the last one once the texts pause.
/// Call it on the main thread, whose message loop takes the notice away again.
pub fn show(text: &str) -> Result<(), Error> {
    let failed = |e| Error::Os(format!("cannot show a notice: {e}"));
    let area = work_area();
    let title = HSTRING::from(text);
    let shown = SHOWN.get();
    let window = match shown {
        Some(window) => window,
        None => create(&title, area).map_err(failed)?,
    };
    // SAFETY: the window is ours and the string outlives the call.
    let filled = unsafe {
        SetWindowTextW(window, &title).and_then(|()| {
            place(window, area)?;
            let _ = InvalidateRect(Some(window), None, false);
            let _ = UpdateWindow(window);
            // The same number again starts the time anew.
            if SetTimer(Some(window), OVER, SHOWN_FOR.as_millis() as u32, None) == 0 {
                return Err(windows::core::Error::from_thread());
            }
            Ok(())
        })
    };
    if let Err(error) = filled {
        hide();
        return Err(failed(error));
    }
    if shown.is_none() {
        alert(window);
    } else {
        // SAFETY: the window is ours. Without this timer only the sound of the
        // new text is missing.
        unsafe { SetTimer(Some(window), PAUSED, QUIET_FOR.as_millis() as u32, None) };
    }
    Ok(())
}

fn alert(window: HWND) {
    // SAFETY: the window is ours.
    unsafe {
        NotifyWinEvent(
            EVENT_SYSTEM_ALERT,
            window,
            OBJID_ALERT.0,
            CHILDID_SELF as i32,
        );
    }
}

fn create(title: &HSTRING, area: RECT) -> windows::core::Result<HWND> {
    // SAFETY: the strings outlive the calls, and `hide` or the timer destroys
    // the window.
    let window = unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None)?.0);
        // Fails from the second time on, when the class is already there.
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        });
        // The title is the text, so that a screen reader can read it. Layered
        // and transparent together let clicks through to what is below.
        CreateWindowExW(
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            CLASS,
            title,
            WS_POPUP,
            area.left,
            area.top,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )?
    };
    SHOWN.set(Some(window));
    Ok(window)
}

/// The user's default system sound, which the system plays by itself.
pub fn sound() {
    // SAFETY: takes no pointers.
    unsafe {
        let _ = MessageBeep(MB_OK);
    }
}

fn hide() {
    if let Some(window) = SHOWN.take() {
        // SAFETY: only this thread's own window is ever stored here.
        unsafe {
            let _ = DestroyWindow(window);
        }
    }
}

/// The monitor that the user is working on, without its taskbar.
fn work_area() -> RECT {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: with this flag there is always a monitor, also without a window.
    unsafe {
        let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
        let _ = GetMonitorInfoW(monitor, &mut info);
    }
    info.rcWork
}

unsafe fn place(window: HWND, area: RECT) -> windows::core::Result<()> {
    // SAFETY: the window is ours, and all pointers outlive the calls.
    unsafe {
        // Onto that monitor first, so that the sizes are those for its scaling.
        // Only then, because everybody can see a notice that is moved.
        let here = MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST);
        if here != MonitorFromRect(&area, MONITOR_DEFAULTTONEAREST) {
            let only_move = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(window, None, area.left, area.top, 0, 0, only_move)?;
        }
        let scaled = |length: i32| length * GetDpiForWindow(window) as i32 / 96;
        let mut text = title(window);
        let mut size = RECT::default();
        let screen = GetDC(Some(window));
        with_font(window, screen, || {
            DrawTextW(screen, &mut text, &mut size, LINE | DT_CALCRECT);
        });
        ReleaseDC(Some(window), screen);

        let width = size.right.min(scaled(layout::WIDEST_TEXT)) + 2 * scaled(layout::BESIDE_TEXT);
        let height = size.bottom + 2 * scaled(layout::ABOVE_TEXT);
        let gap = scaled(layout::FROM_EDGE);
        SetLayeredWindowAttributes(window, COLORREF(0), 255, LWA_ALPHA)?;
        SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            area.right - width - gap,
            area.bottom - height - gap,
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_PAINT => {
            // SAFETY: the system asked this window to paint.
            unsafe { paint(window) };
            return LRESULT(0);
        }
        WM_TIMER if wparam.0 == PAUSED => {
            // SAFETY: the window is ours.
            let _ = unsafe { KillTimer(Some(window), PAUSED) };
            alert(window);
            return LRESULT(0);
        }
        WM_TIMER => {
            hide();
            return LRESULT(0);
        }
        // However it ends, its handle must not stay behind.
        WM_NCDESTROY if SHOWN.get() == Some(window) => SHOWN.set(None),
        _ => {}
    }
    // SAFETY: passes on what the system sent.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

unsafe fn paint(window: HWND) {
    let colours = Colours::now();
    let mut paint = PAINTSTRUCT::default();
    let mut area = RECT::default();
    let mut text = title(window);
    // SAFETY: everything made here is selected out and deleted again.
    unsafe {
        let screen = BeginPaint(window, &mut paint);
        let _ = GetClientRect(window, &mut area);
        for (colour, fill) in [(colours.surface, true), (colours.line, false)] {
            let brush = CreateSolidBrush(colour);
            if fill {
                FillRect(screen, &area, brush);
            } else {
                FrameRect(screen, &area, brush);
            }
            let _ = DeleteObject(brush.into());
        }
        let beside = layout::BESIDE_TEXT * GetDpiForWindow(window) as i32 / 96;
        area.left += beside;
        area.right -= beside;
        SetBkMode(screen, TRANSPARENT);
        SetTextColor(screen, colours.text);
        with_font(window, screen, || {
            let format = LINE | DT_VCENTER | DT_END_ELLIPSIS;
            DrawTextW(screen, &mut text, &mut area, format);
        });
        let _ = EndPaint(window, &paint);
    }
}

fn title(window: HWND) -> Vec<u16> {
    let mut text = [0; 256];
    // SAFETY: the length comes from the slice.
    let length = unsafe { GetWindowTextW(window, &mut text) };
    text[..length as usize].to_vec()
}

/// Draws with the font that Windows uses in messages, in the size for the
/// window's monitor.
unsafe fn with_font(window: HWND, screen: HDC, draw: impl FnOnce()) {
    let mut metrics = NONCLIENTMETRICSW {
        cbSize: size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    // SAFETY: the struct has the size it says, and the font is selected out
    // before it is deleted. If any of this fails the screen's own font stays.
    unsafe {
        let _ = SystemParametersInfoForDpi(
            SPI_GETNONCLIENTMETRICS.0,
            metrics.cbSize,
            Some(std::ptr::from_mut(&mut metrics).cast()),
            0,
            GetDpiForWindow(window),
        );
        let font: HFONT = CreateFontIndirectW(&metrics.lfMessageFont);
        let before: HGDIOBJ = SelectObject(screen, font.into());
        draw();
        SelectObject(screen, before);
        let _ = DeleteObject(font.into());
    }
}

struct Colours {
    surface: COLORREF,
    text: COLORREF,
    line: COLORREF,
}

impl Colours {
    fn now() -> Colours {
        if prefers_dark() && !high_contrast() {
            return Colours {
                surface: rgb(0x1c, 0x1c, 0x1a),
                text: rgb(0xe9, 0xe7, 0xe1),
                line: rgb(0x34, 0x33, 0x2f),
            };
        }
        // These are also the ones that a high contrast theme changes.
        // SAFETY: takes no pointers.
        let system = |colour| COLORREF(unsafe { GetSysColor(colour) });
        Colours {
            surface: system(COLOR_WINDOW),
            text: system(COLOR_WINDOWTEXT),
            line: system(COLOR_WINDOWFRAME),
        }
    }
}

const fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    COLORREF(u32::from_le_bytes([red, green, blue, 0]))
}

fn prefers_dark() -> bool {
    let mut light = 1u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the size is that of the number it is read into.
    let found = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(std::ptr::from_mut(&mut light).cast::<c_void>()),
            Some(&mut size),
        )
    };
    found.is_ok() && light == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::tests::live::pump_until;
    use std::time::Duration;
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, IsWindow, IsWindowVisible, SetForegroundWindow, WS_OVERLAPPEDWINDOW,
        WS_VISIBLE, WindowFromPoint,
    };

    const MOMENT: Duration = Duration::from_millis(300);

    fn exists(window: HWND) -> bool {
        unsafe { IsWindow(Some(window)) }.as_bool()
    }

    #[test]
    fn notice_leaves_the_focus_alone() {
        let editor = unsafe {
            let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
            CreateWindowExW(
                WS_EX_TOPMOST,
                w!("EDIT"),
                None,
                style,
                50,
                50,
                300,
                200,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let in_front = || unsafe { GetForegroundWindow() == editor && GetFocus() == editor };
        let _ = unsafe { SetForegroundWindow(editor) };
        pump_until(Duration::from_secs(3), in_front);
        assert!(in_front(), "the test window did not come to the front");

        show("3 clips saved").unwrap();
        let notice = SHOWN.get().unwrap();
        pump_until(MOMENT, || false);
        assert!(unsafe { IsWindowVisible(notice) }.as_bool());
        assert!(in_front());

        let mut area = RECT::default();
        unsafe { GetWindowRect(notice, &mut area) }.unwrap();
        assert!(area.right > area.left && area.bottom > area.top);
        let middle = POINT {
            x: (area.left + area.right) / 2,
            y: (area.top + area.bottom) / 2,
        };
        assert_ne!(unsafe { WindowFromPoint(middle) }, notice);

        pump_until(SHOWN_FOR + Duration::from_secs(2), || !exists(notice));
        assert!(!exists(notice));
        assert!(SHOWN.get().is_none());
        assert!(in_front());
        unsafe { DestroyWindow(editor) }.unwrap();
    }

    #[test]
    fn a_second_notice_changes_the_text_of_the_first() {
        show("1 clip saved").unwrap();
        let first = SHOWN.get().unwrap();
        pump_until(Duration::from_millis(1500), || false);
        show("2 clips saved").unwrap();
        assert_eq!(SHOWN.get(), Some(first));
        assert_eq!(String::from_utf16_lossy(&title(first)), "2 clips saved");
        // Past the end of the first one's two seconds.
        pump_until(Duration::from_millis(1000), || false);
        assert!(exists(first));
        hide();
        assert!(!exists(first));
    }

    #[test]
    fn a_long_notice_stays_on_the_screen() {
        show(&"wide ".repeat(200)).unwrap();
        let notice = SHOWN.get().unwrap();
        pump_until(MOMENT, || false);
        let mut area = RECT::default();
        unsafe { GetWindowRect(notice, &mut area) }.unwrap();
        let work = work_area();
        assert!(area.left >= work.left && area.top >= work.top);
        assert!(area.right <= work.right && area.bottom <= work.bottom);
        hide();
    }
}
