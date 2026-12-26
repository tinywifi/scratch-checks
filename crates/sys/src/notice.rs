//! A line of text in a corner of the screen, in a small window of our own that
//! never takes the focus, lets clicks through and is gone after two seconds.
//! The caller never passes anything out of a clip.

#[cfg(target_os = "macos")]
pub use crate::macos::notice::{show, sound};
#[cfg(windows)]
pub use crate::windows::notice::{show, sound};

#[cfg(not(any(windows, target_os = "macos")))]
pub use stand_in::{last, show, sound};

#[cfg(any(windows, target_os = "macos"))]
pub(crate) const SHOWN_FOR: std::time::Duration = std::time::Duration::from_secs(2);

/// How long the text stays the same before a screen reader is told of a change.
/// Shorter than `SHOWN_FOR`, or the notice is gone by then.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) const QUIET_FOR: std::time::Duration = std::time::Duration::from_secs(1);

/// In logical pixels, all of them.
#[cfg(any(windows, target_os = "macos"))]
pub(crate) mod layout {
    pub const WIDEST_TEXT: i32 = 360;
    pub const BESIDE_TEXT: i32 = 14;
    pub const ABOVE_TEXT: i32 = 9;
    pub const FROM_EDGE: i32 = 12;
}

#[cfg(not(any(windows, target_os = "macos")))]
mod stand_in {
    use crate::Error;
    use std::cell::RefCell;

    thread_local! {
        static LAST: RefCell<String> = const { RefCell::new(String::new()) };
    }

    /// Only remembers the text in development builds.
    pub fn show(text: &str) -> Result<(), Error> {
        LAST.replace(text.into());
        Ok(())
    }

    /// The last text that was shown on this thread, for tests.
    pub fn last() -> String {
        LAST.with_borrow(String::clone)
    }

    pub fn sound() {}
}
