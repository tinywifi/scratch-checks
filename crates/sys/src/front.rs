//! Tells which app is in front.
//!
//! `watch` calls back once at the start and then at every change, with the names
//! that rules and `Source` go by: file name and full path on Windows, the name that
//! people see and the bundle identifier on macOS. Both are empty when the system
//! does not tell. `AppList` compares them with a list from the settings.
//!
//! Hoardling itself is reported like any other app. On Windows, going to another
//! window of the same app counts as a change too.
//!
//! Call it on the main thread, whose event loop delivers the changes. It stops
//! when the `Watch` is dropped, which the callback itself may do. Several can
//! run side by side.

use hoardling_core::App;

/// Gets the app that is in front now.
pub type OnChange = dyn Fn(App);

#[cfg(target_os = "macos")]
pub use crate::macos::front::{Watch, watch};
#[cfg(windows)]
pub use crate::windows::front::{Watch, watch};
#[cfg(not(any(windows, target_os = "macos")))]
pub use stand_in::{Watch, watch};

#[cfg(not(any(windows, target_os = "macos")))]
mod stand_in {
    use std::marker::PhantomData;

    use super::{App, OnChange};
    use crate::Error;

    /// Bound to its thread, as the real ones are.
    pub struct Watch(PhantomData<*const ()>);

    /// Development builds never know the app in front.
    pub fn watch(on_change: Box<OnChange>) -> Result<Watch, Error> {
        on_change(App::default());
        Ok(Watch(PhantomData))
    }
}
