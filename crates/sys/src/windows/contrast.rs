use crate::Error;
use crate::contrast::{Colours, Contrast, on_difference};
use crate::windows::wake::{Callback, Window, post_woke, run_posted};
use std::ffi::c_void;
use std::rc::Rc;
use windows::Foundation::TypedEventHandler;
use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_GRAYTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW,
    COLOR_WINDOWTEXT, GetSysColor, SYS_COLOR_INDEX,
};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED,
};
use windows::core::w;

/// Any thread.
pub fn read() -> Contrast {
    let high = high_contrast();
    let settings = UISettings::new().ok();
    Contrast {
        high,
        colours: high.then(colours),
        text_scale: text_scale(settings.as_ref()),
        accent: settings
            .and_then(|s| s.GetColorValue(UIColorType::Accent).ok())
            .map(|c| [c.R, c.G, c.B]),
    }
}

pub(crate) fn high_contrast() -> bool {
    let mut setting = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        ..Default::default()
    };
    // SAFETY: the struct has the size it says.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            setting.cbSize,
            Some(std::ptr::from_mut(&mut setting).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_ok() && setting.dwFlags.contains(HCF_HIGHCONTRASTON)
}

fn colours() -> Colours {
    let colour = |index: SYS_COLOR_INDEX| {
        // SAFETY: takes no pointers.
        let [red, green, blue, _] = unsafe { GetSysColor(index) }.to_le_bytes();
        [red, green, blue]
    };
    Colours {
        window: colour(COLOR_WINDOW),
        window_text: colour(COLOR_WINDOWTEXT),
        highlight: colour(COLOR_HIGHLIGHT),
        highlight_text: colour(COLOR_HIGHLIGHTTEXT),
        grey_text: colour(COLOR_GRAYTEXT),
        hot_light: colour(COLOR_HOTLIGHT),
    }
}

fn text_scale(settings: Option<&UISettings>) -> f32 {
    match settings.and_then(|settings| settings.TextScaleFactor().ok()) {
        Some(factor) if (1.0..=2.25).contains(&factor) => factor as f32,
        _ => 1.0,
    }
}

/// Dropping it ends the watch.
pub struct Watch {
    text_size: Option<(UISettings, i64)>,
    accent: Option<(UISettings, i64)>,
    // Before the callback, which its messages lead to.
    _window: Window,
    _check: Rc<Callback>,
}

/// Call it on the main thread. The callback runs there too, from the message
/// loop.
pub fn watch(on_change: Box<dyn Fn(Contrast)>) -> Result<Watch, Error> {
    let check: Rc<Callback> = Rc::new(Box::new(on_difference(read, on_change)));
    let window = Window::create(w!("HoardlingContrast"), window_proc, &check)
        .map_err(|e| Error::Os(format!("cannot watch the contrast setting: {e}")))?;
    // WinRT may call on another thread. Only pass the window handle to it.
    let target = window.0.0 as usize;
    let handler = TypedEventHandler::new(move |_, _| {
        post_woke(HWND(target as *mut c_void));
        Ok(())
    });
    let settings = UISettings::new().ok();
    let text_size = settings.as_ref().and_then(|s| {
        s.TextScaleFactorChanged(&handler)
            .ok()
            .map(|token| (s.clone(), token))
    });
    let accent = settings.and_then(|s| s.ColorValuesChanged(&handler).ok().map(|token| (s, token)));
    Ok(Watch {
        text_size,
        accent,
        _window: window,
        _check: check,
    })
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some((settings, token)) = self.accent.take() {
            let _ = settings.RemoveColorValuesChanged(token);
        }
        if let Some((settings, token)) = self.text_size.take() {
            let _ = settings.RemoveTextScaleFactorChanged(token);
        }
    }
}

// Broadcasts are sent, not posted, so the check is put off to the message loop.
unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if matches!(
        message,
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED
    ) {
        post_woke(window);
    }
    // SAFETY: passes on what the system sent.
    unsafe { run_posted(window, message, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::tests::live::{exclusive, pump_until};
    use std::cell::RefCell;
    use std::time::Duration;
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SPI_SETHIGHCONTRAST, SPIF_SENDCHANGE};

    const LONG: Duration = Duration::from_secs(20);

    /// Puts the runner's setting back, also when the test fails.
    struct HighContrast(HIGHCONTRASTW);

    impl HighContrast {
        fn on() -> HighContrast {
            let mut before = HIGHCONTRASTW {
                cbSize: size_of::<HIGHCONTRASTW>() as u32,
                ..Default::default()
            };
            unsafe {
                SystemParametersInfoW(
                    SPI_GETHIGHCONTRAST,
                    before.cbSize,
                    Some(std::ptr::from_mut(&mut before).cast()),
                    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                )
            }
            .unwrap();
            let guard = HighContrast(before);
            let mut on = before;
            on.dwFlags |= HCF_HIGHCONTRASTON;
            set(on);
            guard
        }
    }

    impl Drop for HighContrast {
        fn drop(&mut self) {
            set(self.0);
        }
    }

    fn set(mut setting: HIGHCONTRASTW) {
        let result = unsafe {
            SystemParametersInfoW(
                SPI_SETHIGHCONTRAST,
                setting.cbSize,
                Some(std::ptr::from_mut(&mut setting).cast()),
                SPIF_SENDCHANGE,
            )
        };
        // No panic: this also runs while a failed test unwinds.
        if let Err(error) = result {
            eprintln!("cannot set high contrast: {error}");
        }
    }

    #[test]
    fn high_contrast_is_followed() {
        // It would stay on if the test were killed, which nobody wants on their own computer.
        if std::env::var_os("CI").is_none() {
            return;
        }
        let _lock = exclusive();
        assert!(!high_contrast(), "the machine is already in high contrast");
        assert_eq!(read().colours, None);
        let seen: Rc<RefCell<Vec<Contrast>>> = Rc::default();
        let inner = seen.clone();
        let _watch = watch(Box::new(move |state| inner.borrow_mut().push(state))).unwrap();
        let high = || seen.borrow().last().is_some_and(|state| state.high);
        {
            let _on = HighContrast::on();
            pump_until(LONG, high);
            assert!(high(), "{:?}", seen.borrow());
            assert!(read().colours.is_some());
        }
        pump_until(LONG, || !high());
        assert!(!high(), "{:?}", seen.borrow());
        assert!(!high_contrast());
    }

    #[test]
    fn a_setting_that_stayed_the_same_is_not_reported() {
        let _lock = exclusive();
        let seen: Rc<RefCell<Vec<Contrast>>> = Rc::default();
        let inner = seen.clone();
        let watch = watch(Box::new(move |state| inner.borrow_mut().push(state))).unwrap();
        let window = watch._window.0;
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::SendMessageW(
                window,
                WM_SETTINGCHANGE,
                None,
                None,
            )
        };
        pump_until(Duration::from_millis(200), || false);
        assert!(seen.borrow().is_empty(), "{:?}", seen.borrow());
        // The registration for the text size has to work, or changes come late.
        assert!(watch.text_size.is_some());
        drop(watch);
        assert!(!unsafe { IsWindow(Some(window)) }.as_bool());
    }

    #[test]
    fn the_text_scale_is_one_without_an_answer() {
        assert_eq!(text_scale(None), 1.0);
        assert!((1.0..=2.25).contains(&read().text_scale));
    }
}
