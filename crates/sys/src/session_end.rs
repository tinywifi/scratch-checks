//! Tells when the session ends: signing out, shutting down and, on a Mac,
//! quitting with Cmd+Q. The process is then ended without passing through the
//! app's own way of quitting.
//!
//! On Windows an installer that wants to replace the program reports the same,
//! and then nobody ends the process. So the app has to quit after the callback.
//!
//! The callback runs on the main thread and the system waits for it, so it must
//! not depend on the event loop, which does not run meanwhile.

/// Why the process has to end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The session ends, or on a Mac the person quits.
    ForGood,
    /// Another program asks for it, mostly to put a newer version in the place of this one.
    ForAnotherProgram,
}

#[cfg(target_os = "macos")]
pub use crate::macos::session_end::{Watch, watch};
#[cfg(windows)]
pub use crate::windows::session_end::{Watch, watch};

#[cfg(not(any(windows, target_os = "macos")))]
pub use stand_in::{Watch, watch};

#[cfg(not(any(windows, target_os = "macos")))]
mod stand_in {
    use super::End;
    use crate::{Error, wake};

    /// Development builds have no system to ask, so this one never fires.
    pub struct Watch;

    pub fn watch(_wake: &wake::Watch, _on_end: Box<dyn Fn(End)>) -> Result<Watch, Error> {
        Ok(Watch)
    }
}

#[cfg(all(test, not(any(windows, target_os = "macos"))))]
mod tests {
    use super::*;
    use crate::wake;
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn the_stand_in_never_fires() {
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let wake = wake::watch(Box::new(|| {})).unwrap();
        let _watch = watch(&wake, Box::new(move |_| counter.set(counter.get() + 1))).unwrap();
        assert_eq!(count.get(), 0);
    }
}
