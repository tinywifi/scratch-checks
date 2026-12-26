use std::cell::RefCell;
use std::rc::Rc;

use hoardling_core::App;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_SYSTEM_FOREGROUND, GetForegroundWindow, WINEVENT_OUTOFCONTEXT,
};

use super::owner::{executable, file_name, process_of};
use crate::Error;
use crate::front::OnChange;

// The system calls a plain function on the thread that set the hook, and that
// function finds its callback here.
thread_local! {
    static WATCHES: RefCell<Vec<(HWINEVENTHOOK, Rc<OnChange>)>> = const { RefCell::new(Vec::new()) };
}

pub struct Watch {
    hook: HWINEVENTHOOK,
}

pub fn watch(on_change: Box<OnChange>) -> Result<Watch, Error> {
    let on_change: Rc<OnChange> = Rc::from(on_change);
    // SAFETY: the callback is a plain function that is always there. Out of
    // context means that it runs in our own message loop, not in other programs.
    let hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if hook.is_invalid() {
        return Err(Error::Os("cannot watch which app is in front".into()));
    }
    WATCHES.with_borrow_mut(|watches| watches.push((hook, Rc::clone(&on_change))));
    let watch = Watch { hook };
    report(&*on_change, HWND::default());
    Ok(watch)
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the hook is ours, and `Watch` cannot leave the thread that set it.
        let _ = unsafe { UnhookWinEvent(self.hook) };
        // The callback may own things that end another watch when they go, so it
        // is dropped after the list is free again.
        let _gone = WATCHES.try_with(|watches| {
            let mut watches = watches.borrow_mut();
            let at = watches.iter().position(|(hook, _)| *hook == self.hook)?;
            Some(watches.swap_remove(at))
        });
    }
}

unsafe extern "system" fn on_event(
    hook: HWINEVENTHOOK,
    _event: u32,
    window: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    let on_change = WATCHES.with_borrow(|watches| {
        let mut watches = watches.iter();
        let (_, on_change) = watches.find(|(known, _)| *known == hook)?;
        Some(Rc::clone(on_change))
    });
    if let Some(on_change) = on_change {
        report(&*on_change, window);
    }
}

// Events arrive a little late, so the window in front now counts for more than
// the one in the event. For a moment while the front changes hands there is none.
fn report(on_change: &OnChange, window: HWND) {
    // SAFETY: plain query.
    let front = unsafe { GetForegroundWindow() };
    let window = if front.is_invalid() { window } else { front };
    on_change(app_of(window).unwrap_or_default());
}

fn app_of(window: HWND) -> Option<App> {
    let path = executable(process_of(window)?)?;
    Some(App {
        program: file_name(&path),
        path: Some(path),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hoardling_core::AppList;
    use std::process::Command;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
        SetForegroundWindow, WS_EX_TOPMOST, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };
    use windows::core::w;

    struct Window(HWND);

    impl Window {
        fn open() -> Window {
            // SAFETY: the class is one of the system's and the strings are static.
            let window = unsafe {
                CreateWindowExW(
                    WS_EX_TOPMOST,
                    w!("STATIC"),
                    w!("probe"),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    100,
                    100,
                    300,
                    200,
                    None,
                    None,
                    None,
                    None,
                )
            };
            Window(window.expect("probe window"))
        }

        fn bring_to_front(&self) {
            // SAFETY: we own the window.
            let _ = unsafe { SetForegroundWindow(self.0) };
            // SAFETY: plain query.
            let in_front = || unsafe { GetForegroundWindow() } == self.0;
            pump_until(in_front, SOON);
            assert!(in_front(), "the system kept the window back");
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: we own the window.
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    fn pump_until(done: impl Fn() -> bool, limit: Duration) {
        let end = Instant::now() + limit;
        while !done() && Instant::now() < end {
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

    const SOON: Duration = Duration::from_secs(10);
    const A_WHILE: Duration = Duration::from_millis(300);

    type Seen = Rc<RefCell<Vec<App>>>;

    fn recording() -> (Box<OnChange>, Seen) {
        let seen = Seen::default();
        let sink = Rc::clone(&seen);
        (Box::new(move |app| sink.borrow_mut().push(app)), seen)
    }

    /// How many were seen, all of them this program by its name and its path.
    fn own(seen: &Seen) -> usize {
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_str().unwrap();
        let seen = seen.borrow();
        for entry in [name, exe.to_str().unwrap()] {
            let (list, _) = AppList::new(&[entry.to_string()]);
            assert!(seen.iter().all(|app| list.has(app)), "{entry}");
        }
        seen.len()
    }

    #[test]
    fn front_change_is_reported() {
        let (first, second) = (Window::open(), Window::open());
        first.bring_to_front();
        pump_until(|| false, A_WHILE);

        let (record, seen) = recording();
        let (record_too, seen_too) = recording();
        let watching = watch(record).unwrap();
        let _too = watch(record_too).unwrap();
        assert_eq!(own(&seen), 1);

        second.bring_to_front();
        pump_until(
            || seen.borrow().len() > 1 && seen_too.borrow().len() > 1,
            SOON,
        );
        assert_eq!((own(&seen), own(&seen_too)), (2, 2));

        drop(watching);
        first.bring_to_front();
        pump_until(|| seen_too.borrow().len() > 2, SOON);
        assert_eq!(seen_too.borrow().len(), 3);
        assert_eq!(seen.borrow().len(), 2);
    }

    #[test]
    fn another_app_in_front_is_named() {
        let ours = Window::open();
        ours.bring_to_front();
        let (record, seen) = recording();
        let _watching = watch(record).unwrap();

        let mut other = Command::new("winver.exe").spawn().unwrap();
        let named = || {
            let seen = seen.borrow();
            let (list, _) = AppList::new(&[r"C:\Windows\System32\winver.exe".into()]);
            seen.last().is_some_and(|app| list.has(app))
        };
        pump_until(named, SOON);
        let was_named = named();
        let _ = other.kill();
        let _ = other.wait();
        let programs: Vec<_> = seen.take().into_iter().map(|app| app.path).collect();
        assert!(was_named, "saw {programs:?}");
    }

    #[test]
    fn a_watch_can_end_in_its_own_callback() {
        let (first, second) = (Window::open(), Window::open());
        first.bring_to_front();
        pump_until(|| false, A_WHILE);

        let holder = Rc::new(RefCell::new(None));
        let (record, seen) = recording();
        let ending = Rc::clone(&holder);
        let watching = watch(Box::new(move |app| {
            record(app);
            drop(ending.borrow_mut().take());
        }));
        *holder.borrow_mut() = Some(watching.unwrap());

        second.bring_to_front();
        pump_until(|| seen.borrow().len() > 1, SOON);
        first.bring_to_front();
        pump_until(|| false, A_WHILE);
        assert_eq!(seen.borrow().len(), 2);
        assert!(WATCHES.with_borrow(Vec::is_empty));
    }
}
