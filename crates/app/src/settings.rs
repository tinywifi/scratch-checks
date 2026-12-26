use crate::help::{self, Control};
use crate::keymap::{Keymap, global_hotkey};
use hoardling_sys::volume::{NotPrivate, create_private_file};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use toml_edit::{
    Array, ArrayOfTables, DocumentMut, InlineTable, Item, RawString, Table, TableLike, Value,
};

pub(crate) const FILE: &str = "settings.toml";
const MAX_BACKUPS: u32 = 99;
pub(crate) const MOST_BACKUPS: u32 = 100;

// What must not be recorded or shown. Recording waits when one of these could not be read whole.
const PRIVACY: [&str; 7] = [
    "skip_apps",
    "only_apps",
    "skip_windows",
    "skip_pages",
    "skip_patterns",
    "app_formats",
    "hide_text",
];

/// A value that can stand in the settings file.
pub(crate) trait Stored {
    fn value(&self) -> Value;
    /// Takes over what can be read, and adds a sentence for each part that cannot.
    /// `name` says where the value stands.
    fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>);
}

fn take<T>(slot: &mut T, found: Option<T>, problems: &mut Vec<String>, problem: String) {
    match found {
        Some(value) => *slot = value,
        None => problems.push(problem),
    }
}

impl Stored for bool {
    fn value(&self) -> Value {
        Value::from(*self)
    }

    fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>) {
        let problem = format!("{name} must be true or false");
        take(self, value.as_bool(), problems, problem);
    }
}

impl Stored for u32 {
    fn value(&self) -> Value {
        Value::from(i64::from(*self))
    }

    fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>) {
        let problem = format!("{name} must be a whole number");
        take(self, number(value), problems, problem);
    }
}

// TOML has no null, so 0 stands for "no limit" and an empty text for "not set".
impl Stored for Option<u32> {
    fn value(&self) -> Value {
        self.unwrap_or(0).value()
    }

    fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>) {
        let found = number(value).map(|n| (n > 0).then_some(n));
        let problem = format!("{name} must be a whole number, or 0 for no limit");
        take(self, found, problems, problem);
    }
}

impl Stored for String {
    fn value(&self) -> Value {
        Value::from(self.as_str())
    }

    fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>) {
        let found = value.as_str().map(str::to_string);
        take(self, found, problems, format!("{name} must be text"));
    }
}

impl Stored for Option<String> {
    fn value(&self) -> Value {
        Value::from(self.as_deref().unwrap_or(""))
    }

    fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>) {
        let found = value
            .as_str()
            .map(|text| (!text.is_empty()).then(|| text.to_string()));
        take(self, found, problems, format!("{name} must be text"));
    }
}

impl<T: Stored + Default> Stored for Vec<T> {
    fn value(&self) -> Value {
        Value::Array(self.iter().map(Stored::value).collect())
    }

    // One bad entry must not switch off the others: they may keep passwords out.
    fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>) {
        let entries = match value.as_array() {
            Some(array) => array.iter().collect(),
            None => vec![value],
        };
        self.clear();
        for (i, entry) in entries.into_iter().enumerate() {
            let before = problems.len();
            let mut one = T::default();
            one.read(&format!("{name}[{}]", i + 1), entry, problems);
            if problems.len() == before {
                self.push(one);
            }
        }
    }
}

/// A struct whose fields are the keys of a table.
trait Parts {
    const KEYS: &'static [&'static str];
    /// Keys without which the table means nothing.
    const NEEDED: &'static [&'static str];
    fn part(&self, key: &str) -> Option<&dyn Stored>;
    fn part_mut(&mut self, key: &str) -> Option<&mut dyn Stored>;
}

fn table_of<T: Parts>(parts: &T) -> InlineTable {
    let values = T::KEYS.iter().filter_map(|&key| {
        let part = parts.part(key)?;
        Some((key, part.value()))
    });
    values.collect()
}

impl<T: Parts> Stored for T {
    fn value(&self) -> Value {
        Value::InlineTable(table_of(self))
    }

    fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>) {
        let Some(table) = value.as_inline_table() else {
            problems.push(format!("{name} must be a table"));
            return;
        };
        for key in T::KEYS {
            if let (Some(value), Some(part)) = (table.get(key), self.part_mut(key)) {
                part.read(&format!("{name}.{key}"), value, problems);
            }
        }
        for (key, _) in table {
            if !T::KEYS.contains(&key) {
                problems.push(format!("{name}.{key} is not known"));
            }
        }
        for key in T::NEEDED {
            let empty = match self.part(key).map(Stored::value) {
                Some(Value::String(text)) => text.value().is_empty(),
                Some(Value::Array(list)) => list.is_empty(),
                _ => false,
            };
            if empty {
                problems.push(format!("{name} needs {key}"));
            }
        }
    }
}

macro_rules! choices {
    ($($name:ident { $($variant:ident = $text:literal),+ $(,)? })+) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const NAMES: &'static [&'static str] = &[$($text),+];

            pub fn name(self) -> &'static str {
                match self {
                    $($name::$variant => $text),+
                }
            }
        }

        impl Stored for $name {
            fn value(&self) -> Value {
                Value::from(self.name())
            }

            fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>) {
                let found = match value.as_str() {
                    $(Some($text) => Some($name::$variant),)+
                    _ => None,
                };
                let problem = format!("{name} must be one of {}", Self::NAMES.join(", "));
                take(self, found, problems, problem);
            }
        }
    )+};
}

impl Look {
    pub const ALL: [Self; 6] = [
        Self::Sheet,
        Self::Menu,
        Self::Workbench,
        Self::Glide,
        Self::Still,
        Self::Inset,
    ];
}

// Where a choice is a command, its name is the id of that command.
choices! {
    Look { Sheet = "sheet", Menu = "menu", Workbench = "workbench", Glide = "glide", Still = "still", Inset = "inset" }
    Theme { System = "system", Light = "light", Dark = "dark" }
    HotkeyAgain { Close = "close", Next = "next" }
    OpenAt { Caret = "caret", Pointer = "pointer", Centre = "centre", Last = "last" }
    OpenOn { Newest = "newest", Last = "last" }
    EnterDoes {
        Paste = "paste",
        PastePlain = "paste-plain",
        PasteEnter = "paste-enter",
        CopyOnly = "copy-only",
    }
    ClickDoes { Select = "select", CopyOnly = "copy-only", Paste = "paste" }
    DoubleClickDoes { CopyOnly = "copy-only", Paste = "paste" }
    Every { Off = "off", Day = "day", Week = "week" }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Accent {
    #[default]
    Default,
    System,
    Colour(String),
}

impl Accent {
    pub const DYES: &[(&str, u32)] = &[
        ("indigo", 0x203968),
        ("teal", 0x006c71),
        ("pine", 0x396744),
        ("yellow", 0xf7cc46),
        ("rust", 0xb34929),
        ("madder", 0xa12639),
        ("plum", 0x79365e),
        ("violet", 0x654d97),
    ];

    fn colour(name: &str) -> Option<u32> {
        if let Some(hex) = name.strip_prefix('#') {
            return (hex.len() == 6 && hex.bytes().all(|c| c.is_ascii_hexdigit()))
                .then(|| u32::from_str_radix(hex, 16).ok())?;
        }
        Self::DYES
            .iter()
            .find(|(id, _)| *id == name)
            .map(|(_, rgb)| *rgb)
    }

    pub fn rgb(&self, system: Option<[u8; 3]>) -> Option<[u8; 3]> {
        match self {
            Self::Default => None,
            Self::System => system,
            Self::Colour(name) => {
                let [_, r, g, b] = Self::colour(name)?.to_be_bytes();
                Some([r, g, b])
            }
        }
    }
}

impl Stored for Accent {
    fn value(&self) -> Value {
        Value::from(match self {
            Self::Default => "default",
            Self::System => "system",
            Self::Colour(name) => name,
        })
    }

    fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>) {
        let found = value.as_str().and_then(|s| match s {
            "default" => Some(Self::Default),
            "system" => Some(Self::System),
            _ => Self::colour(s).map(|_| Self::Colour(s.to_owned())),
        });
        take(
            self,
            found,
            problems,
            format!("{name} must be default, system, a dye name or a colour like #2F6F62"),
        );
    }
}

macro_rules! parts {
    ($(
        $(#[$about:meta])*
        $name:ident needs [$($needed:ident),*] {
            $($(#[$note:meta])* $field:ident: $type:ty = $default:expr,)+
        }
    )+) => {$(
        $(#[$about])*
        #[derive(Debug, Clone, PartialEq)]
        pub struct $name {
            $($(#[$note])* pub $field: $type,)+
        }

        impl Default for $name {
            fn default() -> Self {
                $name { $($field: $default,)+ }
            }
        }

        impl Parts for $name {
            const KEYS: &'static [&'static str] = &[$(stringify!($field)),+];
            const NEEDED: &'static [&'static str] = &[$(stringify!($needed)),*];

            fn part(&self, key: &str) -> Option<&dyn Stored> {
                match key {
                    $(stringify!($field) => Some(&self.$field),)+
                    _ => None,
                }
            }

            fn part_mut(&mut self, key: &str) -> Option<&mut dyn Stored> {
                match key {
                    $(stringify!($field) => Some(&mut self.$field),)+
                    _ => None,
                }
            }
        }
    )+};
}

/// The values of a part of a table that takes only some.
pub(crate) fn part_choices(part: &str) -> Option<&'static [&'static str]> {
    (part == "every").then_some(Every::NAMES)
}

parts! {
    /// Text that is not recorded. Without an app it counts everywhere.
    PatternRule needs [pattern] {
        pattern: String = String::new(),
        app: Option<String> = None,
    }

    /// Which formats of a copy are read. An empty `keep` stands for all of them.
    AppFormats needs [app] {
        app: String = String::new(),
        keep: Vec<String> = Vec::new(),
        skip: Vec<String> = Vec::new(),
    }

    FileRule needs [group] {
        app: Option<String> = None,
        pattern: Option<String> = None,
        /// Names from the top level down.
        group: Vec<String> = Vec::new(),
    }

    CleanReplace needs [pattern] {
        pattern: String = String::new(),
        replace: String = String::new(),
        app: Option<String> = None,
    }

    /// Keystrokes to send one after another. An empty list stands for the usual keys.
    AppKeystrokes needs [app] {
        app: String = String::new(),
        copy: Vec<String> = Vec::new(),
        paste: Vec<String> = Vec::new(),
    }

    CommandHotkey needs [command, keys] {
        command: String = String::new(),
        keys: String = String::new(),
    }

    Program needs [name, path] {
        name: String = String::new(),
        path: String = String::new(),
        args: Vec<String> = Vec::new(),
    }

    /// The steps are ids of text tools, without `text-` in front.
    TextChain needs [name, steps] {
        name: String = String::new(),
        steps: Vec<String> = Vec::new(),
    }

    /// Paths of programs. `None` stands for the one the system would open.
    OutsideEditor needs [] {
        text: Option<String> = None,
        image: Option<String> = None,
    }

    /// Ages in days.
    KindLimits needs [] {
        image: Option<u32> = None,
        files: Option<u32> = None,
        other: Option<u32> = None,
    }

    ScheduledBackup needs [] {
        every: Every = Every::Off,
        folder: String = String::new(),
        /// How many of the newest backups stay, from 1 to 100.
        keep: u32 = 5,
    }

    /// The key in the file is the name of the field. The id is the same with hyphens.
    Settings needs [] {
        hotkey: String = "Alt+Shift+V".to_string(),
        hotkey_again: HotkeyAgain = HotkeyAgain::Close,
        open_at: OpenAt = OpenAt::Caret,
        open_on: OpenOn = OpenOn::Newest,
        stay_open: bool = false,
        on_top: bool = true,
        enter_does: EnterDoes = EnterDoes::Paste,
        click_does: ClickDoes = ClickDoes::Select,
        double_click_does: DoubleClickDoes = DoubleClickDoes::Paste,
        /// Lines per clip.
        row_height: u32 = 1,
        /// Percent of the window.
        preview_width: u32 = 60,
        fixed_width: bool = false,
        look: Look = Look::Menu,
        paper_slips: bool = false,
        accent: Accent = Accent::Default,
        theme: Theme = Theme::System,
        /// `None` stands for the built-in colours.
        theme_file: Option<String> = None,
        /// A language code, or "system".
        language: String = "system".to_string(),

        /// Group names from the top level down. Empty while new clips go into no group.
        active_group: Vec<String> = Vec::new(),
        paste_separator: String = "\n".to_string(),
        /// Milliseconds.
        type_delay: u32 = 10,
        plain_by_default: bool = false,
        paste_moves_up: bool = true,
        /// Milliseconds, on top of the usual wait.
        paste_delay: u32 = 0,
        app_keystrokes: Vec<AppKeystrokes> = Vec::new(),
        text_chain: Vec<TextChain> = Vec::new(),
        /// The same letters as in a template.
        timestamp_format: String = "YYYY-MM-DD HH:mm".to_string(),
        outside_editor: OutsideEditor = OutsideEditor::default(),

        skip_apps: Vec<String> = Vec::new(),
        only_apps: Vec<String> = Vec::new(),
        skip_windows: Vec<String> = Vec::new(),
        skip_pages: Vec<String> = Vec::new(),
        skip_patterns: Vec<PatternRule> = Vec::new(),
        app_formats: Vec<AppFormats> = Vec::new(),
        record_origin: bool = false,
        file_rules: Vec<FileRule> = Vec::new(),
        clean_links: bool = false,
        clean_empty_lines: bool = false,
        clean_line_ends: bool = false,
        clean_replace: Vec<CleanReplace> = Vec::new(),
        clean_clipboard: bool = false,

        max_clips: Option<u32> = Some(1000),
        max_age_days: Option<u32> = None,
        max_history_mb: Option<u32> = None,
        kind_limits: KindLimits = KindLimits::default(),
        max_clip_mb: u32 = 64,
        clear_on_quit: bool = false,
        kept_first: bool = false,

        private_copies: AlwaysOn = AlwaysOn,
        hide_text: bool = false,
        /// Seconds.
        clear_clipboard_after: Option<u32> = None,
        encrypted_database: bool = false,

        keys: Keymap = Keymap::default(),
        command_hotkeys: Vec<CommandHotkey> = Vec::new(),
        hotkeys_off_in: Vec<String> = Vec::new(),
        win_v: bool = false,

        scripts: bool = false,
        /// Names of the scripts that are switched off. The screen for the scripts sets it.
        scripts_off: Vec<String> = Vec::new(),
        outside_programs: bool = false,
        programs: Vec<Program> = Vec::new(),
        scheduled_backup: ScheduledBackup = ScheduledBackup::default(),

        sync: bool = false,
        never_send_apps: Vec<String> = Vec::new(),

        autostart: bool = false,
        tray_icon: bool = true,
        ocr: bool = false,
        notice_on_copy: bool = false,
        sound_on_copy: bool = false,
        command_line: bool = false,
        update_check: bool = false,
        elevated_mode: bool = false,
    }
}

/// Shown among the settings, so that people know about it, but not theirs to turn off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlwaysOn;

impl Stored for AlwaysOn {
    fn value(&self) -> Value {
        Value::from(true)
    }

    fn read(&mut self, name: &str, value: &Value, problems: &mut Vec<String>) {
        if value.as_bool() != Some(true) {
            problems.push(format!("{name} is always on"));
        }
    }
}

/// The settings while the app runs, and what the file held.
#[derive(Clone)]
pub struct Loaded {
    pub settings: Settings,
    pub problem: Option<String>,
    /// Only what was found in the file, without what follows from it. That can be over while the
    /// file is still as it is, as when the person records anyway.
    pub cause: Option<String>,
    /// Set when it is not known what must be left out. The app then records nothing until the
    /// person chooses to go on, and sets this to false.
    pub pause_recording: bool,
    /// The settings that could not be read whole and say what must be left out. Empty while
    /// recording is paused when the whole file could not be read.
    pub unread: Vec<String>,
    /// More apps may be on the list of those that are never sent than `settings` holds. The app
    /// sets this to false like `pause_recording`.
    pub never_send_is_cut: bool,
    saved: Settings,
}

impl Loaded {
    fn new(
        settings: Settings,
        problems: Vec<String>,
        causes: Vec<String>,
        unread: Option<Vec<String>>,
    ) -> Loaded {
        let joined = |all: Vec<String>| (!all.is_empty()).then(|| all.join("; "));
        Loaded {
            saved: settings.clone(),
            settings,
            problem: joined(problems),
            cause: joined(causes),
            pause_recording: unread.is_some(),
            unread: unread.unwrap_or_default(),
            never_send_is_cut: false,
        }
    }

    /// Whether the file holds everything that counts.
    pub fn is_saved(&self) -> bool {
        self.settings == self.saved
    }

    /// The list for `Peers::load` and `Peers::set_never_send`.
    pub fn never_send(&self) -> Option<&[String]> {
        (!self.never_send_is_cut).then_some(&self.settings.never_send_apps)
    }

    /// Writes what the app changed since the file was loaded or last saved. Everything else in the
    /// file stays as it is now: comments, order, unknown keys, values we could not read and edits
    /// made by hand in the meantime. Defaults are not written, so that a better one in a later
    /// version reaches everybody. Only a new file always names the look, because without it `load`
    /// takes the file for an older one. A damaged file is not replaced while recording is paused, and
    /// the error is `InvalidData` then and only then.
    ///
    /// Returns whether a new file took the place of a damaged one. Its problem is over then, and so
    /// `problem` and `cause` are empty.
    pub fn save(&mut self, dir: &Path) -> io::Result<bool> {
        if self.is_saved() {
            return Ok(false);
        }
        self.write(dir)
    }

    /// Finishing setup needs a file even when every choice matches the defaults.
    pub(crate) fn write(&mut self, dir: &Path) -> io::Result<bool> {
        self.save_as(dir, crate::instance::elevated())
    }

    fn save_as(&mut self, dir: &Path, elevated: bool) -> io::Result<bool> {
        let path = dir.join(FILE);
        let mut was_damaged = false;
        let in_file = match fs::read(&path) {
            Ok(bytes) => {
                let doc = parse(&bytes);
                was_damaged = doc.is_none();
                if was_damaged && self.pause_recording {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{FILE} is damaged, and is not replaced while recording is paused"),
                    ));
                }
                // The link may lead to a file that only administrators can read, and any program
                // of the person could have planted it. Only the link is replaced.
                if elevated && fs::read_link(&path).is_ok() {
                    None
                } else {
                    if was_damaged {
                        back_up(&path, &bytes)?;
                    }
                    doc
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        // A new file has to hold everything the app knows, not only the last change.
        let before = match in_file {
            Some(ref doc) if !doc.is_empty() => table_of(&self.saved),
            _ => {
                let mut defaults = table_of(&Settings::default());
                defaults.remove("look");
                defaults
            }
        };
        let mut doc = in_file.unwrap_or_default();
        write_changes(doc.as_table_mut(), &before, &table_of(&self.settings));
        fs::create_dir_all(dir)?;
        let target = linked_to(path, elevated);
        replace_private(&target, doc.to_string().as_bytes())?;
        self.saved = self.settings.clone();
        if was_damaged {
            self.problem = None;
            self.cause = None;
        }
        Ok(was_damaged)
    }
}

impl Settings {
    /// Only a missing file starts setup. In particular a broken link or unreadable file is not new.
    pub fn for_start(dir: &Path) -> (Loaded, bool) {
        let missing = matches!(dir.join(FILE).symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound);
        let mut loaded = Self::load(dir);
        let first = missing && loaded.problem.is_none();
        if first {
            loaded.settings.hotkey.clear();
        }
        (loaded, first)
    }

    pub fn load(dir: &Path) -> Loaded {
        let doc = match fs::read_to_string(dir.join(FILE)) {
            Ok(text) => text
                .parse::<DocumentMut>()
                .map_err(|err| err.message().to_string()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(DocumentMut::new()),
            Err(err) => Err(err.to_string()),
        };
        match doc {
            Ok(doc) => {
                let mut loaded = Settings::from_table(doc.as_table());
                // Whoever has a file without a look has only ever seen the first one.
                if !doc.is_empty() && !doc.contains_key("look") {
                    loaded.settings.look = Look::Sheet;
                    loaded.saved.look = Look::Sheet;
                }
                loaded
            }
            Err(why) => {
                // Nobody knows which limits were set, and a wrong one removes clips for good.
                let settings = Settings {
                    max_clips: None,
                    max_clip_mb: help::NO_LIMIT,
                    ..Settings::default()
                };
                let problem = format!(
                    "recording is paused and no clip is removed, because {FILE} could not be read: {why}"
                );
                Loaded {
                    never_send_is_cut: true,
                    ..Loaded::new(settings, vec![problem], vec![why], Some(Vec::new()))
                }
            }
        }
    }

    fn from_table(table: &Table) -> Loaded {
        let mut settings = Settings::default();
        let mut problems = Vec::new();
        let mut unread = Vec::new();
        let mut limits = Vec::new();
        let mut never_send = Vec::new();
        for key in Settings::KEYS {
            if let Some(Ok(value)) = table.get(key).cloned().map(Item::into_value) {
                let before = problems.len();
                settings.put(key, &value, &mut problems);
                if problems.len() > before && PRIVACY.contains(key) {
                    unread.push(key.to_string());
                }
                if problems.len() > before && *key == "never_send_apps" {
                    never_send.push(key.to_string());
                }
            }
        }
        problems.extend(settings.keys.warnings());
        for (key, _) in table {
            if !Settings::KEYS.contains(&key) {
                problems.push(format!("{key} is not known"));
            }
        }
        let keys = table.get("keys").and_then(Item::as_table_like);
        for (key, _) in keys.into_iter().flat_map(TableLike::iter) {
            if help::entry(&key.replace('_', "-")).is_some_and(|e| e.control != Control::None) {
                problems.push(format!("keys.{key} is a setting and not a command"));
            }
        }

        let mut causes = problems.clone();
        let mut add = |follows: &str, cause: String| {
            problems.insert(0, format!("{follows}, because {cause}"));
            causes.insert(0, cause);
        };
        let all = Value::InlineTable(table.clone().into_inline_table());
        without_effect(&all, "", &["max_"], &mut limits);
        if !limits.is_empty() && !table.contains_key("max_clips") {
            settings.max_clips = None;
            let names = limits.join(" and ");
            let cause = format!("{names} could not be used");
            add("the number of clips is not limited", cause);
        }
        without_effect(&all, "", &["never_"], &mut never_send);
        if !never_send.is_empty() {
            let cause = format!("{} could not be read whole", never_send.join(" and "));
            add("nothing is sent to other machines by itself", cause);
        }
        without_effect(
            &all,
            "",
            &["skip_", "only_", "hide_", "app_formats"],
            &mut unread,
        );
        if !unread.is_empty() {
            let cause = format!("{} could not be read whole", unread.join(" and "));
            add("recording is paused", cause);
        }
        let unread = (!unread.is_empty()).then_some(unread);
        Loaded {
            never_send_is_cut: !never_send.is_empty(),
            ..Loaded::new(settings, problems, causes, unread)
        }
    }

    /// What is sent to a paired machine and accepted from it is kept with that machine, so
    /// `peer-send`, `peer-receive` and `sync-every-copy` have no value here.
    pub fn get(&self, id: &str) -> Option<Value> {
        self.part(&id.replace('-', "_")).map(Stored::value)
    }

    /// Changes nothing when the value does not fit. For a hotkey, ask `global_hotkey` first if there
    /// is a warning to show.
    pub fn set(&mut self, id: &str, v: Value) -> Result<(), String> {
        let key = id.replace('-', "_");
        if self.part(&key).is_none() {
            return Err(format!("there is no setting called {id}"));
        }
        let mut changed = self.clone();
        let mut problems = Vec::new();
        changed.put(&key, &v, &mut problems);
        if !problems.is_empty() {
            return Err(problems.join("; "));
        }
        *self = changed;
        Ok(())
    }

    fn put(&mut self, key: &str, value: &Value, problems: &mut Vec<String>) {
        let mut value = value.clone();
        match help::entry(&key.replace('_', "-")).map(|e| e.control) {
            Some(Control::Number {
                min,
                max,
                zero_means_none,
            }) => {
                let fits = |n: u32| (min..=max).contains(&n) || (zero_means_none && n == 0);
                if !number(&value).is_some_and(fits) {
                    let none = if zero_means_none {
                        ", or 0 for no limit"
                    } else {
                        ""
                    };
                    problems.push(format!(
                        "{key} must be a whole number from {min} to {max}{none}"
                    ));
                    // `set` refuses it. From the file it counts as no limit: a typing error must
                    // never cost a clip.
                    value = match key {
                        "max_clip_mb" => max.value(),
                        _ if zero_means_none => 0.value(),
                        _ => return,
                    };
                }
            }
            // Empty means no hotkey, so that taking it away outlasts a restart.
            Some(Control::Key) if value.as_str() == Some("") => {}
            Some(Control::Key) => match global_hotkey(value.as_str().unwrap_or("")) {
                Ok(hotkey) => value = Value::from(hotkey.chord),
                Err(why) => {
                    problems.push(format!("{key}: {why}"));
                    return;
                }
            },
            _ => {}
        }
        if key == "scheduled_backup"
            && let Some(keep) = value.as_inline_table_mut().and_then(|t| t.get_mut("keep"))
            && !number(keep).is_some_and(|n| (1..=MOST_BACKUPS).contains(&n))
        {
            problems.push(format!(
                "{key}.keep must be a whole number from 1 to {MOST_BACKUPS}"
            ));
            *keep = MOST_BACKUPS.value();
        }
        if let Some(part) = self.part_mut(key) {
            part.read(key, &value, problems);
        }
        if key == "command_hotkeys" {
            self.command_hotkeys
                .retain_mut(|hotkey| match global_hotkey(&hotkey.keys) {
                    Ok(found) => {
                        hotkey.keys = found.chord;
                        true
                    }
                    Err(why) => {
                        problems.push(format!("{key}: {why}"));
                        false
                    }
                });
        }
    }
}

// Finds names that begin like a rule or a limit and do nothing where they stand: typing errors,
// names of a newer version, and lines that landed under the wrong heading.
fn without_effect(value: &Value, path: &str, starts: &[&str], found: &mut Vec<String>) {
    if let Value::Array(list) = value {
        for (i, entry) in list.iter().enumerate() {
            without_effect(entry, &format!("{path}[{}]", i + 1), starts, found);
        }
    }
    for (key, value) in value.as_inline_table().into_iter().flatten() {
        let plain = key.to_lowercase().replace('-', "_");
        let works = match path {
            "" => Settings::KEYS.contains(&key),
            // A command such as `skip_next`.
            "keys" => {
                help::entry(&plain.replace('_', "-")).is_some_and(|e| e.control == Control::None)
            }
            _ => false,
        };
        let name = if path.is_empty() {
            key.to_string()
        } else {
            format!("{path}.{key}")
        };
        without_effect(value, &name, starts, found);
        if !works && starts.iter().any(|start| plain.starts_with(start)) {
            found.push(name);
        }
    }
}

fn write_changes(table: &mut dyn TableLike, old: &InlineTable, new: &InlineTable) {
    for (key, value) in new {
        let was = old.get(key);
        if was.is_some_and(|w| w.to_string() == value.to_string()) {
            continue;
        }
        let parts = match value {
            Value::InlineTable(parts) => parts,
            // The names in this path only mean something together.
            Value::Array(path) if key == "active_group" && !path.is_empty() => {
                set_like(table, key, value.clone());
                continue;
            }
            Value::Array(list) => {
                let none = Array::new();
                let was = was.and_then(Value::as_array).unwrap_or(&none);
                write_list(table, key, was, list);
                continue;
            }
            _ => {
                set_like(table, key, value.clone());
                continue;
            }
        };
        if table.get(key).is_none_or(|item| !item.is_table_like()) {
            table.insert(key, Item::Table(Table::new()));
        }
        if let Some(inner) = table.get_mut(key).and_then(Item::as_table_like_mut) {
            let none = InlineTable::new();
            let was = was.and_then(Value::as_inline_table).unwrap_or(&none);
            write_changes(inner, was, parts);
        }
    }
    for (key, _) in old {
        if !new.contains_key(key) {
            table.remove(key);
        }
    }
}

// An entry of a list, as it stands in the file.
struct Entry {
    // As the app would write it, or `None` when it cannot be read.
    text: Option<String>,
    item: Item,
    // What follows its comma on the same line.
    comment: String,
}

fn entries_of(key: &str, in_file: Option<&Item>) -> Vec<Entry> {
    let entry = |(item, comment)| Entry {
        text: entry_text(key, &item),
        item,
        comment,
    };
    match in_file {
        Some(Item::ArrayOfTables(tables)) => {
            let items = tables.iter().cloned().map(Item::Table);
            items.map(|item| entry((item, String::new()))).collect()
        }
        Some(Item::Value(Value::Array(array))) => {
            let items = array.iter().cloned().map(Item::Value);
            let comments = comments_of(array).into_iter().skip(1);
            items.zip(comments).map(entry).collect()
        }
        Some(item) => {
            let mut item = item.clone();
            if let Some(value) = item.as_value_mut() {
                // A comment behind it would swallow the end of the list.
                value.decor_mut().clear();
            }
            vec![entry((item, String::new()))]
        }
        None => Vec::new(),
    }
}

// Entries that we could not read, and those that someone added since the file was loaded, are not
// the app's to remove. They stay behind the entries it knows.
fn write_list(table: &mut dyn TableLike, key: &str, old: &Array, new: &Array) {
    let in_file = table.get(key);
    let mut found = entries_of(key, in_file);
    // After a list in brackets, a [[rule]] added by hand would make the file unreadable.
    let as_tables = new.iter().all(Value::is_inline_table)
        && in_file.is_none_or(|item| item.is_array_of_tables() || item.is_table());

    let known = |text: &str| old.iter().any(|value| value.to_string() == text);
    let mut list = Vec::new();
    for value in new {
        let text = value.to_string();
        match found.iter().position(|e| e.text.as_ref() == Some(&text)) {
            Some(at) => list.push(found.remove(at)),
            // Someone took it out since.
            None if known(&text) => {}
            None => list.push(Entry {
                text: Some(text),
                item: Item::Value(value.clone()),
                comment: String::new(),
            }),
        }
    }
    found.retain(|e| e.text.as_ref().is_none_or(|text| !known(text)));
    list.append(&mut found);

    if list.is_empty() {
        table.remove(key);
    } else if as_tables {
        let mut tables = ArrayOfTables::new();
        for mut entry in list.into_iter().filter_map(|e| e.item.into_table().ok()) {
            // Tables are written by position, which would bring the old order back.
            entry.set_position(None);
            tables.push(entry);
        }
        match table.get_mut(key) {
            Some(item) => *item = Item::ArrayOfTables(tables),
            None => {
                table.insert(key, Item::ArrayOfTables(tables));
            }
        }
    } else {
        let array = match in_file {
            Some(Item::Value(Value::Array(array))) => array.clone(),
            _ => Array::new(),
        };
        set_like(table, key, Value::Array(refill(array, list)));
    }
}

fn refill(mut array: Array, list: Vec<Entry>) -> Array {
    let join = |comment: &str, gap: &str, line: &str| {
        // Without a new line the comment would swallow what follows.
        let rest = if comment.is_empty() || gap.contains('\n') {
            gap
        } else {
            line
        };
        format!("{comment}{rest}")
    };
    let mut comment = comments_of(&array).swap_remove(0);
    let end = split_comment(text_of(Some(array.trailing()))).1.to_string();
    array.clear();
    for entry in list {
        let Ok(mut value) = entry.item.into_value() else {
            continue;
        };
        let gap = value.decor().prefix();
        if gap.is_some() || !comment.is_empty() {
            let prefix = join(&comment, split_comment(text_of(gap)).1, "\n  ");
            value.decor_mut().set_prefix(prefix);
        }
        array.push_formatted(value);
        comment = entry.comment;
    }
    array.set_trailing(join(&comment, &end, "\n"));
    array
}

// The comment behind the opening bracket, and then the one behind each entry. The library keeps
// them in front of whatever comes next.
fn comments_of(array: &Array) -> Vec<String> {
    let gaps = array.iter().map(|value| value.decor().prefix());
    gaps.chain([Some(array.trailing())])
        .map(|gap| split_comment(text_of(gap)).0.to_string())
        .collect()
}

fn split_comment(gap: &str) -> (&str, &str) {
    match gap.find('\n') {
        Some(end) if gap[..end].contains('#') => gap.split_at(end),
        _ => ("", gap),
    }
}

fn text_of(gap: Option<&RawString>) -> &str {
    gap.and_then(RawString::as_str).unwrap_or("")
}

// An entry of a list as the app would write it, or `None` when it cannot be read.
fn entry_text(key: &str, item: &Item) -> Option<String> {
    let entry = item.clone().into_value().ok()?;
    let mut alone = Settings::default();
    alone.put(
        key,
        &Value::Array(Array::from_iter([entry])),
        &mut Vec::new(),
    );
    let list = alone.part(key)?.value();
    list.as_array()?.get(0).map(Value::to_string)
}

fn parse(bytes: &[u8]) -> Option<DocumentMut> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn set_like(table: &mut dyn TableLike, key: &str, mut value: Value) {
    // Replacing through get_mut keeps the key's own comments; insert would drop them.
    match table.get_mut(key) {
        Some(item) => {
            if let Some(old) = item.as_value() {
                *value.decor_mut() = old.decor().clone();
            }
            *item = Item::Value(value);
        }
        None => {
            table.insert(key, Item::Value(value));
        }
    }
}

pub(crate) fn number(value: &Value) -> Option<u32> {
    value.as_integer().and_then(|n| u32::try_from(n).ok())
}

// A file we cannot parse may be the user's only copy of their settings.
fn back_up(path: &Path, bytes: &[u8]) -> io::Result<()> {
    for n in 1..=MAX_BACKUPS {
        let suffix = if n == 1 {
            "bad".to_string()
        } else {
            format!("bad{n}")
        };
        let target = path.with_extension(format!("toml.{suffix}"));
        match new_private_file(&target) {
            Ok(mut file) => {
                file.write_all(bytes)?;
                return file.sync_all();
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::other(
        "no free name for a backup of the settings file",
    ))
}

/// Puts a new file in the place of `path`, which only the user can open if its drive can do that.
pub(crate) fn replace_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace(path, bytes, new_private_file)
}

/// Puts a new file in the place of `path`, which `create` makes under another name. On a failure
/// the old one stays as it was. A link at `path` is replaced, not followed.
pub(crate) fn replace(
    path: &Path,
    bytes: &[u8],
    create: impl Fn(&Path) -> io::Result<fs::File>,
) -> io::Result<()> {
    let (tmp, mut file) = new_beside(path, create)?;
    let written = file.write_all(bytes).and_then(|()| match file.sync_all() {
        // macOS says this for drives that cannot sync, though the write worked.
        Err(err) if err.kind() == io::ErrorKind::Unsupported => Ok(()),
        synced => synced,
    });
    drop(file);
    let result = written.and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    // Without this a power cut can bring the old file back. The new one is in place either way,
    // so a failure here is not one of the save.
    #[cfg(unix)]
    if result.is_ok() {
        let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty());
        let _ = fs::File::open(dir.unwrap_or(Path::new("."))).and_then(|dir| dir.sync_all());
    }
    result
}

fn new_beside(
    path: &Path,
    create: impl Fn(&Path) -> io::Result<fs::File>,
) -> io::Result<(PathBuf, fs::File)> {
    // Another copy of the app may be saving at the same time, and a crash may have left a file.
    let mut n = 0;
    loop {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(format!(".{}.{n}.tmp", std::process::id()));
        let tmp = path.with_file_name(name);
        match create(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(err) => return Err(err),
        }
    }
}

/// Makes a file that only the user can open and that is not there yet. A drive that cannot keep
/// files private, and on Windows another computer, gets an ordinary one.
pub(crate) fn new_private_file(path: &Path) -> io::Result<fs::File> {
    match create_private_file(path) {
        Err(NotPrivate::Drive) => fs::File::create_new(path),
        made => Ok(made?),
    }
}

// People link the settings file into a synced folder. The file the link leads to is replaced then,
// also when it is not there yet. A loop of links has already failed when the file was read.
// Not while running as administrator: any program of the person could have planted the link, to
// have a protected file replaced. The link itself is replaced then.
fn linked_to(mut path: PathBuf, elevated: bool) -> PathBuf {
    for _ in 0..if elevated { 0 } else { 40 } {
        let Ok(to) = fs::read_link(&path) else {
            break;
        };
        path = path.parent().unwrap_or(Path::new("")).join(to);
    }
    path
}

pub fn data_dir() -> PathBuf {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    resolve_data_dir(
        std::env::var_os("HOARDLING_DATA"),
        exe_dir.as_deref(),
        os_data_dir(),
    )
}

fn resolve_data_dir(env: Option<OsString>, exe_dir: Option<&Path>, os_dir: PathBuf) -> PathBuf {
    if let Some(dir) = env.filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    match exe_dir {
        Some(dir) if dir.join("portable").is_file() => dir.join("data"),
        _ => os_dir,
    }
}

fn os_data_dir() -> PathBuf {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let base = if cfg!(windows) {
        var("APPDATA").map(|d| PathBuf::from(d).join("Hoardling"))
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|h| PathBuf::from(h).join("Library/Application Support/Hoardling"))
    } else {
        linux_data_dir(var("XDG_DATA_HOME"), var("HOME"))
    };
    base.unwrap_or_else(|| PathBuf::from("data"))
}

// The XDG spec says a relative XDG_DATA_HOME must be ignored.
fn linux_data_dir(xdg: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    let xdg = xdg.map(PathBuf::from).filter(|p| p.is_absolute());
    xdg.or_else(|| home.map(|h| PathBuf::from(h).join(".local/share")))
        .map(|d| d.join("hoardling"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, text: &str) {
        fs::write(dir.join(FILE), text).unwrap();
    }

    fn read(dir: &Path) -> String {
        fs::read_to_string(dir.join(FILE)).unwrap()
    }

    // What the app does for each change.
    fn change(dir: &Path, how: impl FnOnce(&mut Settings)) -> Settings {
        let mut file = Settings::load(dir);
        how(&mut file.settings);
        file.save(dir).unwrap();
        file.settings
    }

    #[cfg(unix)]
    #[test]
    fn the_saved_file_is_only_for_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE);
        for before in [0o644, 0o400] {
            let _ = fs::remove_file(&path);
            write(dir.path(), "max_clips = 5\n");
            fs::set_permissions(&path, fs::Permissions::from_mode(before)).unwrap();
            change(dir.path(), |s| s.max_clips = Some(6));
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_file_is_replaced_and_the_link_stays() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let (data, synced) = (dir.path().join("data"), dir.path().join("synced"));
        fs::create_dir(&data).unwrap();
        fs::create_dir(&synced).unwrap();
        let target = synced.join("mine.toml");
        symlink("../synced/mine.toml", data.join(FILE)).unwrap();
        // The second time the file is there, the first time the link leads nowhere yet.
        for n in [5, 6] {
            change(&data, |s| s.max_clips = Some(n));
            assert!(fs::symlink_metadata(data.join(FILE)).unwrap().is_symlink());
            let text = fs::read_to_string(&target).unwrap();
            assert!(text.contains(&format!("max_clips = {n}")), "{text}");
        }
        assert_eq!(fs::read_dir(&data).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&synced).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn what_an_earlier_crash_left_does_not_stop_a_save_and_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("other");
        fs::write(&other, "keep me").unwrap();
        let pid = std::process::id();
        for name in [format!("{FILE}.{pid}.tmp"), format!("{FILE}.{pid}.0.tmp")] {
            std::os::unix::fs::symlink(&other, dir.path().join(name)).unwrap();
        }
        change(dir.path(), |s| s.max_clips = Some(5));
        assert!(read(dir.path()).contains("max_clips = 5"));
        assert_eq!(fs::read_to_string(&other).unwrap(), "keep me");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_not_followed_as_administrator() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join(FILE);
        std::os::unix::fs::symlink("protected", &link).unwrap();
        assert_eq!(linked_to(link.clone(), true), link);
        assert_eq!(linked_to(link, false), dir.path().join("protected"));
    }

    // Whoever can read the folder could otherwise have a protected file copied into it.
    #[cfg(unix)]
    #[test]
    fn nothing_is_copied_out_of_a_linked_file_as_administrator() {
        for text in ["secret = 1\n", "secret [damaged"] {
            let dir = tempfile::tempdir().unwrap();
            let (data, protected) = (dir.path().join("data"), dir.path().join("protected"));
            fs::create_dir(&data).unwrap();
            fs::write(&protected, text).unwrap();
            let mut loaded = Settings::load(&data);
            std::os::unix::fs::symlink(&protected, data.join(FILE)).unwrap();
            loaded.settings.max_clips = Some(5);
            let replaced = loaded.save_as(&data, true).unwrap();
            assert_eq!(replaced, text.contains("damaged"));
            assert!(!read(&data).contains("secret"));
            assert!(read(&data).contains("max_clips = 5"));
            assert_eq!(fs::read_dir(&data).unwrap().count(), 1);
            assert_eq!(fs::read_to_string(&protected).unwrap(), text);
        }
    }

    #[test]
    fn every_new_settings_file_is_only_for_the_user() {
        use hoardling_sys::volume::{Access, Links, access};
        let dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        crate::peers::tests::icacls(dir.path(), &["/grant", "*S-1-1-0:(OI)(CI)F"]);
        let mut loaded = Settings::load(dir.path());
        write(dir.path(), "not [toml");
        loaded.settings.max_clips = Some(5);
        loaded.save(dir.path()).unwrap();
        for name in [FILE, "settings.toml.bad"] {
            let got = access(&dir.path().join(name), Links::Refuse).unwrap();
            assert_eq!(got, Access::Private, "{name}");
        }
    }

    #[test]
    fn a_failed_replacement_keeps_the_old_file_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        // With the ending of the temporary file the name is too long to be created.
        let long = dir.path().join("x".repeat(250));
        fs::write(&long, "old").unwrap();
        assert!(replace_private(&long, b"new").is_err());
        assert_eq!(fs::read_to_string(&long).unwrap(), "old");
        // Here the temporary file is written and only the rename fails.
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("old"), "old").unwrap();
        assert!(replace_private(&folder, b"new").is_err());
        assert_eq!(fs::read_to_string(folder.join("old")).unwrap(), "old");
        // The key for sync asks for a private file or none.
        let refused = |_: &Path| Err(NotPrivate::Drive.into());
        assert!(replace(&dir.path().join("key"), b"new", refused).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn check_only_ordinary_files(drive: &Path) {
        let refused = create_private_file(&drive.join("private"));
        assert!(matches!(refused, Err(NotPrivate::Drive)), "{refused:?}");
        assert_eq!(fs::read_dir(drive).unwrap().count(), 0);
        new_private_file(&drive.join("ordinary")).unwrap();
        assert_eq!(fs::read_dir(drive).unwrap().count(), 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_drive_that_ignores_owners_gets_ordinary_files() {
        let drive = crate::peers::tests::Image::new("ExFAT", "off");
        let folder = drive.path().join("new");
        fs::create_dir(&folder).unwrap();
        check_only_ordinary_files(&folder);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs a drive with exFAT, and its path in HOARDLING_EXFAT"]
    fn a_drive_without_access_lists_gets_ordinary_files() {
        let drive = std::env::var("HOARDLING_EXFAT").unwrap();
        check_only_ordinary_files(tempfile::tempdir_in(drive).unwrap().path());
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = Settings::load(dir.path());
        assert_eq!(loaded.settings, Settings::default());
        assert!(loaded.problem.is_none());
        assert_eq!(loaded.settings.hotkey, "Alt+Shift+V");
        assert_eq!(loaded.settings.max_clips, Some(1000));
        assert_eq!(loaded.settings.max_clip_mb, 64);
    }

    #[test]
    fn accents_round_trip_and_bad_colours_fall_back_to_default() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "default", "system", "indigo", "teal", "pine", "yellow", "rust", "madder", "plum",
            "violet", "#2F6f62",
        ] {
            write(dir.path(), &format!("accent = \"{name}\"\n"));
            let loaded = Settings::load(dir.path());
            assert!(loaded.problem.is_none());
            assert_eq!(loaded.settings.accent.value().as_str(), Some(name));
        }
        for bad in [
            "true",
            "\"unknown\"",
            "\"#fff\"",
            "\"#+00000\"",
            "\"#000000ff\"",
        ] {
            write(dir.path(), &format!("accent = {bad}\n"));
            let loaded = Settings::load(dir.path());
            assert!(loaded.problem.unwrap().contains("accent"));
            assert_eq!(loaded.settings.accent, Accent::Default);
        }
        assert_eq!(Accent::System.rgb(None), None);
        assert_eq!(Accent::System.rgb(Some([12, 34, 56])), Some([12, 34, 56]));
    }

    #[test]
    fn only_a_new_installation_gets_the_menu() {
        let dir = tempfile::tempdir().unwrap();
        let look = |dir: &Path| Settings::load(dir).settings.look;
        assert_eq!(look(dir.path()), Look::Menu);
        // It keeps it, whatever else is saved first.
        for before in [None, Some(""), Some("# mine\n")] {
            let dir = tempfile::tempdir().unwrap();
            if let Some(before) = before {
                write(dir.path(), before);
            }
            change(dir.path(), |s| s.ocr = true);
            assert_eq!(look(dir.path()), Look::Menu, "{before:?}");
        }

        write(dir.path(), "ocr = true\n");
        assert_eq!(look(dir.path()), Look::Sheet);
        change(dir.path(), |s| s.ocr = false);
        assert_eq!(look(dir.path()), Look::Sheet);
        for look in Look::ALL {
            change(dir.path(), |s| s.look = look);
            assert_eq!(Settings::load(dir.path()).settings.look, look);
        }
    }

    #[test]
    fn partial_file_keeps_other_defaults() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "theme = \"dark\"\nmax_clips = 50\n");
        let loaded = Settings::load(dir.path());
        assert!(loaded.problem.is_none());
        let expect = Settings {
            look: Look::Sheet,
            theme: Theme::Dark,
            max_clips: Some(50),
            ..Settings::default()
        };
        assert_eq!(loaded.settings, expect);
    }

    #[test]
    fn zero_limit_means_unlimited_and_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "max_clips = 0\nmax_age_days = 30\n");
        let s = change(dir.path(), |s| s.ocr = true);
        assert_eq!((s.max_clips, s.max_age_days), (None, Some(30)));
        assert_eq!(Settings::load(dir.path()).settings, s);
    }

    #[test]
    fn invalid_value_falls_back_and_is_named() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "theme = \"purple\"\nmax_clip_mb = -4\nocr = true\n",
        );
        let loaded = Settings::load(dir.path());
        assert_eq!(loaded.settings.theme, Theme::System);
        assert!(loaded.settings.ocr && !loaded.pause_recording);
        let problem = loaded.problem.unwrap();
        assert!(problem.contains("theme") && problem.contains("max_clip_mb"));
    }

    #[test]
    fn custom_keys_are_loaded_and_saved() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "[keys]\ndelete = \"shift+ctrl+x\"\nfuture = \"y\"\n",
        );
        let s = change(dir.path(), |s| s.ocr = true);
        assert_eq!(s.keys.command("Ctrl+Shift+X"), Some("delete"));
        let text = read(dir.path());
        assert!(text.contains("future"));
    }

    #[test]
    fn unknown_keys_survive_a_save() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "theme = \"light\"\nflavour = \"mint\"\n[extra]\nn = 3\n",
        );
        change(dir.path(), |s| s.ocr = true);
        let text = read(dir.path());
        assert!(text.contains("flavour = \"mint\""));
        assert!(text.contains("[extra]\nn = 3"));
        assert!(text.contains("theme = \"light\""));
    }

    // An array that is never closed.
    const DAMAGED: &str = "max_clips = 5000\nskip_apps = [\"KeePass\"\n";

    #[test]
    fn a_damaged_file_stays_until_the_person_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), DAMAGED);
        let mut file = Settings::load(dir.path());
        assert!(file.pause_recording && file.unread.is_empty());
        assert_eq!(file.settings.max_clips, None);
        let problem = file.problem.clone().unwrap();
        assert!(problem.contains("recording is paused"), "{problem}");
        assert!(problem.contains(FILE), "{problem}");
        let cause = file.cause.clone().unwrap();
        assert!(problem.ends_with(&cause) && !cause.contains("paused"));

        assert!(!file.save(dir.path()).unwrap(), "nothing has changed");
        file.settings.theme = Theme::Dark;
        let refused = file.save(dir.path()).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::InvalidData);
        assert_eq!(read(dir.path()), DAMAGED);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(file.problem.is_some() && file.cause.is_some());

        file.pause_recording = false;
        assert!(file.save(dir.path()).unwrap(), "the new one is whole");
        assert_eq!((&file.problem, &file.cause), (&None, &None));
        file.settings.ocr = true;
        assert!(!file.save(dir.path()).unwrap());
        let kept = fs::read_to_string(dir.path().join("settings.toml.bad")).unwrap();
        assert_eq!(kept, DAMAGED);
        let next = Settings::load(dir.path());
        assert_eq!(next.problem, None);
        assert_eq!(next.settings.theme, Theme::Dark);
        assert_eq!(next.settings.max_clips, None, "limits stay off");
        assert_eq!(next.settings.max_clip_mb, help::NO_LIMIT);
    }

    #[test]
    fn a_damaged_file_can_be_mended_by_hand() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), DAMAGED);
        let mut file = Settings::load(dir.path());
        let mended = "max_clips = 5000\nskip_apps = [\"KeePass\"]\n";
        write(dir.path(), mended);
        file.settings.ocr = true;
        // Only the next start reads it.
        assert!(!file.save(dir.path()).unwrap() && file.problem.is_some());
        assert_eq!(read(dir.path()), format!("{mended}ocr = true\n"));
    }

    #[test]
    fn a_limit_that_cannot_be_read_removes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["\"5000\"", "-1", "2147483648", "99999999999", "5.0", "[5]"] {
            let body = format!(
                "max_clips = {bad}\nmax_age_days = {bad}\nmax_history_mb = {bad}\nmax_clip_mb = {bad}\n\n[kind_limits]\nimage = \"30\"\n\n[scheduled_backup]\nkeep = {bad}\n"
            );
            write(dir.path(), &body);
            let file = Settings::load(dir.path());
            let s = &file.settings;
            assert_eq!(s.max_clips, None, "{bad}");
            assert_eq!((s.max_age_days, s.max_history_mb), (None, None), "{bad}");
            assert_eq!(s.kind_limits, KindLimits::default());
            assert_eq!(s.max_clip_mb, help::NO_LIMIT, "{bad}");
            assert_eq!(s.scheduled_backup.keep, MOST_BACKUPS, "{bad}");
            let problem = file.problem.unwrap();
            for name in ["max_clips", "max_clip_mb", "scheduled_backup.keep"] {
                assert!(problem.contains(name), "{name}: {problem}");
            }
            assert!(!file.pause_recording);
            change(dir.path(), |s| s.ocr = true);
            assert_eq!(Settings::load(dir.path()).settings.max_clips, None);
        }
        write(dir.path(), "[scheduled_backup]\nkeep = 0\n");
        let kept = Settings::load(dir.path()).settings.scheduled_backup.keep;
        assert_eq!(kept, MOST_BACKUPS);
    }

    #[test]
    fn recording_pauses_when_a_privacy_rule_cannot_be_read() {
        let dir = tempfile::tempdir().unwrap();
        for (name, value) in [
            ("skip_apps", "[\"KeePass\", 5]"),
            ("only_apps", "[5]"),
            ("skip_windows", "{ a = 1 }"),
            ("skip_pages", "true"),
            ("skip_patterns", "[{ pattern = 'x', app = 5 }]"),
            ("skip_patterns", "[{ pattern = 'x', ap = 'word' }]"),
            ("app_formats", "[{ app = 'word', skp = ['rtf'] }]"),
            ("hide_text", "\"yes\""),
        ] {
            write(dir.path(), &format!("{name} = {value}\n"));
            let file = Settings::load(dir.path());
            assert!(file.pause_recording, "{name} = {value}");
            assert!(file.unread.iter().all(|id| id.contains(name)));
            assert!(!file.unread.is_empty());
            let problem = file.problem.unwrap();
            let start = format!("recording is paused, because {name} could not be read");
            assert!(problem.starts_with(&start), "{problem}");
        }
        for fine in [
            "",
            "theme = 'purple'\n",
            "skip_apps = 'KeePass'\nhide_text = true\n",
            "[keys]\ndelete = 'Enter'\nfold_clip = 'Ctrl+J'\n",
            "file_rules = [5]\n",
        ] {
            write(dir.path(), fine);
            assert!(!Settings::load(dir.path()).pause_recording, "{fine}");
        }
        fs::remove_file(dir.path().join(FILE)).unwrap();
        assert!(!Settings::load(dir.path()).pause_recording);
    }

    #[test]
    fn list_of_apps_never_sent_tells_if_it_was_read_whole() {
        let dir = tempfile::tempdir().unwrap();
        for (body, name) in [
            ("never_send_apps = ['KeePass', 5]\n", "never_send_apps"),
            ("never_send_apps = true\n", "never_send_apps"),
            ("never_send_app = ['KeePass']\n", "never_send_app"),
            ("Never-Send-Apps = ['KeePass']\n", "Never-Send-Apps"),
            (
                "[keys]\nnever_send_apps = ['KeePass']\n",
                "keys.never_send_apps",
            ),
        ] {
            write(dir.path(), body);
            let mut file = Settings::load(dir.path());
            assert_eq!(file.never_send(), None, "{body}");
            assert!(!file.pause_recording, "{body}");
            let problem = file.problem.clone().unwrap();
            let start = format!(
                "nothing is sent to other machines by itself, because {name} could not be read whole"
            );
            assert!(problem.starts_with(&start), "{problem}");
            let cause = file.cause.clone().unwrap();
            assert!(cause.starts_with(&format!("{name} could not")), "{cause}");
            file.never_send_is_cut = false;
            assert_eq!(file.never_send(), Some(&*file.settings.never_send_apps));
        }
        write(dir.path(), DAMAGED);
        assert_eq!(Settings::load(dir.path()).never_send(), None);
        for (fine, list) in [
            ("", texts(&[])),
            ("skip_apps = [5]\n", texts(&[])),
            ("never_send_apps = 'KeePass'\n", texts(&["KeePass"])),
        ] {
            write(dir.path(), fine);
            let file = Settings::load(dir.path());
            assert_eq!(file.never_send(), Some(&*list), "{fine}");
        }
    }

    #[test]
    fn every_unknown_name_is_reported_and_stays() {
        let dir = tempfile::tempdir().unwrap();
        for (body, name, pauses) in [
            ("skip_app = ['KeePass']\n", "skip_app", true),
            ("skip-apps = ['KeePass']\n", "skip-apps", true),
            ("Only_apps = ['word']\n", "Only_apps", true),
            ("hide_texts = true\n", "hide_texts", true),
            ("[keys]\nskip_apps = ['KeePass']\n", "keys.skip_apps", true),
            ("[keys]\napp_formats = []\n", "keys.app_formats", true),
            // This one could be a key, by its form.
            ("[keys]\nskip_apps = 'KeePass'\n", "keys.skip_apps", true),
            (
                "[kind_limits]\nhide_text = true\n",
                "kind_limits.hide_text",
                true,
            ),
            (
                "[[clean_replace]]\npattern = 'a'\nskip_windows = ['Bank']\n",
                "clean_replace[1].skip_windows",
                true,
            ),
            ("[newer]\nonly_here = 1\n", "newer.only_here", true),
            ("[newer]\nflavour = 'mint'\n", "newer", false),
            ("flavour = 'mint'\n", "flavour", false),
            ("[keys]\ntheme = 'dark'\n", "keys.theme", false),
        ] {
            write(dir.path(), body);
            let file = Settings::load(dir.path());
            assert_eq!(file.pause_recording, pauses, "{body}");
            assert_eq!(file.settings.max_clips, Some(1000), "{body}");
            let problem = file.problem.unwrap_or_default();
            assert!(problem.contains(name), "{body}: {problem}");
            assert_eq!(problem.starts_with("recording is paused"), pauses);
            let cause = file.cause.unwrap();
            assert!(cause.contains(name) && !cause.contains("paused"), "{cause}");
            change(dir.path(), |s| s.ocr = true);
            let text = read(dir.path());
            assert!(body.lines().all(|line| text.contains(line)), "{text}");
        }
        write(dir.path(), "[keys]\nskip_next = 'Ctrl+N'\n");
        assert_eq!(Settings::load(dir.path()).problem, None, "a command");
    }

    #[test]
    fn a_limit_under_another_name_removes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        for (body, name) in [
            ("max_clip = 0\n", "max_clip"),
            ("max-clips = 5000\n", "max-clips"),
            ("[keys]\nmax_clips = 5000\n", "keys.max_clips"),
            ("[keys]\nmax_clips = '5000'\n", "keys.max_clips"),
            ("[newer]\nmax_items = 3\n", "newer.max_items"),
        ] {
            write(dir.path(), body);
            change(dir.path(), |s| s.ocr = true);
            let file = Settings::load(dir.path());
            assert_eq!(file.settings.max_clips, None, "{body}");
            assert!(!file.pause_recording);
            let problem = file.problem.unwrap();
            assert!(problem.contains(name), "{body}: {problem}");
            let cause = file.cause.unwrap();
            assert!(cause.starts_with(&format!("{name} could not")), "{cause}");
        }
        write(dir.path(), "max_clips = 50\nmax_clip = 0\n");
        let file = Settings::load(dir.path());
        assert_eq!(file.settings.max_clips, Some(50));
        assert!(file.problem.unwrap().contains("max_clip is not known"));
        write(dir.path(), "max_age_days = 30\n");
        let file = Settings::load(dir.path());
        assert_eq!((file.settings.max_clips, file.problem), (Some(1000), None));
    }

    #[test]
    fn an_edit_by_hand_in_between_survives() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "max_clips = 50\ntheme = 'light'\nskip_apps = ['a', 'b']\n\n[keys]\ntext_upper = 'Ctrl+U'\n",
        );
        let mut file = Settings::load(dir.path());
        let edited = "max_clips = 9000\ntheme = 'light'\nskip_apps = ['b', 'by hand']\n\n[keys]\ntext_upper = 'Ctrl+U'\ntext_lower = 'Ctrl+L'\n\n[[skip_patterns]]\npattern = 'secret'\n";
        write(dir.path(), edited);
        file.settings.theme = Theme::Dark;
        file.save(dir.path()).unwrap();
        assert_eq!(
            read(dir.path()),
            edited.replace("'light'", "\"dark\""),
            "only the theme"
        );

        file.settings.skip_apps.push("c".to_string());
        let rule = PatternRule {
            pattern: "app".to_string(),
            app: None,
        };
        file.settings.skip_patterns.push(rule);
        file.settings.keys.bind("text-upper", None).unwrap();
        file.save(dir.path()).unwrap();
        let s = Settings::load(dir.path()).settings;
        assert_eq!(s.max_clips, Some(9000));
        assert_eq!(s.skip_apps, ["b", "c", "by hand"]);
        let patterns: Vec<_> = s.skip_patterns.iter().map(|p| p.pattern.as_str()).collect();
        assert_eq!(patterns, ["app", "secret"]);
        assert_eq!(s.keys.chord("text-upper"), "");
        assert_eq!(s.keys.chord("text-lower"), "Ctrl+L");
    }

    #[test]
    fn a_file_lost_while_the_app_runs_is_written_whole() {
        let dir = tempfile::tempdir().unwrap();
        for lost in [Some("broken ["), None] {
            write(dir.path(), "max_clips = 50\nskip_apps = ['KeePass']\n");
            let mut file = Settings::load(dir.path());
            match lost {
                Some(text) => write(dir.path(), text),
                None => fs::remove_file(dir.path().join(FILE)).unwrap(),
            }
            file.settings.ocr = true;
            file.save(dir.path()).unwrap();
            assert_eq!(Settings::load(dir.path()).settings, file.settings);
        }
        let kept = fs::read_to_string(dir.path().join("settings.toml.bad")).unwrap();
        assert_eq!(kept, "broken [");
    }

    #[test]
    fn changing_a_list_keeps_what_could_not_be_read() {
        let dir = tempfile::tempdir().unwrap();
        let body = "skip_apps = [\n  \"KeePass\", # passwords\n  5,\n  \"old\",\n]\n\n# cards\n[[skip_patterns]]\npattern = 'a' # first\n\n[[skip_patterns]]\npatern = 'b'\n\n[[skip_patterns]]\npattern = 'c'\nfrom_a_newer_version = true\n\n[ocr_languages]\nx = 1\n";
        write(dir.path(), body);
        let s = change(dir.path(), |s| {
            s.skip_apps = texts(&["new", "KeePass"]);
            s.skip_patterns.push(PatternRule {
                pattern: "d".to_string(),
                app: None,
            });
        });
        let text = read(dir.path());
        for kept in [
            "# passwords",
            "5",
            "# cards\n[[skip_patterns]]\npattern = 'a' # first\n",
        ] {
            assert!(text.contains(kept), "{kept}: {text}");
        }
        for kept in [
            "patern = 'b'",
            "from_a_newer_version = true",
            "[ocr_languages]\nx = 1",
        ] {
            assert!(text.contains(kept), "{kept}: {text}");
        }
        assert!(!text.contains("old"), "{text}");
        let back = Settings::load(dir.path());
        assert_eq!(back.settings, s);
        assert!(back.pause_recording, "the bad entries are still there");
    }

    #[test]
    fn a_comment_stays_with_its_entry() {
        let dir = tempfile::tempdir().unwrap();
        let body = "skip_apps = [ # mine\n  \"a\", # first\n  \"b\", # second\n  # above c\n  \"c\", # third\n]\n";
        write(dir.path(), body);
        change(dir.path(), |s| s.skip_apps = texts(&["c", "a", "d"]));
        assert_eq!(
            read(dir.path()),
            "skip_apps = [ # mine\n  # above c\n  \"c\", # third\n  \"a\", # first\n  \"d\",\n]\n"
        );

        for body in [body.replace('\n', "\r\n"), body.replace("\"c\",", "\"c\"")] {
            for list in [&["b", "c", "d"][..], &["c", "b"], &["d", "a"]] {
                write(dir.path(), &body);
                let s = change(dir.path(), |s| s.skip_apps = texts(list));
                let back = Settings::load(dir.path());
                assert_eq!((back.settings, back.problem), (s, None));
            }
        }
    }

    #[test]
    fn a_comment_behind_a_single_value_does_no_harm() {
        let dir = tempfile::tempdir().unwrap();
        for body in [
            "skip_apps = 'old' # why\nocr = true\n",
            "[[skip_apps]]\nx = 1 # why\n",
            "skip_apps = [ # none yet\n]\n",
        ] {
            write(dir.path(), body);
            let s = change(dir.path(), |s| s.skip_apps.insert(0, "new".to_string()));
            assert_eq!(Settings::load(dir.path()).settings, s, "{body}");
        }
    }

    #[test]
    fn rules_can_change_their_order() {
        let dir = tempfile::tempdir().unwrap();
        for body in [
            "[[skip_patterns]]\npattern = 'a'\n\n[[skip_patterns]]\npattern = 'b'\n\n[kind_limits]\nimage = 3\n",
            "skip_patterns = [{ pattern = 'a' }, { pattern = 'b' }]\n",
        ] {
            write(dir.path(), body);
            let s = change(dir.path(), |s| s.skip_patterns.reverse());
            assert_eq!(s.skip_patterns[0].pattern, "b");
            assert_eq!(Settings::load(dir.path()).settings, s);
        }
    }

    #[test]
    fn a_new_rule_can_be_followed_by_one_added_by_hand() {
        let dir = tempfile::tempdir().unwrap();
        let rule = |text: &str| PatternRule {
            pattern: text.to_string(),
            app: None,
        };
        change(dir.path(), |s| s.skip_patterns.push(rule("a")));
        let by_hand = "\n[[skip_patterns]]\npattern = 'b'\n";
        write(dir.path(), &(read(dir.path()) + by_hand));
        let file = Settings::load(dir.path());
        assert_eq!(file.problem, None);
        assert_eq!(file.settings.skip_patterns, [rule("a"), rule("b")]);

        change(dir.path(), |s| s.skip_patterns.clear());
        let left = "look = \"menu\"\n";
        assert_eq!(
            read(dir.path()),
            left,
            "an empty list would stand in the way"
        );
        write(dir.path(), by_hand);
        assert_eq!(Settings::load(dir.path()).problem, None);
    }

    #[test]
    fn a_group_path_is_changed_as_a_whole() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "active_group = ['Work', 'Invoices']\n");
        let s = change(dir.path(), |s| {
            s.active_group = texts(&["Home", "Invoices"])
        });
        assert_eq!(Settings::load(dir.path()).settings, s);
        change(dir.path(), |s| s.active_group.clear());
        assert_eq!(read(dir.path()), "");
    }

    #[test]
    fn an_unknown_key_without_a_chord_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "[keys]\nfold_clip = ''\npreview = ''\n");
        let problem = Settings::load(dir.path()).problem.unwrap();
        assert_eq!(problem, "keys.fold_clip is not a command");
    }

    #[test]
    fn save_leaves_only_the_file_behind() {
        let dir = tempfile::tempdir().unwrap();
        // Another copy of the app could be writing under this name.
        fs::create_dir(dir.path().join("settings.toml.tmp")).unwrap();
        change(dir.path(), |s| s.autostart = true);
        assert!(Settings::load(dir.path()).settings.autostart);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn save_puts_a_new_file_in_place_of_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "max_clips = 5\n");
        // Still names the old file, which a save that writes into it would change.
        let old = dir.path().join("old");
        fs::hard_link(dir.path().join(FILE), &old).unwrap();
        change(dir.path(), |s| s.autostart = true);
        assert_eq!(fs::read_to_string(old).unwrap(), "max_clips = 5\n");
    }

    #[test]
    fn save_creates_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a/b");
        change(&nested, |s| s.ocr = true);
        assert!(nested.join(FILE).is_file());
    }

    #[test]
    fn portable_marker_wins_over_os_folder() {
        let exe = tempfile::tempdir().unwrap();
        fs::write(exe.path().join("portable"), "").unwrap();
        let os = PathBuf::from("/os/folder");
        let got = resolve_data_dir(None, Some(exe.path()), os.clone());
        assert_eq!(got, exe.path().join("data"));
        let plain = tempfile::tempdir().unwrap();
        assert_eq!(resolve_data_dir(None, Some(plain.path()), os.clone()), os);
    }

    #[test]
    fn env_variable_wins_over_everything() {
        let exe = tempfile::tempdir().unwrap();
        fs::write(exe.path().join("portable"), "").unwrap();
        let got = resolve_data_dir(Some("/custom".into()), Some(exe.path()), "/os".into());
        assert_eq!(got, PathBuf::from("/custom"));
        let empty = resolve_data_dir(Some("".into()), None, "/os".into());
        assert_eq!(empty, PathBuf::from("/os"));
    }

    #[test]
    fn comments_and_order_survive_a_save() {
        let dir = tempfile::tempdir().unwrap();
        let head = "# my notes\nzeta = 1\ntheme = \"dark\" # keep\nalpha = 2\n";
        write(dir.path(), head);
        change(dir.path(), |s| s.autostart = true);
        let text = read(dir.path());
        assert!(text.starts_with(head), "{text}");
        assert!(text.contains("autostart = true"));
    }

    #[test]
    fn invalid_value_survives_saving_another_setting() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "theme = \"purple\"\nkeys = 3\n");
        change(dir.path(), |s| s.ocr = true);
        let text = read(dir.path());
        assert!(text.contains("theme = \"purple\""), "{text}");
        assert!(text.contains("keys = 3"), "{text}");
        assert!(text.contains("ocr = true"));
    }

    #[test]
    fn saving_nothing_changed_leaves_the_bytes_identical() {
        let dir = tempfile::tempdir().unwrap();
        let body = "# c\n\ntheme = 'dark'   # x\nmax_clips=0\nhotkey = \"alt+shift+v\"\nbad = [1,\n 2]\nocr = \"yes\"\n";
        write(dir.path(), body);
        Settings::load(dir.path()).save(dir.path()).unwrap();
        assert_eq!(read(dir.path()), body);
    }

    #[test]
    fn failed_backup_refuses_to_save() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "this is [not toml");
        fs::write(dir.path().join("settings.toml.bad"), "old").unwrap();
        for n in 2..=99 {
            fs::write(dir.path().join(format!("settings.toml.bad{n}")), "old").unwrap();
        }
        let mut file = Settings::load(dir.path());
        file.pause_recording = false;
        file.settings.ocr = true;
        assert!(file.save(dir.path()).is_err());
        let kept = read(dir.path());
        assert_eq!(kept, "this is [not toml");
    }

    #[test]
    fn backup_takes_the_next_free_name() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "broken [");
        fs::write(dir.path().join("settings.toml.bad"), "older").unwrap();
        let mut file = Settings::load(dir.path());
        file.pause_recording = false;
        file.settings.ocr = true;
        file.save(dir.path()).unwrap();
        let first = fs::read_to_string(dir.path().join("settings.toml.bad")).unwrap();
        let second = fs::read_to_string(dir.path().join("settings.toml.bad2")).unwrap();
        assert_eq!((first.as_str(), second.as_str()), ("older", "broken ["));
    }

    #[test]
    fn a_file_that_cannot_be_read_makes_save_fail() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(FILE)).unwrap();
        let mut file = Settings::load(dir.path());
        assert!(file.pause_recording);
        file.settings.ocr = true;
        assert!(file.save(dir.path()).is_err());
        assert!(dir.path().join(FILE).is_dir());
    }

    #[test]
    fn changed_key_is_written_beside_the_others() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "[keys]\n# mine\npaste = \"Ctrl+Enter\"\n");
        change(dir.path(), |s| {
            s.keys.bind("delete", Some("Ctrl+D")).unwrap()
        });
        let text = read(dir.path());
        assert!(
            text.starts_with("[keys]\n# mine\npaste = \"Ctrl+Enter\"\n"),
            "{text}"
        );
        assert!(text.contains("delete = \"Ctrl+D\""));
        let back = Settings::load(dir.path()).settings;
        assert_eq!(back.keys.chord("paste"), "Ctrl+Enter");
        assert_eq!(back.keys.chord("delete"), "Ctrl+D");
    }

    #[test]
    fn conflicting_chords_are_named_at_load() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "[keys]\ncopy_only = \"Enter\"\n");
        let problem = Settings::load(dir.path()).problem.unwrap();
        assert!(
            problem.contains("Enter") && problem.contains("paste"),
            "{problem}"
        );
        assert!(problem.contains("copy-only"), "{problem}");
    }

    #[test]
    fn every_setting_has_an_entry() {
        for key in Settings::KEYS {
            let id = key.replace('_', "-");
            // Set beside each script, so the settings screen does not list it.
            if *key == "scripts_off" {
                continue;
            }
            let control = help::entry(&id).map(|e| e.control);
            assert!(
                control.is_some_and(|c| c != Control::None),
                "{id}: {control:?}"
            );
        }
    }

    // What the first version of this file wrote, with a few values changed.
    #[test]
    fn old_settings_file_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let body = "hotkey = \"Ctrl+Alt+H\"\nmax_clips = 5000000\nmax_age_days = 0\nmax_clip_mb = 2000\nautostart = true\nsync = false\nocr = true\nscripts = false\nupdate_check = false\ntheme = \"dark\"\n\n[keys]\npaste = \"Enter\"\npaste_plain = \"Ctrl+Enter\"\npage_up = \"PageUp\"\npreview = \"Space\"\nkeep = \"Ctrl+K\"\n";
        write(dir.path(), body);
        let mut loaded = Settings::load(dir.path());
        loaded.save(dir.path()).unwrap();
        assert_eq!(read(dir.path()), body);
        // The build before this one gave Space to the preview, which the search field needs.
        assert!(loaded.problem.unwrap().contains("keys.preview"));
        let s = loaded.settings;
        assert_eq!(s.hotkey, "Ctrl+Alt+H");
        assert_eq!((s.max_clips, s.max_age_days), (Some(5_000_000), None));
        assert_eq!(s.max_clip_mb, 2000);
        assert!(s.autostart && s.ocr && !s.sync);
        assert_eq!(s.theme, Theme::Dark);
        assert_eq!(s.keys.command("Ctrl+Enter"), Some("paste-plain"));
        assert_eq!(s.keys, {
            let mut keys = Keymap::default();
            keys.bind("paste-plain", Some("Ctrl+Enter")).unwrap();
            keys.bind("keep", Some("Ctrl+K")).unwrap();
            keys
        });
    }

    fn texts(list: &[&str]) -> Vec<String> {
        list.iter().map(|text| text.to_string()).collect()
    }

    fn everything_changed() -> Settings {
        let mut keys = Keymap::default();
        keys.bind("delete", Some("Ctrl+D")).unwrap();
        keys.bind("clear", None).unwrap();
        keys.bind("text-upper", Some("Ctrl+U")).unwrap();
        keys.bind("text-chain:tidy_up", Some("Ctrl+T")).unwrap();
        Settings {
            hotkey: "Ctrl+Alt+H".to_string(),
            hotkey_again: HotkeyAgain::Next,
            open_at: OpenAt::Last,
            open_on: OpenOn::Last,
            stay_open: true,
            on_top: false,
            enter_does: EnterDoes::CopyOnly,
            click_does: ClickDoes::Paste,
            double_click_does: DoubleClickDoes::CopyOnly,
            row_height: 3,
            preview_width: 40,
            fixed_width: true,
            look: Look::Workbench,
            paper_slips: true,
            accent: Accent::Colour("teal".into()),
            theme: Theme::Light,
            theme_file: Some("C:\\themes\\warm \"2\".toml".to_string()),
            language: "pt-BR".to_string(),
            active_group: texts(&["Büro", "Rechnungen"]),
            paste_separator: "\t|\r\n".to_string(),
            type_delay: 0,
            plain_by_default: true,
            paste_moves_up: false,
            paste_delay: 250,
            app_keystrokes: vec![AppKeystrokes {
                app: "putty.exe".to_string(),
                copy: texts(&["Ctrl+Insert"]),
                paste: texts(&["Ctrl+B", "]"]),
            }],
            text_chain: vec![TextChain {
                name: "tidy_up".to_string(),
                steps: texts(&["trim-lines", "unique-lines"]),
            }],
            timestamp_format: "DD.MM.YYYY".to_string(),
            outside_editor: OutsideEditor {
                text: Some("/usr/local/bin/my editor".to_string()),
                image: None,
            },
            skip_apps: texts(&["KeePass*", "C:\\tools\\*"]),
            only_apps: texts(&["word"]),
            skip_windows: texts(&["*приватное*"]),
            skip_pages: texts(&["*.bank.example/*"]),
            skip_patterns: vec![PatternRule {
                pattern: "^\\d{16}$".to_string(),
                app: Some("excel".to_string()),
            }],
            app_formats: vec![AppFormats {
                app: "word".to_string(),
                keep: texts(&["text"]),
                skip: texts(&["rtf"]),
            }],
            record_origin: true,
            file_rules: vec![FileRule {
                app: None,
                pattern: Some("(?i)invoice".to_string()),
                group: texts(&["Work", "Invoices"]),
            }],
            clean_links: true,
            clean_empty_lines: true,
            clean_line_ends: true,
            clean_replace: vec![CleanReplace {
                pattern: "“|”".to_string(),
                replace: "\"".to_string(),
                app: None,
            }],
            clean_clipboard: true,
            max_clips: None,
            max_age_days: Some(90),
            max_history_mb: Some(500),
            kind_limits: KindLimits {
                image: Some(30),
                files: None,
                other: Some(7),
            },
            max_clip_mb: 8,
            clear_on_quit: true,
            kept_first: true,
            private_copies: AlwaysOn,
            hide_text: true,
            clear_clipboard_after: Some(45),
            encrypted_database: true,
            keys,
            command_hotkeys: vec![CommandHotkey {
                command: "text-chain:tidy_up".to_string(),
                keys: "Ctrl+Alt+T".to_string(),
            }],
            hotkeys_off_in: texts(&["mstsc.exe"]),
            win_v: true,
            scripts: true,
            scripts_off: texts(&["sort lines"]),
            outside_programs: true,
            programs: vec![Program {
                name: "jq".to_string(),
                path: "C:\\bin\\jq.exe".to_string(),
                args: texts(&["-r", ".a b"]),
            }],
            scheduled_backup: ScheduledBackup {
                every: Every::Week,
                folder: "D:\\backup".to_string(),
                keep: 3,
            },
            sync: true,
            never_send_apps: texts(&["signal"]),
            autostart: true,
            tray_icon: false,
            ocr: true,
            notice_on_copy: true,
            sound_on_copy: true,
            command_line: true,
            update_check: true,
            elevated_mode: true,
        }
    }

    #[test]
    fn every_value_survives_a_restart() {
        let (changed, default) = (everything_changed(), Settings::default());
        for key in Settings::KEYS.iter().filter(|k| **k != "private_copies") {
            let text = |s: &Settings| s.get(key).map(|v| v.to_string());
            assert_ne!(text(&changed), text(&default), "{key} is not covered");
        }
        let dir = tempfile::tempdir().unwrap();
        for settings in [&changed, &default, &changed] {
            change(dir.path(), |s| *s = settings.clone());
            let loaded = Settings::load(dir.path());
            assert_eq!(loaded.problem, None);
            assert_eq!(&loaded.settings, settings);
        }
    }

    #[test]
    fn values_pass_through_get_and_set() {
        let from = everything_changed();
        let mut to = Settings::default();
        for key in Settings::KEYS {
            let id = key.replace('_', "-");
            to.set(&id, from.get(&id).unwrap()).unwrap();
        }
        assert_eq!(to, from);
    }

    #[test]
    fn a_window_without_a_hotkey_stays_without_one() {
        let dir = tempfile::tempdir().unwrap();
        change(dir.path(), |s| s.hotkey.clear());
        for _ in 0..2 {
            let mut loaded = Settings::load(dir.path());
            assert_eq!(loaded.problem, None);
            assert_eq!(loaded.settings.hotkey, "");
            loaded.save(dir.path()).unwrap();
        }
    }

    #[test]
    fn nothing_is_written_when_nothing_changed() {
        let dir = tempfile::tempdir().unwrap();
        let new = dir.path().join("new");
        Settings::load(&new).save(&new).unwrap();
        assert!(!new.exists());

        write(
            dir.path(),
            "theme = \"dark\"\n[[skip_patterns]]\npattern = 'x'\n",
        );
        let path = dir.path().join(FILE);
        let long_ago = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(long_ago).unwrap();
        drop(file);
        Settings::load(dir.path()).save(dir.path()).unwrap();
        let written = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(written, long_ago);
    }

    #[test]
    fn only_changes_are_written() {
        let dir = tempfile::tempdir().unwrap();
        change(dir.path(), |s| {
            s.max_clips = None;
            s.kind_limits.image = Some(30);
        });
        let text = read(dir.path());
        let changed = "max_clips = 0\n\n[kind_limits]\nimage = 30\n";
        assert_eq!(text, format!("look = \"menu\"\n{changed}"));
    }

    #[test]
    fn a_bad_rule_leaves_the_others_in_force() {
        let dir = tempfile::tempdir().unwrap();
        let body = "skip_apps = [\"KeePass\", 5]\n\n[[skip_patterns]]\npattern = 'a'\n\n[[skip_patterns]]\npatern = 'b'\n\n[[skip_patterns]]\npattern = 'c'\napp = 'word'\n";
        write(dir.path(), body);
        let loaded = Settings::load(dir.path());
        let s = loaded.settings;
        assert_eq!(s.skip_apps, ["KeePass"]);
        let patterns: Vec<_> = s.skip_patterns.iter().map(|p| p.pattern.as_str()).collect();
        assert_eq!(patterns, ["a", "c"]);
        let problem = loaded.problem.unwrap();
        assert!(problem.contains("skip_apps[2]"), "{problem}");
        assert!(
            problem.contains("skip_patterns[2] needs pattern"),
            "{problem}"
        );
        change(dir.path(), |s| s.ocr = true);
        let with_ocr = body.replacen("\n\n", "\nocr = true\n\n", 1);
        assert_eq!(read(dir.path()), with_ocr);
    }

    fn hotkey_on(keys: &str) -> Value {
        let hotkey = InlineTable::from_iter([("command", "text-upper"), ("keys", keys)]);
        [hotkey].into_iter().collect()
    }

    #[test]
    fn hotkeys_are_checked_and_written_one_way() {
        let mut s = Settings::default();
        s.set("hotkey", "win+v".into()).unwrap();
        s.set("command-hotkeys", hotkey_on("shift+ctrl+u")).unwrap();
        assert_eq!(s.hotkey, "Cmd+V");
        assert_eq!(s.command_hotkeys[0].keys, "Ctrl+Shift+U");
    }

    #[test]
    fn a_refused_value_changes_nothing() {
        let mut s = everything_changed();
        let bad: [(&str, Value); 14] = [
            ("max-clip-mb", 0.into()),
            ("row-height", (-1).into()),
            ("hotkey", "Ctrl+".into()),
            ("hotkey", "Shift+A".into()),
            ("command-hotkeys", hotkey_on("Space")),
            ("theme", "purple".into()),
            ("private-copies", false.into()),
            ("skip-patterns", ["x"].into_iter().collect()),
            ("programs", InlineTable::from_iter([("name", "jq")]).into()),
            ("no-such-thing", true.into()),
            ("kind-limits", InlineTable::from_iter([("imgae", 3)]).into()),
            (
                "scheduled-backup",
                InlineTable::from_iter([("keep", 0)]).into(),
            ),
            (
                "scheduled-backup",
                InlineTable::from_iter([("keep", 101)]).into(),
            ),
            ("max-clips", 3_000_000_000_i64.into()),
        ];
        for (id, value) in bad {
            let message = s.set(id, value).unwrap_err();
            assert!(!message.is_empty(), "{id}");
            assert_eq!(s, everything_changed(), "{id}");
        }
    }

    #[test]
    fn comments_in_a_section_survive() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "# weekly\n[scheduled_backup]\n# the big disk\nfolder = 'D:' # mine\nevery = 'week'\n",
        );
        change(dir.path(), |s| {
            assert_eq!(s.scheduled_backup.every, Every::Week);
            s.scheduled_backup.every = Every::Day;
        });
        let text = read(dir.path());
        assert_eq!(
            text,
            "# weekly\n[scheduled_backup]\n# the big disk\nfolder = 'D:' # mine\nevery = \"day\"\n"
        );
    }

    #[test]
    fn binding_an_unknown_id_is_kept_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "[keys]\nfold_clip = \"ctrl+j\"\n");
        let loaded = Settings::load(dir.path());
        let s = loaded.settings;
        assert_eq!(s.keys.command("Ctrl+J"), Some("fold-clip"));
        assert_eq!(s.keys.unknown(), ["fold-clip"]);
        let problem = loaded.problem.unwrap();
        assert!(problem.contains("fold-clip"), "{problem}");
        change(dir.path(), |s| {
            s.keys.bind("another-one", Some("Ctrl+L")).unwrap()
        });
        let text = read(dir.path());
        assert_eq!(
            text,
            "[keys]\nfold_clip = \"ctrl+j\"\nanother_one = \"Ctrl+L\"\n"
        );
    }

    #[test]
    fn removed_keys_stay_removed() {
        let dir = tempfile::tempdir().unwrap();
        let body = "[keys]\ntext_upper = \"Ctrl+U\"\npaste = \"Ctrl+Enter\"\nkeep = 5\n";
        write(dir.path(), body);
        let s = change(dir.path(), |s| {
            s.keys.bind("text-upper", None).unwrap();
            s.keys.bind("paste", None).unwrap();
        });
        let text = read(dir.path());
        assert_eq!(text, "[keys]\npaste = \"\"\nkeep = 5\n");
        assert_eq!(Settings::load(dir.path()).settings, s);
    }

    #[test]
    fn a_key_name_with_hyphens_is_pointed_out() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "[keys]\npage-up = \"Ctrl+Up\"\n");
        let loaded = Settings::load(dir.path());
        let expect = Settings {
            look: Look::Sheet,
            ..Settings::default()
        };
        assert_eq!(loaded.settings, expect);
        assert!(loaded.problem.unwrap().contains("page_up"));
    }

    // "/xdg" is not an absolute path on Windows.
    #[cfg(unix)]
    #[test]
    fn relative_xdg_data_home_is_ignored() {
        let home = Some(OsString::from("/home/u"));
        let got = linux_data_dir(Some("rel/dir".into()), home.clone());
        assert_eq!(got, Some(PathBuf::from("/home/u/.local/share/hoardling")));
        let got = linux_data_dir(Some("/xdg".into()), home);
        assert_eq!(got, Some(PathBuf::from("/xdg/hoardling")));
        assert_eq!(linux_data_dir(None, None), None);
    }

    #[test]
    fn comments_above_changed_keys_survive() {
        let dir = tempfile::tempdir().unwrap();
        let body = "# how many to keep\nmax_clips = 50 # tuned\n\n# dark at night\ntheme = \"dark\"\n\n[keys]\n# my delete key\ndelete = \"Ctrl+D\" # careful\n";
        write(dir.path(), body);
        change(dir.path(), |s| {
            s.max_clips = Some(75);
            s.theme = Theme::Light;
            s.keys.bind("delete", Some("Ctrl+X")).unwrap();
        });
        let text = read(dir.path());
        let want = "# how many to keep\nmax_clips = 75 # tuned\n\n# dark at night\ntheme = \"light\"\n\n[keys]\n# my delete key\ndelete = \"Ctrl+X\" # careful\n";
        assert_eq!(text, want);
    }
}
