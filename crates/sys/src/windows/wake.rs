use crate::Error;
use crate::shell::contained;
use crate::windows::session_end;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::OnceLock;
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, HPOWERNOTIFY, RegisterSuspendResumeNotification,
    UnregisterSuspendResumeNotification,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateWindowExW, DEVICE_NOTIFY_CALLBACK, DefWindowProcW,
    DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, MSGFLT_ALLOW, PBT_APMRESUMEAUTOMATIC,
    PostMessageW, RegisterClassW, RegisterWindowMessageW, SetWindowLongPtrW, WM_APP, WM_ENDSESSION,
    WM_QUERYENDSESSION, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

const CLASS: PCWSTR = w!("HoardlingWake");
pub(crate) const WOKE: u32 = WM_APP;

pub(crate) type Callback = Box<dyn Fn()>;

/// Dropping it ends the watch.
pub struct Watch {
    power: HPOWERNOTIFY,
    _subscription: Box<DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS>,
    // Before the callback, which its messages lead to.
    // Shared with the watch for the end of the session.
    window: Rc<Window>,
    _on_wake: Rc<Callback>,
}

/// Call it on the main thread. The callback runs there too, from the message
/// loop.
pub fn watch(on_wake: Box<dyn Fn()>) -> Result<Watch, Error> {
    let on_wake = Rc::new(on_wake);
    let window = Window::create(CLASS, window_proc, &on_wake).map_err(|e| {
        Error::Os(format!(
            "cannot create the window that hears of waking: {e}"
        ))
    })?;
    // Explorer's broadcast does not reach an elevated window by itself.
    // SAFETY: the window was just made.
    unsafe {
        let _ = ChangeWindowMessageFilterEx(window.0, taskbar_created(), MSGFLT_ALLOW, None);
    }
    // It is not documented whether the system copies this, so the watch keeps it.
    let subscription = Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
        Callback: Some(on_power),
        Context: window.0.0,
    });
    let recipient = HANDLE(std::ptr::from_ref(&*subscription).cast_mut().cast());
    // SAFETY: with this flag the recipient is a pointer to the parameters.
    let power = unsafe { RegisterSuspendResumeNotification(recipient, DEVICE_NOTIFY_CALLBACK) }
        .map_err(|e| Error::Os(format!("cannot ask to be told about waking: {e}")))?;
    Ok(Watch {
        power,
        _subscription: subscription,
        window: Rc::new(window),
        _on_wake: on_wake,
    })
}

impl Watch {
    pub(crate) fn window(&self) -> Rc<Window> {
        self.window.clone()
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the handle came from registering and is used only here.
        unsafe {
            let _ = UnregisterSuspendResumeNotification(self.power);
            // The window may live on, but the callback does not.
            SetWindowLongPtrW(self.window.0, GWLP_USERDATA, 0);
        }
    }
}

// The system calls this on a thread of its own. The context is the window's
// handle and not a pointer, so a call that comes too late reaches nothing.
unsafe extern "system" fn on_power(
    context: *const c_void,
    event: u32,
    _setting: *const c_void,
) -> u32 {
    // The one event that comes with every wake, and only once.
    if event == PBT_APMRESUMEAUTOMATIC {
        post_woke(HWND(context.cast_mut()));
    }
    0
}

pub(crate) fn post_woke(window: HWND) {
    // SAFETY: posting to a window that is gone only fails.
    unsafe {
        let _ = PostMessageW(Some(window), WOKE, WPARAM(0), LPARAM(0));
    }
}

/// A hidden window whose procedure ends in `run_posted` for its callback.
pub(crate) struct Window(pub(crate) HWND);

impl Window {
    // Never shown. A message-only window would not get the system's broadcasts.
    pub(crate) fn create(
        class: PCWSTR,
        procedure: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        callback: &Rc<Callback>,
    ) -> windows::core::Result<Window> {
        // SAFETY: the class name is static, and the callback outlives the window.
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            // Fails from the second time on, when the class is already there.
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            });
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?;
            SetWindowLongPtrW(window, GWLP_USERDATA, Rc::as_ptr(callback) as isize);
            Ok(Window(window))
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: the window is ours and belongs to this thread.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// The message with which a new taskbar announces itself.
fn taskbar_created() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    // SAFETY: the name is static.
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) })
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == taskbar_created() {
        // The tray icon hears of it too, perhaps later than we do, and we may be
        // hearing of it while the tray icon waits for the taskbar. The callback
        // changes the icon, so it has to come after both.
        post_woke(window);
        return LRESULT(0);
    }
    match message {
        // The default answer, further down, is yes.
        WM_QUERYENDSESSION => session_end::asked(window),
        // False means the shutdown was cancelled.
        WM_ENDSESSION if wparam.0 != 0 => {
            session_end::ended(window, lparam);
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: passes on what the system sent.
    unsafe { run_posted(window, message, wparam, lparam) }
}

/// Runs the window's callback for a message from `post_woke`.
pub(crate) unsafe fn run_posted(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WOKE {
        // SAFETY: null, or the callback of the watch that owns this window.
        unsafe {
            let callback = GetWindowLongPtrW(window, GWLP_USERDATA) as *const Callback;
            if !callback.is_null() {
                // Held here as well, since the callback may drop the watch.
                Rc::increment_strong_count(callback);
                let callback = Rc::from_raw(callback);
                contained(|| callback());
            }
        }
        return LRESULT(0);
    }
    // SAFETY: passes on what the system sent.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::Shell;
    use crate::shell::tests::live::{exclusive, lose_icon, new_taskbar, pump_until, wait_for_icon};
    use std::cell::{Cell, RefCell};
    use std::time::Duration;
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_BROADCAST, IsWindow, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND, SendMessageW,
    };

    const LONG: Duration = Duration::from_secs(3);
    const SHORT: Duration = Duration::from_millis(200);

    fn counting() -> (Watch, Rc<Cell<u32>>) {
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let watch = watch(Box::new(move || counter.set(counter.get() + 1))).unwrap();
        (watch, count)
    }

    // What the system does on a wake, as far as our side of it goes.
    fn power_event(watch: &Watch, event: u32) {
        let context = watch.window.0.0 as usize;
        std::thread::spawn(move || unsafe {
            on_power(context as *const c_void, event, std::ptr::null());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn waking_is_reported_once() {
        let _lock = exclusive();
        let (watch, count) = counting();
        power_event(&watch, PBT_APMSUSPEND);
        power_event(&watch, PBT_APMRESUMEAUTOMATIC);
        power_event(&watch, PBT_APMRESUMESUSPEND);
        assert_eq!(count.get(), 0);
        pump_until(LONG, || count.get() > 0);
        pump_until(SHORT, || false);
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn a_new_taskbar_is_reported() {
        let _lock = exclusive();
        let (_watch, count) = counting();
        unsafe {
            PostMessageW(
                Some(HWND_BROADCAST),
                taskbar_created(),
                WPARAM(0),
                LPARAM(0),
            )
        }
        .unwrap();
        pump_until(LONG, || count.get() > 0);
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn the_icon_is_back_when_a_new_taskbar_is_reported() {
        let _lock = exclusive();
        let shell = Rc::new(Shell::new(Rc::new(|_| {})).unwrap());
        let changed = Rc::new(RefCell::new(Vec::new()));
        let (inner, results) = (shell.clone(), changed.clone());
        let watch = watch(Box::new(move || {
            results.borrow_mut().push(inner.set_paused(true).is_ok());
        }))
        .unwrap();
        wait_for_icon(&shell, true);
        lose_icon(&shell);
        wait_for_icon(&shell, false);
        assert!(shell.set_paused(true).is_err());

        // The bad order: the watch hears of it before the tray icon does.
        unsafe { SendMessageW(watch.window.0, taskbar_created(), None, None) };
        assert!(changed.borrow().is_empty());
        new_taskbar(&shell);
        pump_until(LONG, || !changed.borrow().is_empty());
        assert_eq!(*changed.borrow(), [true]);
    }

    #[test]
    fn a_dropped_watch_is_silent() {
        let _lock = exclusive();
        let (watch, count) = counting();
        let window = watch.window.0;
        power_event(&watch, PBT_APMRESUMEAUTOMATIC);
        drop(watch);
        pump_until(SHORT, || false);
        assert_eq!(count.get(), 0);
        assert!(!unsafe { IsWindow(Some(window)) }.as_bool());
    }

    #[test]
    fn the_callback_may_drop_the_watch() {
        let _lock = exclusive();
        let slot: Rc<RefCell<Option<Watch>>> = Rc::default();
        let count = Rc::new(Cell::new(0));
        let (inner, counter) = (slot.clone(), count.clone());
        let watch = watch(Box::new(move || {
            drop(inner.borrow_mut().take());
            counter.set(counter.get() + 1);
        }))
        .unwrap();
        power_event(&watch, PBT_APMRESUMEAUTOMATIC);
        *slot.borrow_mut() = Some(watch);
        pump_until(LONG, || count.get() > 0);
        assert_eq!(count.get(), 1);
        assert!(slot.borrow().is_none());
    }
}
