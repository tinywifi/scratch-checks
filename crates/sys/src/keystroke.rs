use crate::{Blocked, Error};
use std::fmt;
use std::time::Duration;

/// What came of asking the remembered app to copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Copied {
    Changed,
    /// The keystroke was sent, but nothing new was on the clipboard in time.
    Nothing,
    NotSent(Blocked),
}

/// One key and the modifiers held around it, such as Ctrl+Shift+V.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keystroke {
    // In the order of `MODIFIERS`.
    modifiers: [bool; 4],
    key: Key,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Key {
    Ctrl,
    Alt,
    Shift,
    Cmd,
    /// In lower case: the character the key types without Shift.
    Char(char),
    /// From 1 to 24.
    Function(u8),
    Enter,
    Escape,
    Tab,
    Space,
    Backspace,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Left,
    Right,
    Up,
    Down,
}

const MODIFIERS: [Key; 4] = [Key::Ctrl, Key::Alt, Key::Shift, Key::Cmd];
const MODIFIER_NAMES: [&str; 4] = ["Ctrl", "Alt", "Shift", "Cmd"];

/// The message says what to change in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseError {}

impl Keystroke {
    pub(crate) const PASTE: Keystroke = Keystroke {
        modifiers: if cfg!(target_os = "macos") {
            [false, false, false, true]
        } else {
            [true, false, false, false]
        },
        key: Key::Char('v'),
    };

    /// Takes the names the settings use for shortcuts, in any order and case.
    pub fn parse(text: &str) -> Result<Keystroke, ParseError> {
        let text = text.trim();
        let mut modifiers = [false; 4];
        // A plus sign separates the names, so as a key it can only come last.
        let (names, mut key) = match text.strip_suffix("++") {
            Some(names) => (names, Some(Key::Char('+'))),
            None if text == "+" => {
                let key = Key::Char('+');
                return Ok(Keystroke { modifiers, key });
            }
            None => (text, None),
        };
        for name in names.split('+').map(str::trim) {
            if name.is_empty() {
                return Err(ParseError(format!(
                    "\"{text}\" is incomplete; write a keystroke such as Ctrl+Shift+V"
                )));
            }
            match key_named(name)? {
                found if let Some(at) = MODIFIERS.iter().position(|m| *m == found) => {
                    if modifiers[at] {
                        let modifier = MODIFIER_NAMES[at];
                        return Err(ParseError(format!(
                            "\"{text}\" has {modifier} more than once; keep one"
                        )));
                    }
                    modifiers[at] = true;
                }
                found if key.is_none() => key = Some(found),
                _ => {
                    return Err(ParseError(format!(
                        "\"{text}\" has more than one key; write each keystroke on its own"
                    )));
                }
            }
        }
        match key {
            Some(key) => Ok(Keystroke { modifiers, key }),
            None => Err(ParseError(format!(
                "\"{text}\" has no key to press; add one, as in {text}+V"
            ))),
        }
    }

    /// Each step is a key and whether it goes up.
    pub(crate) fn steps(self) -> Vec<(Key, bool)> {
        let modifiers = MODIFIERS.into_iter().zip(self.modifiers);
        let mut keys: Vec<Key> = modifiers.filter(|(_, on)| *on).map(|(m, _)| m).collect();
        keys.push(self.key);
        let downs = keys.iter().map(|key| (*key, false));
        let ups = keys.iter().rev().map(|key| (*key, true));
        downs.chain(ups).collect()
    }
}

fn key_named(name: &str) -> Result<Key, ParseError> {
    let lower = name.to_lowercase();
    Ok(match lower.as_str() {
        "ctrl" | "control" => Key::Ctrl,
        "alt" | "option" | "opt" => Key::Alt,
        "shift" => Key::Shift,
        "cmd" | "command" | "meta" | "super" | "win" => Key::Cmd,
        "enter" | "return" => Key::Enter,
        "escape" | "esc" => Key::Escape,
        "tab" => Key::Tab,
        "space" | "spacebar" => Key::Space,
        "backspace" => Key::Backspace,
        "insert" | "ins" => Key::Insert,
        "delete" | "del" => Key::Delete,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        "left" => Key::Left,
        "right" => Key::Right,
        "up" => Key::Up,
        "down" => Key::Down,
        other => {
            let key = function_key(other).or_else(|| character(other));
            return key.ok_or_else(|| {
                ParseError(format!(
                    "\"{name}\" is not a key; use a letter, a digit, F1 to F24 \
                     or a name such as Insert or PageDown"
                ))
            });
        }
    })
}

fn function_key(lower: &str) -> Option<Key> {
    let number = lower.strip_prefix('f')?.parse().ok()?;
    (1..=24).contains(&number).then_some(Key::Function(number))
}

fn character(lower: &str) -> Option<Key> {
    let mut chars = lower.chars();
    let c = chars.next().filter(|c| !c.is_control())?;
    chars.next().is_none().then_some(Key::Char(c))
}

/// Keys that a program's own documentation gives for its terminal window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Suggestion {
    /// The name of its file, for an `AppList`.
    pub app: &'static str,
    pub paste: &'static str,
    /// `None` when the program documents no key, because selecting text copies it.
    pub copy: Option<&'static str>,
}

/// Starting values only; what the user sets for an app comes first.
pub const SUGGESTIONS: &[Suggestion] = &[
    Suggestion {
        app: "putty.exe",
        paste: "Shift+Insert",
        copy: Some("Ctrl+Insert"),
    },
    Suggestion {
        app: "mintty.exe",
        paste: "Shift+Insert",
        copy: Some("Ctrl+Insert"),
    },
    Suggestion {
        app: "MobaXterm.exe",
        paste: "Shift+Insert",
        copy: None,
    },
    Suggestion {
        app: "alacritty.exe",
        paste: "Ctrl+Shift+V",
        copy: Some("Ctrl+Shift+C"),
    },
    Suggestion {
        app: "wezterm-gui.exe",
        paste: "Ctrl+Shift+V",
        copy: Some("Ctrl+Shift+C"),
    },
];

const COPY_POLL: Duration = Duration::from_millis(10);
const COPY_POLLS: u32 = 100;

/// Waits about a second at most.
pub(crate) fn wait_for_copy(arrived: impl Fn() -> bool, pause: impl Fn(Duration)) -> Copied {
    for _ in 0..COPY_POLLS {
        pause(COPY_POLL);
        if arrived() {
            return Copied::Changed;
        }
    }
    Copied::Nothing
}

/// Whether these keys may go to the window that is in front. Enter could answer a
/// dialog that nobody has read, so it is only for the window that was remembered,
/// and for none if one of the two is not known.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn may_get<W: PartialEq>(
    keystrokes: &[Keystroke],
    remembered: Option<&W>,
    in_front: impl FnOnce() -> Option<W>,
) -> bool {
    let has_enter = keystrokes.iter().any(|stroke| stroke.key == Key::Enter);
    !has_enter || remembered.is_some_and(|window| in_front().as_ref() == Some(window))
}

pub(crate) fn no_key_types(c: char) -> Error {
    Error::Keys(format!(
        "no key on this keyboard layout types \"{c}\" without Shift or AltGr; \
         use Shift and the key it is printed on, or another key"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn steps_of(text: &str) -> Vec<(Key, bool)> {
        Keystroke::parse(text).expect(text).steps()
    }

    fn key_of(text: &str) -> Key {
        Keystroke::parse(text).expect(text).key
    }

    fn complaint(text: &str) -> String {
        Keystroke::parse(text).expect_err(text).to_string()
    }

    #[test]
    fn enter_is_only_for_the_window_that_was_remembered() {
        let may = |texts: &[&str], remembered: Option<u8>, now| {
            let keys: Vec<_> = texts.iter().map(|t| Keystroke::parse(t).unwrap()).collect();
            may_get(&keys, remembered.as_ref(), || now)
        };
        assert!(may(&["Enter"], Some(1), Some(1)));
        // A dialog, one that is not known, and a target whose window was not known.
        for (remembered, now) in [(Some(1), Some(2)), (Some(1), None), (None, Some(1))] {
            assert!(!may(&["Enter"], remembered, now));
            assert!(!may(&["Cmd+V", "Shift+Enter"], remembered, now));
            assert!(may(&["Cmd+V"], remembered, now));
        }
        assert!(!may(&["Enter"], None, None));
    }

    #[test]
    fn nobody_is_asked_for_the_window_without_enter() {
        let ask = || -> Option<u8> { panic!("asked") };
        assert!(may_get(&[Keystroke::PASTE], Some(&1), ask));
    }

    #[test]
    fn a_chord_goes_down_in_order_and_up_in_reverse() {
        assert_eq!(
            steps_of("Ctrl+Shift+V"),
            [
                (Key::Ctrl, false),
                (Key::Shift, false),
                (Key::Char('v'), false),
                (Key::Char('v'), true),
                (Key::Shift, true),
                (Key::Ctrl, true),
            ]
        );
    }

    #[test]
    fn a_key_alone_is_two_steps() {
        assert_eq!(
            steps_of("F5"),
            [(Key::Function(5), false), (Key::Function(5), true)]
        );
    }

    #[test]
    fn case_order_and_spaces_do_not_matter() {
        let expected = Keystroke::parse("Ctrl+Shift+V");
        assert!(expected.is_ok());
        for same in ["shift+CTRL+v", " Ctrl + Shift + V ", "control+shift+V"] {
            assert_eq!(Keystroke::parse(same), expected, "{same}");
        }
    }

    #[test]
    fn modifier_names_of_the_keymap_are_known() {
        for (names, key) in [
            (&["Ctrl", "Control"][..], Key::Ctrl),
            (&["Alt", "Option", "Opt"], Key::Alt),
            (&["Shift"], Key::Shift),
            (&["Cmd", "Command", "Meta", "Super", "Win"], Key::Cmd),
        ] {
            for name in names {
                assert_eq!(steps_of(&format!("{name}+V"))[0], (key, false), "{name}");
            }
        }
    }

    #[test]
    fn key_names_of_the_keymap_are_known() {
        for (text, key) in [
            ("Enter", Key::Enter),
            ("return", Key::Enter),
            ("Escape", Key::Escape),
            ("esc", Key::Escape),
            ("Delete", Key::Delete),
            ("del", Key::Delete),
            ("PageUp", Key::PageUp),
            ("pgup", Key::PageUp),
            ("PageDown", Key::PageDown),
            ("pgdn", Key::PageDown),
            ("Space", Key::Space),
            ("spacebar", Key::Space),
            ("Home", Key::Home),
            ("End", Key::End),
            ("Up", Key::Up),
            ("Down", Key::Down),
            ("Left", Key::Left),
            ("Right", Key::Right),
            ("Tab", Key::Tab),
            ("Backspace", Key::Backspace),
            ("Insert", Key::Insert),
            ("ins", Key::Insert),
            ("F1", Key::Function(1)),
            ("f24", Key::Function(24)),
            ("F", Key::Char('f')),
            ("7", Key::Char('7')),
            (";", Key::Char(';')),
            ("É", Key::Char('é')),
        ] {
            assert_eq!(key_of(text), key, "{text}");
            assert_eq!(key_of(&format!("Ctrl+{text}")), key, "Ctrl+{text}");
        }
    }

    #[test]
    fn plus_can_be_the_key() {
        assert_eq!(key_of("+"), Key::Char('+'));
        assert_eq!(
            steps_of("Ctrl++")[..2],
            [(Key::Ctrl, false), (Key::Char('+'), false)]
        );
    }

    #[test]
    fn a_chord_without_a_key_is_refused() {
        for text in ["Ctrl", "Ctrl+Shift"] {
            assert!(complaint(text).contains("no key"), "{text}");
        }
        for text in ["", "  ", "Ctrl+", "+V", "Ctrl+ +V", "++", "Ctrl+++"] {
            assert!(complaint(text).contains("such as Ctrl+Shift+V"), "{text}");
        }
    }

    #[test]
    fn a_repeated_modifier_is_named() {
        assert!(complaint("Ctrl+Shift+Control+V").contains("Ctrl more than once"));
        assert!(complaint("Cmd+Win+V").contains("Cmd more than once"));
    }

    #[test]
    fn two_keys_in_one_chord_are_refused() {
        let message = complaint("Ctrl+A+B");
        assert!(message.contains("more than one key"), "{message}");
    }

    #[test]
    fn unknown_names_are_quoted_back() {
        for (text, name) in [
            ("Ctrl+Foo", "\"Foo\""),
            ("Hyper+V", "\"Hyper\""),
            ("F0", "\"F0\""),
            ("F25", "\"F25\""),
            ("Ctrl+\u{7}", "not a key"),
        ] {
            assert!(complaint(text).contains(name), "{text}");
        }
    }

    #[test]
    fn the_default_paste_is_the_usual_one() {
        let text = if cfg!(target_os = "macos") {
            "Cmd+V"
        } else {
            "Ctrl+V"
        };
        assert_eq!(Keystroke::parse(text), Ok(Keystroke::PASTE));
    }

    #[test]
    fn suggestions_can_be_parsed_and_name_each_app_once() {
        assert!(!SUGGESTIONS.is_empty());
        for (at, suggestion) in SUGGESTIONS.iter().enumerate() {
            for text in [Some(suggestion.paste), suggestion.copy]
                .into_iter()
                .flatten()
            {
                assert!(Keystroke::parse(text).is_ok(), "{}: {text}", suggestion.app);
            }
            assert!(
                SUGGESTIONS[..at]
                    .iter()
                    .all(|other| !other.app.eq_ignore_ascii_case(suggestion.app)),
                "{} is there twice",
                suggestion.app
            );
        }
    }

    #[test]
    fn a_copy_is_seen_as_soon_as_it_arrives() {
        let polls = Cell::new(0);
        let result = wait_for_copy(|| polls.get() == 3, |_| polls.set(polls.get() + 1));
        assert_eq!(result, Copied::Changed);
        assert_eq!(polls.get(), 3);
    }

    #[test]
    fn waiting_for_a_copy_ends_after_a_second() {
        let waited = Cell::new(Duration::ZERO);
        let result = wait_for_copy(|| false, |time| waited.set(waited.get() + time));
        assert_eq!(result, Copied::Nothing);
        assert_eq!(waited.get(), Duration::from_secs(1));
    }
}
