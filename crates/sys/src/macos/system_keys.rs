use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use std::ptr::NonNull;

type Shortcut = CFDictionary<CFString, CFType>;

// The keys that Apple's own shortcuts use, with their virtual key codes.
// shortcut: a system shortcut that the user moved to another key is not
// recognised. List every key here if somebody runs into that.
const KEYS: [(Code, i64); 27] = [
    (Code::Space, 49),
    (Code::Tab, 48),
    (Code::Escape, 53),
    (Code::Backquote, 50),
    (Code::Slash, 44),
    (Code::Comma, 43),
    (Code::KeyD, 2),
    (Code::KeyQ, 12),
    (Code::Digit1, 18),
    (Code::Digit2, 19),
    (Code::Digit3, 20),
    (Code::Digit4, 21),
    (Code::Digit5, 23),
    (Code::Digit6, 22),
    (Code::ArrowLeft, 123),
    (Code::ArrowRight, 124),
    (Code::ArrowDown, 125),
    (Code::ArrowUp, 126),
    (Code::F1, 122),
    (Code::F2, 120),
    (Code::F3, 99),
    (Code::F4, 118),
    (Code::F5, 96),
    (Code::F6, 97),
    (Code::F7, 98),
    (Code::F8, 100),
    (Code::F11, 103),
];

// Carbon's bits for the four modifiers. The list has others too, such as Fn.
const COMMAND: i64 = 0x100;
const SHIFT: i64 = 0x200;
const OPTION: i64 = 0x800;
const CONTROL: i64 = 0x1000;

/// Whether a shortcut from the Keyboard settings uses these keys. The system
/// then takes the key press, although registering the hotkey succeeds.
pub(crate) fn is_reserved(hotkey: &HotKey) -> bool {
    let Some((_, code)) = KEYS.iter().find(|(key, _)| *key == hotkey.key) else {
        return false;
    };
    let wanted = (*code, modifier_bits(hotkey.mods));
    system_shortcuts().contains(&wanted)
}

fn modifier_bits(mods: Modifiers) -> i64 {
    [
        (Modifiers::META, COMMAND),
        (Modifiers::SHIFT, SHIFT),
        (Modifiers::ALT, OPTION),
        (Modifiers::CONTROL, CONTROL),
    ]
    .into_iter()
    .filter(|(modifier, _)| mods.contains(*modifier))
    .map(|(_, bit)| bit)
    .sum()
}

/// Key code and modifiers of each one that is switched on.
fn system_shortcuts() -> Vec<(i64, i64)> {
    let mut list = std::ptr::null_mut();
    // SAFETY: on success we own the array, whose documented content is
    // dictionaries with string keys.
    let list: CFRetained<CFArray<Shortcut>> = unsafe {
        if CopySymbolicHotKeys(&mut list) != 0 {
            return Vec::new();
        }
        let Some(list) = NonNull::new(list) else {
            return Vec::new();
        };
        CFRetained::from_raw(list)
    };
    list.iter().filter_map(|shortcut| read(&shortcut)).collect()
}

fn read(shortcut: &Shortcut) -> Option<(i64, i64)> {
    let value = |key: &'static str| shortcut.get(&CFString::from_static_str(key));
    let number = |key| value(key)?.downcast_ref::<CFNumber>()?.as_i64();
    let enabled = value("kHISymbolicHotKeyEnabled")?;
    if !enabled.downcast_ref::<CFBoolean>()?.as_bool() {
        return None;
    }
    let mods = number("kHISymbolicHotKeyModifiers")?;
    Some((
        number("kHISymbolicHotKeyCode")?,
        mods & (COMMAND | SHIFT | OPTION | CONTROL),
    ))
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn CopySymbolicHotKeys(list: *mut *mut CFArray<Shortcut>) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_of_the_system_is_reserved() {
        let shortcuts = system_shortcuts();
        assert!(!shortcuts.is_empty());
        // Whichever ones are on here, the ones on keys we list are found.
        let known: Vec<_> = shortcuts
            .iter()
            .filter_map(|(code, mods)| {
                let (key, _) = KEYS.iter().find(|(_, known)| known == code)?;
                let mut wanted = Modifiers::empty();
                wanted.set(Modifiers::META, mods & COMMAND != 0);
                wanted.set(Modifiers::SHIFT, mods & SHIFT != 0);
                wanted.set(Modifiers::ALT, mods & OPTION != 0);
                wanted.set(Modifiers::CONTROL, mods & CONTROL != 0);
                Some(HotKey::new(Some(wanted), *key))
            })
            .collect();
        println!("{} of {} are on listed keys", known.len(), shortcuts.len());
        assert!(!known.is_empty());
        assert!(known.iter().all(is_reserved));

        let ours = HotKey::new(Some(Modifiers::ALT | Modifiers::SHIFT), Code::KeyV);
        assert!(!is_reserved(&ours));
    }
}
