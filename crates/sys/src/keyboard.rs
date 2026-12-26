//! What the system knows about keys.

/// The virtual key code of a key, by its place on the keyboard. It moves with the layout that is on.
/// Only Windows has such codes.
#[cfg(windows)]
pub fn virtual_key(scancode: u32) -> Option<u16> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW,
    };
    // SAFETY: plain queries, for the layout of this thread.
    let key = unsafe {
        let layout = GetKeyboardLayout(0);
        MapVirtualKeyExW(scancode, MAPVK_VSC_TO_VK_EX, Some(layout))
    };
    u16::try_from(key).ok().filter(|key| *key != 0)
}

#[cfg(not(windows))]
pub fn virtual_key(_scancode: u32) -> Option<u16> {
    None
}

/// The sign on a key: on Windows on the one with this code, on macOS on the one where a US keyboard has
/// `key`, and there on the main thread only.
#[cfg(windows)]
pub fn printed(_key: char, virtual_key: u16) -> Option<char> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardLayout, MAPVK_VK_TO_CHAR, MapVirtualKeyExW,
    };
    // SAFETY: plain queries, for the layout of this thread.
    let sign = unsafe {
        let layout = GetKeyboardLayout(0);
        MapVirtualKeyExW(virtual_key.into(), MAPVK_VK_TO_CHAR, Some(layout))
    };
    // The top bit says that it is a dead key.
    char::from_u32(sign & 0x7fff_ffff).filter(|sign| *sign != '\0')
}

#[cfg(target_os = "macos")]
pub fn printed(key: char, _virtual_key: u16) -> Option<char> {
    crate::macos::paste::printed(key)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub fn printed(_key: char, _virtual_key: u16) -> Option<char> {
    None
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn keys_have_a_code_on_every_layout() {
        // Escape, Enter and the right Ctrl key are where they are on every keyboard.
        for (scancode, code) in [(0x01, 0x1b), (0x1c, 0x0d), (0xe01d, 0xa3)] {
            assert_eq!(virtual_key(scancode), Some(code), "{scancode:#x}");
        }
        assert_eq!(virtual_key(0xffff), None);
    }

    #[test]
    fn a_key_that_writes_has_a_sign() {
        assert!(printed('e', 0x45).is_some());
        // Shift.
        assert_eq!(printed('e', 0x10), None);
    }
}
