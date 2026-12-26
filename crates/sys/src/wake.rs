//! Tells when the computer woke up and, on Windows, when the taskbar was made
//! anew. Both are moments after which hotkeys may have to be registered again.

#[cfg(target_os = "macos")]
pub use crate::macos::wake::{Watch, watch};
#[cfg(windows)]
pub use crate::windows::wake::{Watch, watch};

#[cfg(not(any(windows, target_os = "macos")))]
pub use stand_in::{Watch, watch};

#[cfg(not(any(windows, target_os = "macos")))]
mod stand_in {
    use crate::Error;

    /// Development builds have no system to ask, so this one stays silent.
    pub struct Watch;

    pub fn watch(_on_wake: Box<dyn Fn()>) -> Result<Watch, Error> {
        Ok(Watch)
    }
}
