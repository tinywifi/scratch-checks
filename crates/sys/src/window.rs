//! What a window needs from the system and the toolkit does not ask for. It
//! only takes the raw handle, so it does not matter which toolkit that is.
//!
//! `prepare` comes once for each native window, before it is shown for the
//! first time. `raise` comes each time right after the toolkit has shown it,
//! always with `activate`: a window that never had the keyboard does not close
//! with Esc or when another one comes to the front. Without `activate` it is
//! only for a window that is open already, when the choice whether it stays on
//! top changes. Both need the thread the window belongs to, which on macOS is
//! the main thread.

#[cfg(target_os = "macos")]
pub use crate::macos::window::{prepare, raise};
#[cfg(windows)]
pub use crate::windows::window::{prepare, raise};

#[cfg(not(any(windows, target_os = "macos")))]
pub use stand_in::{prepare, raise};

#[cfg(not(any(windows, target_os = "macos")))]
mod stand_in {
    use crate::Error;
    use raw_window_handle::WindowHandle;

    /// Development builds leave the window as the toolkit made it.
    pub fn prepare(_window: WindowHandle<'_>) -> Result<(), Error> {
        Ok(())
    }

    pub fn raise(_window: WindowHandle<'_>, _on_top: bool, _activate: bool) -> Result<(), Error> {
        Ok(())
    }
}
