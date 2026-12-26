//! Keys as winit reports them, before Slint sees them. The recorder needs every one of them, and the
//! window has to know which key it was and not only what it types.

use crate::hotkeys::{PUNCTUATION, Press};
use crate::keymap::global_hotkey;
use crate::view::View;
use hoardling_sys::keyboard::virtual_key;
use slint::winit_030::winit::event::{KeyEvent, WindowEvent};
use slint::winit_030::winit::keyboard::{Key, ModifiersState, PhysicalKey};
use slint::winit_030::winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
use slint::winit_030::winit::platform::scancode::PhysicalKeyExtScancode;
use slint::winit_030::{EventResult, WinitWindowAccessor};
use std::rc::Rc;

/// What the recorder gets.
#[derive(Debug, Clone, Copy)]
pub enum Stroke<'a> {
    Down {
        press: Press<'a>,
        /// The key is held, and may have been since before the recorder opened.
        repeat: bool,
    },
    /// With the `code` of its press.
    Up(&'a str),
}

/// A press that can be kept.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Pressed {
    code: String,
    virtual_key: Option<u16>,
    typed: String,
    ctrl: bool,
    alt: bool,
    shift: bool,
    meta: bool,
}

impl From<Press<'_>> for Pressed {
    fn from(press: Press) -> Pressed {
        Pressed {
            code: press.code.into(),
            virtual_key: press.virtual_key,
            typed: press.typed.into(),
            ctrl: press.ctrl,
            alt: press.alt,
            shift: press.shift,
            meta: press.meta,
        }
    }
}

impl Pressed {
    pub(crate) fn press(&self) -> Press<'_> {
        Press {
            code: &self.code,
            virtual_key: self.virtual_key,
            typed: &self.typed,
            ctrl: self.ctrl,
            alt: self.alt,
            shift: self.shift,
            meta: self.meta,
        }
    }

    /// The press of a hotkey, which the system reports only by its number.
    pub(crate) fn of_hotkey(chord: &str) -> Option<Pressed> {
        let chord = global_hotkey(chord).ok()?.chord;
        let (held, key) = chord.rsplit_once('+').unwrap_or(("", &chord));
        let holds = |name| held.split('+').any(|part| part == name);
        Some(Pressed {
            code: code_of(key),
            ctrl: holds("Ctrl"),
            alt: holds("Alt"),
            shift: holds("Shift"),
            meta: holds("Cmd"),
            ..Pressed::default()
        })
    }

    fn of(event: &KeyEvent, code: &str, held: ModifiersState) -> Pressed {
        let typed = match event.key_without_modifiers() {
            Key::Character(text) => text.to_string(),
            Key::Dead(Some(sign)) => sign.into(),
            _ => String::new(),
        };
        // Some systems report the change of the modifiers only after the key that made it. AltGr is no
        // Alt, except on macOS.
        let is =
            |name: &str| code.strip_suffix("Left").or(code.strip_suffix("Right")) == Some(name);
        let is_alt = code == "AltLeft" || (cfg!(target_os = "macos") && code == "AltRight");
        Pressed {
            code: code.into(),
            virtual_key: event.physical_key.to_scancode().and_then(virtual_key),
            typed,
            ctrl: held.control_key() || is("Control"),
            alt: held.alt_key() || is_alt,
            shift: held.shift_key() || is("Shift"),
            meta: held.super_key() || is("Super"),
        }
    }
}

/// The physical key with this name in the settings.
fn code_of(key: &str) -> String {
    let sign = PUNCTUATION.iter().find(|(_, name, _)| *name == key);
    if let Some((code, ..)) = sign {
        return code.to_string();
    }
    let first = key.chars().next().unwrap_or_default();
    match key.strip_prefix("Num") {
        _ if key.len() == 1 && first.is_ascii_digit() => format!("Digit{key}"),
        _ if key.len() == 1 => format!("Key{key}"),
        Some(pad) if pad != "lock" => {
            let (first, rest) = pad.split_at(1);
            format!("Numpad{}{rest}", first.to_uppercase())
        }
        _ if ["Up", "Down", "Left", "Right"].contains(&key) => format!("Arrow{key}"),
        _ => key.to_string(),
    }
}

/// Starts to hear what happens to the window. There can be only one such function for a window, so
/// whatever else needs these events gets them from here.
pub(crate) fn listen(view: &Rc<View>, window: &slint::Window) {
    let view = Rc::downgrade(view);
    let mut held = ModifiersState::empty();
    window.on_winit_window_event(move |_, event| {
        let Some(view) = view.upgrade() else {
            return EventResult::Propagate;
        };
        view.forget_press();
        let taken = match event {
            WindowEvent::ModifiersChanged(now) => {
                held = now.state();
                false
            }
            WindowEvent::Focused(has) => {
                view.on_focus(*has);
                false
            }
            // The synthetic ones are for keys that were down before the window had the focus.
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => on_key(&view, event, held),
            _ => false,
        };
        if taken {
            EventResult::PreventDefault
        } else {
            EventResult::Propagate
        }
    });
}

fn on_key(view: &Rc<View>, event: &KeyEvent, held: ModifiersState) -> bool {
    let code = match event.physical_key {
        PhysicalKey::Code(code) => format!("{code:?}"),
        PhysicalKey::Unidentified(_) => String::new(),
    };
    let is_down = event.state.is_pressed();
    // Windows reports this one only when it goes up.
    let was_down = cfg!(windows) && !is_down && code == "PrintScreen";
    let pressed = (is_down || was_down).then(|| Pressed::of(event, &code, held));
    let taken = pressed.is_some_and(|pressed| view.on_press(pressed.press(), event.repeat));
    if is_down {
        return taken;
    }
    view.on_release(&code) || taken
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hotkeys::record;

    #[test]
    fn a_hotkey_counts_as_its_keys_in_the_recorder() {
        let keys = "A Z 0 9 ; = , - . / ` [ \\ ] ' F1 F24 Num0 Num9 Numadd Numdecimal Numdivide \
                    Nummultiply Numsubtract Up Down Left Right Home End PageUp PageDown Insert Delete \
                    Backspace Space Tab Enter Escape Pause Printscreen Scrolllock";
        for key in keys.split_whitespace() {
            for held in ["Ctrl+", "Ctrl+Alt+Shift+Cmd+"] {
                let chord = global_hotkey(&format!("{held}{key}")).unwrap().chord;
                let pressed = Pressed::of_hotkey(&chord).unwrap();
                let recorded = record(pressed.press()).unwrap();
                assert_eq!(recorded.unwrap().chord, chord);
            }
        }
        assert_eq!(Pressed::of_hotkey("Win+V").unwrap().code, "KeyV");
        assert_eq!(Pressed::of_hotkey("nothing"), None);
    }
}
