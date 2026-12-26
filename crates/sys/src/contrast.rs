//! What the person has set for contrast, accent colour and text size.

use std::cell::Cell;

#[cfg(target_os = "macos")]
pub use crate::macos::contrast::{Watch, read, watch};
#[cfg(windows)]
pub use crate::windows::contrast::{Watch, read, watch};

#[cfg(not(any(windows, target_os = "macos")))]
pub use stand_in::{Watch, read, watch};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contrast {
    /// High contrast on Windows, "Increase contrast" on macOS.
    pub high: bool,
    /// The system accent in sRGB, if available.
    pub accent: Option<[u8; 3]>,
    /// The colours of the contrast theme. Windows only, and only while `high`.
    pub colours: Option<Colours>,
    /// 1.0 to 2.25, as set under Text size on Windows. Always 1.0 elsewhere.
    pub text_scale: f32,
}

/// Each is red, green, blue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colours {
    pub window: [u8; 3],
    pub window_text: [u8; 3],
    pub highlight: [u8; 3],
    pub highlight_text: [u8; 3],
    pub grey_text: [u8; 3],
    pub hot_light: [u8; 3],
}

impl Default for Contrast {
    fn default() -> Contrast {
        Contrast {
            high: false,
            accent: None,
            colours: None,
            text_scale: 1.0,
        }
    }
}

/// Turns "something may have changed" into calls for real changes only.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) fn on_difference(
    read: impl Fn() -> Contrast,
    on_change: impl Fn(Contrast),
) -> impl Fn() {
    let last = Cell::new(read());
    move || {
        let now = read();
        if last.replace(now) != now {
            on_change(now);
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod stand_in {
    use super::Contrast;
    use crate::Error;

    /// Development builds have no system to ask, so this one stays silent.
    pub struct Watch;

    pub fn read() -> Contrast {
        Contrast::default()
    }

    pub fn watch(_on_change: Box<dyn Fn(Contrast)>) -> Result<Watch, Error> {
        Ok(Watch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn only_changes_are_reported() {
        let now = Cell::new(Contrast::default());
        let seen = RefCell::new(Vec::new());
        let check = on_difference(|| now.get(), |state| seen.borrow_mut().push(state));
        check();
        assert!(seen.borrow().is_empty());

        let larger = Contrast {
            text_scale: 1.5,
            ..Contrast::default()
        };
        now.set(larger);
        check();
        check();
        let tinted = Contrast {
            accent: Some([1, 2, 3]),
            ..larger
        };
        now.set(tinted);
        check();
        check();
        now.set(Contrast::default());
        check();
        assert_eq!(*seen.borrow(), [larger, tinted, Contrast::default()]);
    }
}
