use crate::help;
use crate::hotkeys;
use crate::settings::Stored;
use slint::language::KeyboardModifiers;
use slint::platform::Key;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use toml_edit::{InlineTable, Value};

const MAC: bool = cfg!(target_os = "macos");

const DEFAULTS: [(&str, &str); 29] = [
    ("paste", "Enter"),
    ("paste-plain", "Shift+Enter"),
    ("delete", "Delete"),
    ("undo-delete", if MAC { "Cmd+Z" } else { "Ctrl+Z" }),
    ("clear", "Escape"),
    ("up", "Up"),
    ("down", "Down"),
    ("page-up", "PageUp"),
    ("page-down", "PageDown"),
    // Home and End alone belong to the search field.
    ("first", if MAC { "Cmd+Up" } else { "Ctrl+Home" }),
    ("last", if MAC { "Cmd+Down" } else { "Ctrl+End" }),
    ("extend-up", "Shift+Up"),
    ("extend-down", "Shift+Down"),
    ("scroll-up", "Alt+Up"),
    ("scroll-down", "Alt+Down"),
    ("scroll-page-up", "Alt+PageUp"),
    ("scroll-page-down", "Alt+PageDown"),
    ("preview", if MAC { "Cmd+P" } else { "Ctrl+P" }),
    ("keep", if MAC { "Cmd+K" } else { "Ctrl+K" }),
    ("settings", if MAC { "Cmd+," } else { "Ctrl+," }),
    ("paste-row:1", if MAC { "Cmd+1" } else { "Ctrl+1" }),
    ("paste-row:2", if MAC { "Cmd+2" } else { "Ctrl+2" }),
    ("paste-row:3", if MAC { "Cmd+3" } else { "Ctrl+3" }),
    ("paste-row:4", if MAC { "Cmd+4" } else { "Ctrl+4" }),
    ("paste-row:5", if MAC { "Cmd+5" } else { "Ctrl+5" }),
    ("paste-row:6", if MAC { "Cmd+6" } else { "Ctrl+6" }),
    ("paste-row:7", if MAC { "Cmd+7" } else { "Ctrl+7" }),
    ("paste-row:8", if MAC { "Cmd+8" } else { "Ctrl+8" }),
    ("paste-row:9", if MAC { "Cmd+9" } else { "Ctrl+9" }),
];

/// The keys of the window, by command id. What follows a colon in an id says which one, as in
/// `buffer-copy:2`.
#[derive(Debug, Clone, PartialEq)]
pub struct Keymap {
    // A command that lost its default key stays here with an empty chord.
    bindings: BTreeMap<String, String>,
}

impl Default for Keymap {
    fn default() -> Self {
        let bindings = DEFAULTS.map(|(id, chord)| (id.to_string(), chord.to_string()));
        Keymap {
            bindings: bindings.into(),
        }
    }
}

impl Keymap {
    pub fn command(&self, chord: &str) -> Option<&str> {
        self.commands_on(&normalize(chord)?).first().copied()
    }

    /// The command for a key press in the window, given the way Slint reports it.
    pub fn pressed(&self, text: &str, held: &KeyboardModifiers) -> Option<&str> {
        let on = |held: &KeyboardModifiers| {
            let ids = self.commands_on(&pressed_chord(text, held)?);
            ids.first().copied()
        };
        let digit = text.starts_with(|c: char| c.is_ascii_digit());
        on(held).or_else(|| {
            // Shift gives a digit only on a keyboard that needs it for one, as the French one does.
            let mut held = *held;
            let needed = digit && std::mem::take(&mut held.shift);
            needed.then(|| on(&held)).flatten()
        })
    }

    /// The command of a key press in the window.
    pub fn on_press(&self, press: hotkeys::Press) -> Option<&str> {
        self.command(&hotkeys::window_chord(press)?)
    }

    /// Empty when the command has no key.
    pub fn chord(&self, id: &str) -> &str {
        self.bindings.get(id).map_or("", String::as_str)
    }

    /// Any id is taken, also one that only a newer version knows. `None` takes the key away.
    pub fn bind(&mut self, id: &str, chord: Option<&str>) -> Result<(), String> {
        let chord = match chord {
            Some(text) => normalize(text).ok_or_else(|| {
                format!("“{text}” is not a key combination; write it like Ctrl+Shift+V")
            })?,
            None => String::new(),
        };
        match bar(id, &chord) {
            Some(Bar::Typing) => {
                return Err(format!(
                    "{chord} is needed for typing; hold Ctrl, Alt or Cmd with it"
                ));
            }
            Some(Bar::Editing) => {
                return Err(format!("{chord} is needed for typing; choose another key"));
            }
            Some(Bar::Enter) => return Err(format!("{chord} only pastes, copies or opens")),
            Some(Bar::Reserved) => return Err(format!("{chord} is reserved by the system")),
            None => {}
        }
        if chord.is_empty() && default_chord(id).is_none() {
            self.bindings.remove(id);
        } else {
            self.bindings.insert(id.to_string(), chord);
        }
        Ok(())
    }

    /// Binds `chord` and takes it from every other command, which are returned. Nothing changes
    /// if it cannot be bound.
    pub(crate) fn take_over(&mut self, id: &str, chord: &str) -> Result<Vec<String>, String> {
        self.bind(id, Some(chord))?;
        let others: Vec<String> = self
            .commands_on(self.chord(id))
            .into_iter()
            .filter(|other| *other != id)
            .map(str::to_string)
            .collect();
        for other in &others {
            self.bind(other, None)?;
        }
        Ok(others)
    }

    /// Keys with more than one command. The first command named is the one that runs: a key that
    /// someone chose goes before a default, also before one that a later version adds.
    pub fn conflicts(&self) -> Vec<(String, Vec<String>)> {
        let chords: BTreeSet<&String> = self.bindings.values().filter(|c| !c.is_empty()).collect();
        let mut found = Vec::new();
        for chord in chords {
            let ids = self.commands_on(chord);
            if ids.len() > 1 {
                let ids = ids.into_iter().map(str::to_string).collect();
                found.push((chord.clone(), ids));
            }
        }
        found
    }

    /// Ids with a key that are no command in this version.
    pub fn unknown(&self) -> Vec<&str> {
        let ids = self.bindings.keys().map(String::as_str);
        ids.filter(|id| help::entry(split(id).0).is_none())
            .collect()
    }

    pub(crate) fn warnings(&self) -> Vec<String> {
        let conflicts = self.conflicts().into_iter();
        let mut found: Vec<String> = conflicts
            .map(|(chord, ids)| format!("{chord} is bound to {}", ids.join(" and ")))
            .collect();
        for id in self.unknown() {
            found.push(format!(
                "{} is bound to {id}, which is not a command",
                self.chord(id)
            ));
        }
        found
    }

    fn commands_on(&self, chord: &str) -> Vec<&str> {
        let on_chord = self.bindings.iter().filter(|(_, c)| *c == chord);
        let mut ids: Vec<&str> = on_chord.map(|(id, _)| id.as_str()).collect();
        ids.sort_by_key(|id| default_chord(id) == Some(chord));
        ids
    }
}

fn default_chord(id: &str) -> Option<&'static str> {
    let found = DEFAULTS.iter().find(|(known, _)| *known == id);
    found.map(|(_, chord)| *chord)
}

fn pressed_chord(text: &str, held: &KeyboardModifiers) -> Option<String> {
    let mut chars = text.chars();
    let (Some(pressed), None) = (chars.next(), chars.next()) else {
        return None;
    };
    let named = [
        (Key::Return, "Enter"),
        (Key::Escape, "Escape"),
        (Key::Delete, "Delete"),
        (Key::Backspace, "Backspace"),
        (Key::Tab, "Tab"),
        (Key::Backtab, "Tab"),
        (Key::Space, "Space"),
        (Key::Insert, "Insert"),
        (Key::UpArrow, "Up"),
        (Key::DownArrow, "Down"),
        (Key::LeftArrow, "Left"),
        (Key::RightArrow, "Right"),
        (Key::Home, "Home"),
        (Key::End, "End"),
        (Key::PageUp, "PageUp"),
        (Key::PageDown, "PageDown"),
        (Key::Pause, "Pause"),
        (Key::ScrollLock, "Scrolllock"),
        (Key::Menu, "Menu"),
    ];
    let f1 = u32::from(char::from(Key::F1));
    let key = match named.iter().find(|(key, _)| char::from(*key) == pressed) {
        Some((_, name)) => name.to_string(),
        None if (f1..f1 + 24).contains(&u32::from(pressed)) => {
            format!("F{}", u32::from(pressed) - f1 + 1)
        }
        // A modifier on its own, or a key without a name here.
        None if pressed.is_control() || ('\u{f700}'..='\u{f8ff}').contains(&pressed) => {
            return None;
        }
        None => pressed.to_uppercase().collect(),
    };
    // On macOS Slint says Control for Cmd, and Meta for Control.
    let (ctrl, cmd) = if MAC {
        (held.meta, held.control)
    } else {
        (held.control, held.meta)
    };
    let mods = [
        (ctrl, "Ctrl+"),
        (held.alt, "Alt+"),
        (held.shift, "Shift+"),
        (cmd, "Cmd+"),
    ];
    let mods = mods.iter().filter(|(on, _)| *on).map(|(_, name)| *name);
    Some(mods.collect::<String>() + key.as_str())
}

/// A chord with the names that are printed on the keyboard.
pub fn readable(chord: &str) -> String {
    let (held, key) = split_chord(chord);
    let held = if MAC {
        held.replace("Alt", "Option")
    } else {
        held.replace("Cmd", "Win")
    };
    let key = match key {
        "Escape" => "Esc",
        "PageUp" => "Page Up",
        "PageDown" => "Page Down",
        "Enter" if MAC => "Return",
        "Delete" if MAC => "Fn+Delete",
        _ => key,
    };
    held + key
}

/// A key that works in every app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalHotkey {
    pub chord: String,
    /// What it takes away from other apps, to show before it is set.
    pub warning: Option<Warning>,
}

/// Why a key cannot work in every app. It prints as the English sentence, without a full stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    NotACombination,
    NotAHotkeyKey,
    NumberPadEnter,
    /// Without a modifier the key is lost to every other app. `shown` is what a person reads.
    Needed {
        shown: String,
    },
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refused::NotACombination => "This is not a key combination; write it like Ctrl+Shift+V",
            Refused::NotAHotkeyKey => "This key cannot be used for a hotkey; choose another one",
            Refused::NumberPadEnter => {
                "Windows cannot tell Number pad Enter from Enter; choose another key"
            }
            Refused::Needed { shown } => {
                let held = if cfg!(target_os = "macos") {
                    "Control, Option or Command"
                } else {
                    "Ctrl, Alt or the Windows key"
                };
                return write!(
                    f,
                    "{shown} is needed in other apps; hold {held} with it, or use an F key"
                );
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Warning {
    Copies,
    AltGr,
    Shortcut,
    /// Only for a key of the window.
    Field,
}

impl Warning {
    pub fn sentence(self) -> &'static str {
        match self {
            Warning::Copies => {
                "Other apps use this key to copy, cut or paste, and will no longer get it."
            }
            Warning::AltGr => {
                "On many keyboards AltGr counts as Ctrl+Alt, so a character may become impossible to type."
            }
            Warning::Shortcut => "Other apps lose this shortcut while Hoardling runs.",
            Warning::Field => {
                "In a text field this key edits the text. Hoardling runs this command instead."
            }
        }
    }
}

/// Every key that is registered with the system has to pass this: the one for the window, and those
/// for commands, clips and groups.
pub fn global_hotkey(text: &str) -> Result<GlobalHotkey, Refused> {
    let chord = normalize(text).ok_or(Refused::NotACombination)?;
    let (held, key) = split_chord(&chord);
    if !can_be_registered(key) {
        return Err(Refused::NotAHotkeyKey);
    }
    // It is registered as the main Enter key there, which would then fire too.
    if cfg!(windows) && key == "Numenter" {
        return Err(Refused::NumberPadEnter);
    }
    let holds = |name: &str| held.split('+').any(|part| part == name);
    if !is_function_key(key) && !["Ctrl", "Alt", "Cmd"].into_iter().any(holds) {
        let shown = hotkeys::name(&chord, |_| None);
        return Err(Refused::Needed { shown });
    }
    let common = held == if MAC { "Cmd+" } else { "Ctrl+" };
    let copies = common && ["C", "X", "V"].contains(&key);
    let letter = key.len() == 1 && key.starts_with(|c: char| c.is_ascii_alphabetic());
    let warning = if copies {
        Some(Warning::Copies)
    } else if !MAC && holds("Ctrl") && holds("Alt") && key.len() == 1 {
        Some(Warning::AltGr)
    } else if (common && letter) || (!MAC && chord == "Alt+F4") {
        Some(Warning::Shortcut)
    } else {
        None
    };
    Ok(GlobalHotkey { chord, warning })
}

fn is_function_key(key: &str) -> bool {
    (1..=24).any(|n| key == format!("F{n}"))
}

// The names that the hotkey library knows, without those that no keyboard for typing has.
fn can_be_registered(key: &str) -> bool {
    const NAMED: [&str; 18] = [
        "Backspace",
        "Delete",
        "Down",
        "End",
        "Enter",
        "Escape",
        "Home",
        "Insert",
        "Left",
        "PageDown",
        "PageUp",
        "Pause",
        "Printscreen",
        "Right",
        "Scrolllock",
        "Space",
        "Tab",
        "Up",
    ];
    const ON_NUMBER_PAD: [&str; 16] = [
        "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "add", "decimal", "divide", "enter",
        "multiply", "subtract",
    ];
    let character = |c: char| c.is_ascii_alphanumeric() || "`\\[],=-.';/".contains(c);
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => character(c),
        _ => {
            NAMED.contains(&key)
                || is_function_key(key)
                || (key.strip_prefix("Num")).is_some_and(|rest| ON_NUMBER_PAD.contains(&rest))
        }
    }
}

/// Why a chord cannot be a key of the window for one command.
pub(crate) enum Bar {
    Typing,
    /// Moves or removes in a text field.
    Editing,
    Enter,
    Reserved,
}

pub(crate) fn bar(id: &str, chord: &str) -> Option<Bar> {
    let (held, key) = split_chord(chord);
    let edits = ["Tab", "Backspace", "Left", "Right"].contains(&key);
    if ["", "Shift+"].contains(&held) && edits {
        Some(Bar::Editing)
    } else if is_typed(chord) {
        Some(Bar::Typing)
    } else if is_the_systems(chord) {
        Some(Bar::Reserved)
    } else if ["Enter", "Numenter"].contains(&key) && !suits_enter(id) {
        Some(Bar::Enter)
    } else {
        None
    }
}

// What the system or the menu of a Mac answers before the window sees it.
fn is_the_systems(chord: &str) -> bool {
    ["Alt+F4", "Cmd+Q"].contains(&chord)
        || cfg!(target_os = "macos") && ["Cmd+H", "Alt+Cmd+H"].contains(&chord)
        || cfg!(windows) && chord == "Alt+Space"
}

/// What a key of the window takes from a text field, unless it is the command's own.
pub fn window_warning(id: &str, chord: &str) -> Option<Warning> {
    let mac = cfg!(target_os = "macos");
    let held = if mac { "Cmd+" } else { "Ctrl+" };
    let (holds, key) = split_chord(chord);
    let bare = holds.replace("Shift+", "");
    let moves = ["Left", "Right", "Home", "End", "Backspace", "Delete"].contains(&key);
    // Option with a letter or digit types a character on a Mac.
    let types = mac && bare == "Alt+" && key.chars().count() == 1;
    let edits = holds == held && ["A", "C", "V", "X", "Y", "Z"].contains(&key)
        || bare == held && (moves || key == "Z")
        || mac && bare == "Alt+" && moves
        || bare.is_empty() && moves
        || types;
    (edits && default_chord(id) != Some(chord)).then_some(Warning::Field)
}

// Whatever types a character belongs to the search field.
fn is_typed(chord: &str) -> bool {
    let (held, key) = split_chord(chord);
    let on_number_pad = |rest: &str| !["enter", "lock"].contains(&rest);
    let types = key == "Space"
        || key.chars().count() == 1
        || key.strip_prefix("Num").is_some_and(on_number_pad);
    ["", "Shift+"].contains(&held) && types
}

// People press Enter without looking, so it must never remove a clip.
fn suits_enter(id: &str) -> bool {
    let verb = id.split(['-', ':']).next();
    verb.is_some_and(|verb| ["paste", "copy", "open"].contains(&verb))
}

// "Ctrl+Shift+" and "V". The key itself can be a plus sign.
fn split_chord(chord: &str) -> (&str, &str) {
    let last = chord.char_indices().next_back().map_or(0, |(at, _)| at);
    chord.split_at(chord[..last].rfind('+').map_or(0, |plus| plus + 1))
}

pub(crate) fn split(id: &str) -> (&str, &str) {
    id.split_at(id.find(':').unwrap_or(id.len()))
}

// The file has `paste_plain` for `paste-plain`, like its other keys. What follows a colon may be a
// name that someone chose, so it stays as it is.
impl Stored for Keymap {
    fn value(&self) -> Value {
        let pairs = self.bindings.iter().map(|(id, chord)| {
            let (command, which) = split(id);
            (command.replace('-', "_") + which, chord.as_str())
        });
        Value::InlineTable(pairs.collect::<InlineTable>())
    }

    fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>) {
        let Some(table) = value.as_inline_table() else {
            problems.push(format!("{name} must be a table"));
            return;
        };
        *self = Keymap::default();
        for (key, chord) in table {
            let (command, which) = split(key);
            if command.contains('-') {
                let right = command.replace('-', "_") + which;
                problems.push(format!("{name}.{key} must be written as {right}"));
                continue;
            }
            let id = command.replace('_', "-") + which;
            let bound = match chord.as_str() {
                // With a chord, `warnings` names it; without one it would pass in silence.
                Some("") if help::entry(split(&id).0).is_none() => {
                    problems.push(format!("{name}.{key} is not a command"));
                    continue;
                }
                Some("") => self.bind(&id, None),
                Some(text) => self.bind(&id, Some(text)),
                None => Err("must be text".to_string()),
            };
            if let Err(why) = bound {
                problems.push(format!("{name}.{key}: {why}"));
            }
        }
    }
}

// Canonical form: modifiers in the order Ctrl, Alt, Shift, Cmd, then the key.
pub(crate) fn normalize(chord: &str) -> Option<String> {
    let mut mods = [false; 4];
    let mut key: Option<String> = None;
    let chord = chord.trim();
    let (mod_text, plus) = match chord.strip_suffix("++") {
        Some("") => return None,
        Some(rest) => (rest, true),
        None if chord == "+" => ("", true),
        None => (chord, false),
    };
    if plus {
        key = Some("+".to_string());
    }
    let parts = if plus && mod_text.is_empty() {
        Vec::new()
    } else {
        mod_text.split('+').collect()
    };
    for part in parts {
        let part = part.trim();
        let lower = part.to_lowercase();
        let slot = match lower.as_str() {
            "ctrl" | "control" => Some(0),
            "alt" | "option" | "opt" => Some(1),
            "shift" => Some(2),
            "cmd" | "command" | "meta" | "super" | "win" => Some(3),
            _ => None,
        };
        match slot {
            Some(i) => mods[i] = true,
            None if key.is_none() => key = Some(normalize_key(part, &lower)?),
            None => return None,
        }
    }
    let mut out = String::new();
    for (on, name) in mods.iter().zip(["Ctrl", "Alt", "Shift", "Cmd"]) {
        if *on {
            out.push_str(name);
            out.push('+');
        }
    }
    out.push_str(&key?);
    Some(out)
}

fn normalize_key(raw: &str, lower: &str) -> Option<String> {
    let named = match lower {
        "" => return None,
        "esc" | "escape" => "Escape",
        "return" | "enter" => "Enter",
        "del" | "delete" => "Delete",
        "pgup" | "pageup" => "PageUp",
        "pgdn" | "pagedown" => "PageDown",
        "spacebar" | "space" => "Space",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_string());
    }
    let mut chars = raw.chars();
    let first = chars.next()?;
    if chars.next().is_none() {
        return Some(first.to_uppercase().collect());
    }
    let mut out: String = first.to_uppercase().collect();
    out.push_str(&raw[first.len_utf8()..].to_lowercase());
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_ignore_order_and_case() {
        let mut map = Keymap::default();
        map.bind("delete", Some("shift+CTRL+v")).unwrap();
        assert_eq!(map.command("Ctrl+Shift+V"), Some("delete"));
        assert_eq!(map.chord("delete"), "Ctrl+Shift+V");
    }

    #[test]
    fn defaults_have_no_conflicts() {
        let map = Keymap::default();
        assert!(map.conflicts().is_empty());
        assert!(map.warnings().is_empty());
    }

    #[test]
    fn conflicts_are_listed_with_the_winner_first() {
        let mut map = Keymap::default();
        map.bind("paste-plain", Some("enter")).unwrap();
        map.bind("copy-only", Some("Enter")).unwrap();
        let ids = ["copy-only", "paste-plain", "paste"]
            .map(String::from)
            .to_vec();
        assert_eq!(map.conflicts(), [("Enter".to_string(), ids)]);
        assert_eq!(map.command("Enter"), Some("copy-only"));
    }

    #[test]
    fn enter_only_pastes_copies_or_opens() {
        let mut map = Keymap::default();
        for id in ["delete", "clear-history", "wipe-after-paste", "newer"] {
            for enter in [
                "Enter",
                "return",
                "NumEnter",
                "Ctrl+Enter",
                "Shift+NumEnter",
            ] {
                assert!(map.bind(id, Some(enter)).is_err(), "{id} on {enter}");
            }
        }
        assert_eq!(map, Keymap::default());
        for id in ["paste-plain", "copy-only", "open-group:Work"] {
            map.bind(id, Some("Enter")).unwrap();
        }
    }

    #[test]
    fn bad_chords_are_refused() {
        let mut map = Keymap::default();
        for bad in ["", "Ctrl+", "A+B", "Ctrl+Shift"] {
            assert!(map.bind("paste", Some(bad)).is_err(), "{bad}");
        }
        assert_eq!(map.chord("paste"), "Enter");
    }

    #[test]
    fn hotkeys_need_a_modifier_or_a_function_key() {
        for (text, chord) in [
            ("shift+alt+v", "Alt+Shift+V"),
            ("Win+Shift+1", "Shift+Cmd+1"),
            ("ctrl+;", "Ctrl+;"),
            ("Ctrl+Num5", "Ctrl+Num5"),
            ("f9", "F9"),
            ("Shift+F24", "Shift+F24"),
            ("Ctrl+PrintScreen", "Ctrl+Printscreen"),
        ] {
            let found = global_hotkey(text).unwrap();
            assert_eq!((found.chord.as_str(), found.warning), (chord, None));
        }
        for bad in [
            "a",
            "Space",
            "Enter",
            "Shift+A",
            "Shift+Enter",
            "7",
            "F",
            "F0",
            "F01",
            "F25",
            "F+1",
            "Ctrl+Banana",
            "Ctrl+Ü",
            "Ctrl++",
            "Ctrl+Num",
            "Ctrl+F25",
            "Ctrl",
            "",
        ] {
            assert!(global_hotkey(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn refused_hotkeys_say_what_to_do_in_plain_words() {
        for bad in [
            "Ctrl+",
            "Ctrl+Banana",
            "Ctrl+NumLock",
            "Num5",
            "Shift+NumAdd",
        ] {
            let why = global_hotkey(bad).unwrap_err().to_string();
            let says = ["write", "choose", "hold"];
            assert!(says.iter().any(|word| why.contains(word)), "{why}");
            assert!(why.starts_with(char::is_uppercase), "{why}");
            assert!(!why.contains("chord") && !why.contains("Numadd"), "{why}");
            assert!(!why.contains("Num5"), "{why}");
        }
    }

    #[test]
    fn number_pad_enter_is_no_hotkey_on_windows() {
        for text in ["Ctrl+NumEnter", "Ctrl+Shift+numenter"] {
            assert_eq!(global_hotkey(text).is_err(), cfg!(windows), "{text}");
        }
    }

    #[test]
    fn hotkeys_that_take_something_away_come_with_a_warning() {
        let copy = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        for key in ["C", "X", "V"] {
            let warning = global_hotkey(&format!("{copy}+{key}")).unwrap().warning;
            assert!(warning == Some(Warning::Copies), "{key}");
            let free = global_hotkey(&format!("{copy}+Shift+{key}")).unwrap();
            assert_eq!(free.warning, None);
        }
        for text in ["Ctrl+Alt+E", "Ctrl+Alt+7", "Ctrl+Alt+Shift+Q"] {
            let warning = global_hotkey(text).unwrap().warning;
            let expected = !cfg!(target_os = "macos");
            assert_eq!(warning == Some(Warning::AltGr), expected);
        }
        assert_eq!(global_hotkey("Ctrl+Alt+F5").unwrap().warning, None);
    }

    #[test]
    fn common_shortcuts_of_other_programs_come_with_a_warning() {
        let mac = cfg!(target_os = "macos");
        let held = if mac { "Cmd" } else { "Ctrl" };
        let lost = |text: &str| {
            let warning = global_hotkey(text).unwrap().warning;
            warning == Some(Warning::Shortcut)
        };
        assert!(lost(&format!("{held}+A")) && lost(&format!("{held}+Z")));
        for free in ["1", "F5", "Shift+A"] {
            assert!(!lost(&format!("{held}+{free}")), "{free}");
        }
        assert_eq!(lost("Alt+F4"), !mac);
        assert!(!lost("Ctrl+Alt+F4"));
    }

    #[test]
    fn typing_keys_stay_with_the_search_field() {
        let mut map = Keymap::default();
        for typed in [
            "j",
            "7",
            "Space",
            "Shift+A",
            "Shift+Space",
            ">",
            "+",
            "Num5",
            "Shift+num0",
            "NumAdd",
        ] {
            assert!(map.bind("keep", Some(typed)).is_err(), "{typed}");
        }
        assert_eq!(map, Keymap::default());
        for fine in [
            "Ctrl+Space",
            "Alt+7",
            "Ctrl+Num5",
            "F5",
            "Ctrl+Tab",
            "Insert",
        ] {
            assert!(map.bind("keep", Some(fine)).is_ok(), "{fine}");
        }
    }

    #[test]
    fn keys_that_the_window_needs_are_refused_or_warned_about() {
        let mut keys = Keymap::default();
        for chord in [
            "Tab",
            "Shift+Tab",
            "Backspace",
            "Left",
            "Shift+Right",
            "Alt+F4",
            "Cmd+Q",
        ] {
            assert!(keys.bind("delete", Some(chord)).is_err(), "{chord}");
        }
        let system = [
            ("Cmd+H", "macos"),
            ("Alt+Cmd+H", "macos"),
            ("Alt+Space", "windows"),
        ];
        for (chord, on) in system {
            let taken = keys.bind("keep", Some(chord)).is_ok();
            assert_eq!(taken, std::env::consts::OS != on, "{chord}");
        }
        let refused = keys.bind("delete", Some("Shift+Tab")).unwrap_err();
        assert!(!refused.contains("Ctrl"), "{refused}");
        assert!(keys.bind("delete", Some("Ctrl+Backspace")).is_ok());
        let held = if cfg!(target_os = "macos") {
            "Cmd"
        } else {
            "Ctrl"
        };
        for key in ["A", "C", "V", "X", "Z"] {
            let chord = format!("{held}+{key}");
            assert_eq!(window_warning("delete", &chord), Some(Warning::Field));
        }
        assert_eq!(window_warning("delete", &format!("{held}+B")), None);
    }

    #[test]
    fn a_chosen_key_beats_a_default() {
        let mut map = Keymap::default();
        let taken = map.chord("preview").to_string();
        map.bind("text-upper", Some(&taken)).unwrap();
        assert_eq!(map.command(&taken), Some("text-upper"));
        let ids = ["text-upper", "preview"].map(String::from).to_vec();
        assert_eq!(map.conflicts(), [(taken, ids)]);
    }

    #[test]
    fn plus_key_can_be_bound() {
        let mut map = Keymap::default();
        map.bind("up", Some("ctrl++")).unwrap();
        assert_eq!(map.chord("up"), "Ctrl++");
        map.bind("down", Some("Alt++")).unwrap();
        assert_eq!(map.command("Alt++"), Some("down"));
        assert!(map.bind("down", Some("Ctrl+++")).is_err());
        assert!(map.bind("down", Some("++")).is_err());
    }

    #[test]
    fn default_key_table_is_complete() {
        let (first, last, keep, preview, settings, undo) = if cfg!(target_os = "macos") {
            ("Cmd+Up", "Cmd+Down", "Cmd+K", "Cmd+P", "Cmd+,", "Cmd+Z")
        } else {
            (
                "Ctrl+Home",
                "Ctrl+End",
                "Ctrl+K",
                "Ctrl+P",
                "Ctrl+,",
                "Ctrl+Z",
            )
        };
        let expect = [
            ("paste", "Enter"),
            ("paste-plain", "Shift+Enter"),
            ("delete", "Delete"),
            ("undo-delete", undo),
            ("clear", "Escape"),
            ("up", "Up"),
            ("down", "Down"),
            ("page-up", "PageUp"),
            ("page-down", "PageDown"),
            ("first", first),
            ("last", last),
            ("extend-up", "Shift+Up"),
            ("extend-down", "Shift+Down"),
            ("scroll-up", "Alt+Up"),
            ("scroll-down", "Alt+Down"),
            ("scroll-page-up", "Alt+PageUp"),
            ("scroll-page-down", "Alt+PageDown"),
            ("preview", preview),
            ("keep", keep),
            ("settings", settings),
        ];
        let map = Keymap::default();
        for (id, chord) in expect {
            assert_eq!(map.chord(id), chord);
            assert_eq!(map.command(chord), Some(id));
        }
        let main = if MAC { "Cmd" } else { "Ctrl" };
        for n in 1..=9 {
            let (id, chord) = (format!("paste-row:{n}"), format!("{main}+{n}"));
            assert_eq!(map.chord(&id), chord);
            assert_eq!(map.command(&chord), Some(id.as_str()));
        }
        assert_eq!(map.bindings.len(), expect.len() + 9);
        let typed = ["Space", "Home", "End", "Ctrl+Delete", "Shift+Delete"];
        // They move in the search on macOS.
        for typed in typed.into_iter().chain(["Cmd+Left", "Cmd+Right"]) {
            assert_eq!(map.command(typed), None, "{typed}");
        }
    }

    #[test]
    fn key_presses_find_their_command() {
        let held = |names: &str| {
            let mut held = KeyboardModifiers::default();
            held.alt = names.contains("alt");
            held.shift = names.contains("shift");
            held.control = names.contains("main");
            held.meta = names.contains("other");
            held
        };
        let mut map = Keymap::default();
        map.bind("text-upper", Some("Ctrl+Alt+Shift+Cmd+F12"))
            .unwrap();
        let back = if MAC {
            "Shift+Cmd+Tab"
        } else {
            "Ctrl+Shift+Tab"
        };
        map.bind("text-lower", Some(back)).unwrap();
        let taken = if MAC { "Shift+Cmd+4" } else { "Ctrl+Shift+4" };
        map.bind("text-title", Some(taken)).unwrap();
        for (text, names, id) in [
            (Key::Return.into(), "", Some("paste")),
            (Key::Return.into(), "shift", Some("paste-plain")),
            (Key::Delete.into(), "", Some("delete")),
            (Key::Delete.into(), "main", None),
            (Key::DownArrow.into(), "shift", Some("extend-down")),
            (Key::PageUp.into(), "alt", Some("scroll-page-up")),
            ("p".into(), "main", Some("preview")),
            (",".into(), "main", Some("settings")),
            ("P".into(), "main shift", None),
            ("p".into(), "", None),
            ("p".into(), "other", None),
            ("3".into(), "main", Some("paste-row:3")),
            // On a French keyboard.
            ("3".into(), "main shift", Some("paste-row:3")),
            ("4".into(), "main shift", Some("text-title")),
            ("3".into(), "shift", None),
            ("3".into(), "main alt", None),
            ("0".into(), "main", None),
            (Key::F12.into(), "main other alt shift", Some("text-upper")),
            (Key::Backtab.into(), "main shift", Some("text-lower")),
            (Key::Shift.into(), "shift", None),
            (Key::SysReq.into(), "", None),
            ("ab".into(), "", None),
            ("".into(), "", None),
        ] {
            let text: slint::SharedString = text;
            assert_eq!(map.pressed(&text, &held(names)), id, "{text:?} {names}");
        }
    }

    #[test]
    fn chords_are_shown_as_on_the_keyboard() {
        let mac = cfg!(target_os = "macos");
        for (chord, windows, macos) in [
            ("Shift+Enter", "Shift+Enter", "Shift+Return"),
            ("Delete", "Delete", "Fn+Delete"),
            ("Escape", "Esc", "Esc"),
            ("Alt+PageUp", "Alt+Page Up", "Option+Page Up"),
            ("Shift+Cmd+K", "Shift+Win+K", "Shift+Cmd+K"),
            ("Ctrl++", "Ctrl++", "Ctrl++"),
            ("", "", ""),
        ] {
            assert_eq!(readable(chord), if mac { macos } else { windows });
        }
    }

    #[test]
    fn unknown_chord_has_no_command() {
        let map = Keymap::default();
        assert_eq!(map.command("Ctrl+Q"), None);
        assert_eq!(map.command(""), None);
        assert_eq!(map.chord("text-upper"), "");
    }

    #[test]
    fn any_command_can_be_bound_and_unbound() {
        let mut map = Keymap::default();
        map.bind("text-upper", Some("Ctrl+U")).unwrap();
        map.bind("buffer-copy:2", Some("Ctrl+Alt+2")).unwrap();
        map.bind("paste", None).unwrap();
        assert_eq!(map.command("Ctrl+U"), Some("text-upper"));
        assert_eq!(map.command("Ctrl+Alt+2"), Some("buffer-copy:2"));
        assert_eq!(map.command("Enter"), None);
        assert!(map.unknown().is_empty() && map.conflicts().is_empty());
        map.bind("text-upper", None).unwrap();
        map.bind("clear", None).unwrap();
        assert_eq!(map.command("Ctrl+U"), None);
        assert!(map.conflicts().is_empty(), "two without a key are fine");
    }
}
