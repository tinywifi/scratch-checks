use crate::place::{Asking, Monitor, PATIENCE, Physical, Point, Rect, believable};
use std::ffi::c_void;
use std::sync::OnceLock;
use std::time::Instant;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, DISPLAY_DEVICEW, EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW,
    HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::IAccessible;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor,
    GetWindowDpiAwarenessContext, LogicalToPhysicalPointForPerMonitorDPI, MDT_EFFECTIVE_DPI,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EDD_GET_DEVICE_INTERFACE_NAME, GUITHREADINFO, GetCursorPos, GetGUIThreadInfo,
    GetWindowThreadProcessId, OBJID_CARET,
};
use windows::core::{BOOL, GUID, HRESULT, Interface, PCWSTR, s, w};

static APP: Asking = Asking::new();

pub fn monitors() -> Vec<Monitor<Physical>> {
    let _aware = Awareness::of_monitors();
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback gets a pointer to `handles`, which outlives the call.
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&raw mut handles as isize));
    }
    handles.into_iter().filter_map(describe).collect()
}

pub fn pointer() -> Option<Point<Physical>> {
    let _aware = Awareness::of_monitors();
    let mut point = POINT::default();
    // SAFETY: `point` outlives the call.
    unsafe { GetCursorPos(&mut point) }.ok()?;
    Some(Point::new(point.x.into(), point.y.into()))
}

/// The text caret of the window in front, so call it before ours opens.
/// `None` when that app does not report one or does not answer in time. While
/// an app hangs, the question stays open and no other app is asked.
pub fn caret(monitors: &[Monitor<Physical>]) -> Option<Rect<Physical>> {
    // SAFETY: plain query.
    caret_unless_ours(monitors, unsafe { GetCurrentProcessId() })
}

fn caret_unless_ours(monitors: &[Monitor<Physical>], own_pid: u32) -> Option<Rect<Physical>> {
    let deadline = Instant::now() + PATIENCE;
    let mut info = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` outlives the call and its size is set. Thread 0 is the one in front.
    unsafe { GetGUIThreadInfo(0, &mut info) }.ok()?;
    let mut pid = 0u32;
    // SAFETY: `pid` outlives the call.
    unsafe { GetWindowThreadProcessId(info.hwndFocus, Some(&mut pid)) };
    // Asking ourselves would wait for the very thread that is waiting here.
    if pid == own_pid {
        return None;
    }
    system_caret(&info)
        .and_then(|caret| believable(monitors, caret))
        .or_else(|| believable(monitors, drawn_caret(info.hwndFocus, deadline)?))
}

// Windows keeps this one itself, so the app is not asked and cannot hang us.
fn system_caret(info: &GUITHREADINFO) -> Option<Rect<Physical>> {
    let hwnd = info.hwndCaret;
    if hwnd.0.is_null() {
        return None;
    }
    let mut in_window = [
        POINT {
            x: info.rcCaret.left,
            y: info.rcCaret.top,
        },
        POINT {
            x: info.rcCaret.right,
            y: info.rcCaret.bottom,
        },
    ];
    // The caret is in the pixels of its own window, which are not physical
    // ones if that app leaves scaling to Windows.
    // SAFETY: plain query on a handle the system just gave us.
    let _aware = Awareness::set(unsafe { GetWindowDpiAwarenessContext(hwnd) });
    for corner in &mut in_window {
        // SAFETY: `corner` outlives the call.
        if !unsafe { ClientToScreen(hwnd, corner) }.as_bool() {
            return None;
        }
    }
    // Fails for most apps, whose pixels are physical already. One corner in
    // each unit would give a wrong place, so it is both or neither.
    let mut physical = in_window;
    // SAFETY: `corner` outlives the call.
    let converted = physical.iter_mut().all(|corner| unsafe {
        LogicalToPhysicalPointForPerMonitorDPI(Some(hwnd), corner).as_bool()
    });
    // Windows for right-to-left languages are mirrored, which swaps the sides.
    let [a, b] = if converted { physical } else { in_window };
    Some(rect(RECT {
        left: a.x.min(b.x),
        top: a.y.min(b.y),
        right: a.x.max(b.x),
        bottom: a.y.max(b.y),
    }))
}

// Browsers and apps built on them draw their own caret, and report it only
// through accessibility.
fn drawn_caret(focus: HWND, deadline: Instant) -> Option<Rect<Physical>> {
    if focus.0.is_null() {
        return None;
    }
    let focus = focus.0 as usize;
    APP.ask(deadline, move || ask_for_caret(HWND(focus as *mut _)))
}

type AccessibleObjectFromWindow =
    unsafe extern "system" fn(HWND, u32, *const GUID, *mut *mut c_void) -> HRESULT;

fn ask_for_caret(hwnd: HWND) -> Option<Rect<Physical>> {
    let _aware = Awareness::of_monitors();
    let _com = Com::start()?;
    let (mut left, mut top, mut width, mut height) = (0, 0, 0, 0);
    // SAFETY: the function has the documented signature and hands over one
    // reference, which `caret` releases before COM is shut down.
    unsafe {
        let find = find_accessible()?;
        let mut found = std::ptr::null_mut();
        find(hwnd, OBJID_CARET.0 as u32, &IAccessible::IID, &mut found)
            .ok()
            .ok()?;
        if found.is_null() {
            return None;
        }
        let caret = IAccessible::from_raw(found);
        let itself = VARIANT::from(0i32);
        caret
            .accLocation(&mut left, &mut top, &mut width, &mut height, &itself)
            .ok()?;
    }
    Some(Rect::new(
        left.into(),
        top.into(),
        width.into(),
        height.into(),
    ))
}

// Looked up by hand so that the library is not loaded when Hoardling starts.
fn find_accessible() -> Option<AccessibleObjectFromWindow> {
    static FOUND: OnceLock<Option<AccessibleObjectFromWindow>> = OnceLock::new();
    // SAFETY: a system library, which stays loaded, and the documented signature.
    *FOUND.get_or_init(|| unsafe {
        let library = LoadLibraryExW(w!("oleacc.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let function = GetProcAddress(library, s!("AccessibleObjectFromWindow"))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            AccessibleObjectFromWindow,
        >(function))
    })
}

struct Com;

impl Com {
    fn start() -> Option<Com> {
        // SAFETY: balanced by the drop, on the same thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .is_ok()
            .then_some(Com)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: only made after a successful start on this thread.
        unsafe { CoUninitialize() };
    }
}

// Windows converts coordinates to whatever the calling thread says it
// understands, so each lookup says it and puts the old answer back.
struct Awareness(DPI_AWARENESS_CONTEXT);

impl Awareness {
    fn of_monitors() -> Awareness {
        Awareness::set(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
    }

    fn set(context: DPI_AWARENESS_CONTEXT) -> Awareness {
        // SAFETY: affects this thread only; a bad value is refused.
        Awareness(unsafe { SetThreadDpiAwarenessContext(context) })
    }
}

impl Drop for Awareness {
    fn drop(&mut self) {
        // SAFETY: as above. The old value is null if the first call was refused.
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

unsafe extern "system" fn collect(handle: HMONITOR, _: HDC, _: *mut RECT, handles: LPARAM) -> BOOL {
    // SAFETY: `monitors` passes a pointer to its own list.
    unsafe { (*(handles.0 as *mut Vec<HMONITOR>)).push(handle) };
    true.into()
}

fn describe(handle: HMONITOR) -> Option<Monitor<Physical>> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let (mut dpi, mut same) = (0u32, 0u32);
    // SAFETY: the size tells the system that the longer struct is meant, and
    // the out values outlive the calls.
    unsafe {
        if !GetMonitorInfoW(handle, (&raw mut info).cast()).as_bool() {
            return None;
        }
        let _ = GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dpi, &mut same);
    }
    Some(Monitor {
        name: stable_name(&info.szDevice),
        area: rect(info.monitorInfo.rcMonitor),
        work: rect(info.monitorInfo.rcWork),
        scale: if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 },
    })
}

// Names like \\.\DISPLAY1 are handed out anew when monitors come and go. The
// device path names the model and the port.
fn stable_name(display: &[u16; 32]) -> String {
    let mut device = DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    // SAFETY: the name comes from the system and ends in a zero; `device` has its size set.
    let found = unsafe {
        EnumDisplayDevicesW(
            PCWSTR(display.as_ptr()),
            0,
            &mut device,
            EDD_GET_DEVICE_INTERFACE_NAME,
        )
    };
    let path = text(&device.DeviceID);
    if found.as_bool() && !path.is_empty() {
        path
    } else {
        text(display)
    }
}

fn text(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

fn rect(from: RECT) -> Rect<Physical> {
    let (left, top) = (f64::from(from.left), f64::from(from.top));
    Rect::new(
        left,
        top,
        f64::from(from.right) - left,
        f64::from(from.bottom) - top,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;
    use windows::Win32::Foundation::{LRESULT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateCaret, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG,
        PM_REMOVE, PeekMessageW, RegisterClassW, SetCaretPos, SetCursorPos, SetForegroundWindow,
        WNDCLASSW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
    };

    // No process has this number, so windows of the test count as another app's.
    const NOBODY: u32 = 1;

    const WINDOW: (i32, i32) = (120, 90);

    /// A window on its own thread, which answers messages except while `hang` runs.
    struct App {
        hwnd: usize,
        orders: Option<Sender<Duration>>,
        thread: Option<JoinHandle<()>>,
        // Only one window can be in front.
        _alone: MutexGuard<'static, ()>,
    }

    impl App {
        fn open(caret: Option<(i32, i32, i32, i32)>) -> App {
            static FRONT: Mutex<()> = Mutex::new(());
            let alone = FRONT.lock().unwrap_or_else(PoisonError::into_inner);
            let (ready, opened) = mpsc::channel();
            let (orders, inbox) = mpsc::channel();
            let thread = thread::spawn(move || run_app(caret, ready, inbox));
            App {
                hwnd: opened.recv().expect("the window opens"),
                orders: Some(orders),
                thread: Some(thread),
                _alone: alone,
            }
        }

        fn hang(&self, time: Duration) {
            self.orders.as_ref().unwrap().send(time).unwrap();
            thread::sleep(Duration::from_millis(50));
        }
    }

    impl Drop for App {
        fn drop(&mut self) {
            drop(self.orders.take());
            let _ = self.thread.take().unwrap().join();
        }
    }

    fn run_app(
        caret: Option<(i32, i32, i32, i32)>,
        ready: Sender<usize>,
        inbox: Receiver<Duration>,
    ) {
        let _aware = Awareness::of_monitors();
        let class = w!("HoardlingPlaceProbe");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(probe_proc),
            lpszClassName: class,
            ..Default::default()
        };
        // SAFETY: the strings are static and the window stays on this thread.
        unsafe {
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST,
                class,
                w!("probe"),
                WS_POPUP | WS_VISIBLE,
                WINDOW.0,
                WINDOW.1,
                300,
                200,
                None,
                None,
                None,
                None,
            )
            .expect("probe window");
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
            if let Some((x, y, width, height)) = caret {
                CreateCaret(hwnd, None, width, height).expect("caret");
                SetCaretPos(x, y).expect("caret position");
            }
            let mut ready = Some(ready);
            loop {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                if let Some(ready) = ready.take() {
                    let _ = ready.send(hwnd.0 as usize);
                }
                match inbox.recv_timeout(Duration::from_millis(2)) {
                    Ok(time) => thread::sleep(time),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            let _ = DestroyWindow(hwnd);
        }
    }

    unsafe extern "system" fn probe_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: called by the system on the thread that owns the window.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn handle(app: &App) -> HWND {
        HWND(app.hwnd as *mut _)
    }

    #[test]
    fn the_main_monitor_is_found_at_the_origin() {
        let monitors = monitors();
        let main = monitors
            .iter()
            .find(|monitor| (monitor.area.x, monitor.area.y) == (0.0, 0.0))
            .expect("a main monitor");
        assert!(main.scale >= 1.0);
        for monitor in &monitors {
            let (area, work) = (monitor.area, monitor.work);
            assert!(!monitor.name.is_empty());
            assert!(work.width > 0.0 && work.height > 0.0);
            assert!(work.x >= area.x && work.right() <= area.right());
            assert!(work.y >= area.y && work.bottom() <= area.bottom());
        }
        assert_eq!(super::monitors(), monitors);
    }

    #[test]
    fn the_pointer_is_where_it_was_put() {
        let _aware = Awareness::of_monitors();
        // SAFETY: moves the pointer of the test session.
        unsafe { SetCursorPos(321, 123) }.expect("move the pointer");
        assert_eq!(pointer(), Some(Point::new(321.0, 123.0)));
    }

    #[test]
    fn the_caret_of_the_window_in_front_is_found() {
        let _app = App::open(Some((40, 50, 2, 18)));
        let expected = Rect::new(
            f64::from(WINDOW.0 + 40),
            f64::from(WINDOW.1 + 50),
            2.0,
            18.0,
        );
        assert_eq!(caret_unless_ours(&monitors(), NOBODY), Some(expected));
        assert_eq!(caret(&monitors()), None, "our own window is not asked");
    }

    // Windows answers for a caret it keeps itself, which goes through the
    // same calls as an app that answers with its own.
    #[test]
    fn the_caret_is_found_through_accessibility() {
        let app = App::open(Some((40, 50, 2, 18)));
        let deadline = Instant::now() + Duration::from_secs(5);
        let found = drawn_caret(handle(&app), deadline).expect("a caret");
        assert_eq!(
            (found.x, found.y),
            (f64::from(WINDOW.0 + 40), f64::from(WINDOW.1 + 50))
        );
        assert_eq!(found.height, 18.0);
    }

    #[test]
    fn an_app_without_a_caret_gives_none() {
        let _app = App::open(None);
        assert_eq!(caret_unless_ours(&monitors(), NOBODY), None);
    }

    #[test]
    fn a_hung_app_costs_less_than_30_ms_and_is_asked_once() {
        let app = App::open(None);
        let monitors = monitors();
        let mut waits: Vec<Duration> = (0..5).map(|_| ask_while_hung(&app, &monitors)).collect();
        waits.sort();
        // Not the slowest, since the machine that runs the tests may stall by itself.
        assert!(waits[2] < Duration::from_millis(30), "took {waits:?}");
    }

    fn ask_while_hung(app: &App, monitors: &[Monitor<Physical>]) -> Duration {
        app.hang(Duration::from_millis(500));
        let started = Instant::now();
        assert_eq!(caret_unless_ours(monitors, NOBODY), None);
        let waited = started.elapsed();
        assert!(waited >= PATIENCE, "the app did answer, after {waited:?}");

        // The first question is still open, so these return without asking.
        let started = Instant::now();
        for _ in 0..100 {
            assert_eq!(caret_unless_ours(monitors, NOBODY), None);
        }
        let repeats = started.elapsed();
        assert!(repeats < Duration::from_millis(200), "took {repeats:?}");

        let limit = Instant::now() + Duration::from_secs(10);
        while APP.ask(limit, || Some(())).is_none() {
            assert!(Instant::now() < limit, "the question never ended");
            thread::sleep(Duration::from_millis(5));
        }
        waited
    }
}
