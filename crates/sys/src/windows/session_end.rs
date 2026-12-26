use crate::session_end::End;
use crate::shell::contained;
use crate::windows::wake::Window;
use crate::{Error, wake};
use std::cell::Cell;
use std::rc::Rc;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{GetPropW, RemovePropW, SetPropW};
use windows::core::{PCWSTR, w};

/// Where the window of the wake watch keeps what to do.
const PROPERTY: PCWSTR = w!("HoardlingSessionEnd");

/// `ENDSESSION_CLOSEAPP`: the Restart Manager closes this program alone.
const CLOSES_APP: isize = 1;

struct State {
    ran: Cell<bool>,
    on_end: Box<dyn Fn(End)>,
}

/// Dropping it ends the watch.
pub struct Watch {
    window: Rc<Window>,
    _state: Rc<State>,
}

/// The callback runs on the thread of the wake watch, inside `WM_ENDSESSION`.
/// Windows ends a program that has not returned from it after about 5 seconds.
/// No `ShutdownBlockReasonCreate` is needed for those: it only tells the user
/// why a program blocks the shutdown.
///
/// It also runs when an installer closes the program through the Restart
/// Manager. That leaves the process alive, and it has to quit by itself.
pub fn watch(wake: &wake::Watch, on_end: Box<dyn Fn(End)>) -> Result<Watch, Error> {
    let window = wake.window();
    // SAFETY: the window lives as long as we hold it.
    if !unsafe { GetPropW(window.0, PROPERTY) }.0.is_null() {
        return Err(Error::Os(
            "the end of the session is already watched".into(),
        ));
    }
    let state = Rc::new(State {
        ran: Cell::new(false),
        on_end,
    });
    let data = HANDLE(Rc::as_ptr(&state).cast_mut().cast());
    // SAFETY: the property is removed before the state is dropped.
    unsafe { SetPropW(window.0, PROPERTY, Some(data)) }
        .map_err(|e| Error::Os(format!("cannot watch for the end of the session: {e}")))?;
    Ok(Watch {
        window,
        _state: state,
    })
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: the window lives as long as we hold it.
        unsafe {
            let _ = RemovePropW(self.window.0, PROPERTY);
        }
    }
}

/// The system asks whether the session may end, so a new ending begins.
pub(crate) fn asked(window: HWND) {
    if let Some(state) = state(window) {
        state.ran.set(false);
    }
}

/// `why` comes with the message.
pub(crate) fn ended(window: HWND, why: LPARAM) {
    if let Some(state) = state(window)
        && !state.ran.replace(true)
    {
        let end = if why.0 & CLOSES_APP == 0 {
            End::ForGood
        } else {
            End::ForAnotherProgram
        };
        contained(|| (state.on_end)(end));
    }
}

// Held by the caller as well, since the callback may drop the watch.
fn state(window: HWND) -> Option<Rc<State>> {
    // SAFETY: null, or the state of the watch that owns the property.
    unsafe {
        let state = GetPropW(window, PROPERTY).0 as *const State;
        (!state.is_null()).then(|| {
            Rc::increment_strong_count(state);
            Rc::from_raw(state)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::wake::WOKE;
    use std::cell::RefCell;
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{
        SendMessageW, WM_ENDSESSION, WM_QUERYENDSESSION,
    };

    fn counting() -> (wake::Watch, Watch, Rc<Cell<u32>>) {
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let wake = wake::watch(Box::new(|| {})).unwrap();
        let watch = watch(&wake, Box::new(move |_| counter.set(counter.get() + 1))).unwrap();
        (wake, watch, count)
    }

    fn send(window: HWND, message: u32, wparam: usize) -> isize {
        // SAFETY: a plain message to a window of this thread.
        unsafe { SendMessageW(window, message, Some(WPARAM(wparam)), Some(LPARAM(0))).0 }
    }

    #[test]
    fn the_end_is_reported_before_the_message_returns() {
        let (_wake, watch, count) = counting();
        let window = watch.window.0;
        assert_eq!(send(window, WM_QUERYENDSESSION, 0), 1);
        assert_eq!(count.get(), 0);
        send(window, WM_ENDSESSION, 1);
        assert_eq!(count.get(), 1);
        send(window, WM_ENDSESSION, 1);
        assert_eq!(count.get(), 1);
        // Another ending.
        send(window, WM_QUERYENDSESSION, 0);
        send(window, WM_ENDSESSION, 1);
        assert_eq!(count.get(), 2);
    }

    #[test]
    fn an_installer_that_closes_the_program_is_not_the_end_of_the_session() {
        const LOGS_OFF: isize = 0x8000_0000;
        let ends = Rc::new(RefCell::new(Vec::new()));
        let told = ends.clone();
        let wake = wake::watch(Box::new(|| {})).unwrap();
        let watch = watch(&wake, Box::new(move |end| told.borrow_mut().push(end))).unwrap();
        for why in [CLOSES_APP, 0, LOGS_OFF] {
            send(watch.window.0, WM_QUERYENDSESSION, 0);
            // SAFETY: a plain message to a window of this thread.
            unsafe {
                let (goes_on, why) = (Some(WPARAM(1)), Some(LPARAM(why)));
                SendMessageW(watch.window.0, WM_ENDSESSION, goes_on, why);
            }
        }
        let all = [End::ForAnotherProgram, End::ForGood, End::ForGood];
        assert_eq!(*ends.borrow(), all);
    }

    #[test]
    fn a_cancelled_shutdown_does_nothing() {
        let (_wake, watch, count) = counting();
        send(watch.window.0, WM_QUERYENDSESSION, 0);
        send(watch.window.0, WM_ENDSESSION, 0);
        assert_eq!(count.get(), 0);
    }

    #[test]
    fn a_dropped_watch_is_silent() {
        let (_wake, watch, count) = counting();
        let window = watch.window.0;
        drop(watch);
        send(window, WM_ENDSESSION, 1);
        assert_eq!(count.get(), 0);
    }

    #[test]
    fn it_outlives_the_wake_watch() {
        let woken = Rc::new(Cell::new(0));
        let counter = woken.clone();
        let wake = wake::watch(Box::new(move || counter.set(counter.get() + 1))).unwrap();
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let watch = watch(&wake, Box::new(move |_| counter.set(counter.get() + 1))).unwrap();
        send(watch.window.0, WOKE, 0);
        assert_eq!(woken.get(), 1);
        drop(wake);
        // The window is still there and must not call what is gone.
        send(watch.window.0, WOKE, 0);
        assert_eq!(woken.get(), 1);
        send(watch.window.0, WM_ENDSESSION, 1);
        assert_eq!(count.get(), 1);
    }

    #[test]
    fn a_second_watch_is_an_error() {
        let (wake, _watch, _count) = counting();
        assert!(matches!(
            super::watch(&wake, Box::new(|_| {})),
            Err(Error::Os(_))
        ));
    }

    #[test]
    fn the_callback_may_drop_the_watches() {
        let slot: Rc<RefCell<Option<(wake::Watch, Watch)>>> = Rc::default();
        let inner = slot.clone();
        let wake = wake::watch(Box::new(|| {})).unwrap();
        let watch = watch(&wake, Box::new(move |_| drop(inner.borrow_mut().take()))).unwrap();
        let window = watch.window.0;
        *slot.borrow_mut() = Some((wake, watch));
        send(window, WM_ENDSESSION, 1);
        assert!(slot.borrow().is_none());
    }
}
