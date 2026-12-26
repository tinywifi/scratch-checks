use crate::help::{self, Control, Entry};
use crate::keymap::{global_hotkey, normalize};
use crate::settings::{Settings, replace};
use crate::settings_view::stricter;
use std::fs;
use std::io::Read;
use std::path::Path;
use toml_edit::{DocumentMut, InlineTable, Item, Value};

const HEADER: &str = "# Hoardling settings, written by version ";
const MAX_BYTES: u64 = 1 << 20;
const MAX_ENTRIES: usize = 1000;
// For names this version does not know. Values are never cut.
const SHOWN_NAMES: usize = 20;
const SHOWN_CHARS: usize = 60;

// Lists in which the order can matter.
const ORDERED: [&str; 2] = ["app_formats", "file_rules"];

// Every setting stands in exactly one of these five lists. One that stands in none is neither
// exported nor imported.
const TAKEN: [&str; 45] = [
    "paste_separator",
    "type_delay",
    "plain_by_default",
    "paste_moves_up",
    "paste_delay",
    "text_chain",
    "timestamp_format",
    "fixed_width",
    "skip_apps",
    "only_apps",
    "skip_windows",
    "skip_pages",
    "skip_patterns",
    "app_formats",
    "file_rules",
    "clean_links",
    "clean_empty_lines",
    "clean_line_ends",
    "max_clip_mb",
    "kept_first",
    "hide_text",
    "clear_clipboard_after",
    "hotkey",
    "hotkey_again",
    "open_at",
    "open_on",
    "stay_open",
    "on_top",
    "enter_does",
    "click_does",
    "double_click_does",
    "row_height",
    "preview_width",
    "look",
    "paper_slips",
    "accent",
    "theme",
    "language",
    "keys",
    "hotkeys_off_in",
    "never_send_apps",
    "tray_icon",
    "ocr",
    "notice_on_copy",
    "sound_on_copy",
];

// Paths, and groups of this history. They are not exported either.
const OF_THIS_COMPUTER: [&str; 5] = [
    "programs",
    "outside_editor",
    "theme_file",
    "scheduled_backup",
    "active_group",
];

// What acts by itself, opens the computer to others, or decides what is typed or recorded.
const ACTS: [&str; 13] = [
    "scripts",
    "outside_programs",
    "command_line",
    "sync",
    "elevated_mode",
    "update_check",
    "win_v",
    "autostart",
    "clean_clipboard",
    "clean_replace",
    "app_keystrokes",
    "command_hotkeys",
    "record_origin",
];

// These remove or lock the history, and turning them off keeps more of it.
const HISTORY: [&str; 2] = ["clear_on_quit", "encrypted_database"];

const LIMITS: [&str; 4] = ["max_clips", "max_age_days", "max_history_mb", "kind_limits"];

// Commands that delete, press Enter in another program, or end the undo time of deleted clips.
// A file may not move their keys.
const OWN_KEYS: [&str; 8] = [
    "delete",
    "clear-history",
    "forget-deleted",
    "delete-group",
    "wipe-after-paste",
    "set-expiry",
    "paste-enter",
    "quit",
];

pub struct Change {
    pub id: &'static str,
    pub label: &'static str,
    pub old: String,
    pub new: String,
    /// What the person should know before saying yes. To be shown with the change.
    pub warning: Option<&'static str>,
    was: Value,
    value: Value,
}

pub struct LeftOut {
    pub label: &'static str,
    pub why: &'static str,
}

/// What an import would do. It shows rules, so it has no `Debug` and must not be logged.
pub struct Plan {
    /// Set when the file is from a newer version.
    pub note: Option<&'static str>,
    /// Those that weaken privacy come first, then the others with a warning.
    pub changes: Vec<Change>,
    pub left_out: Vec<LeftOut>,
    /// Names this version does not know, safe to show.
    pub unknown: Vec<String>,
}

// Every setting with its name in the file, but the one that cannot be changed.
fn settings_of(settings: &Settings) -> impl Iterator<Item = (&'static Entry, String, Value)> {
    help::offered()
        .filter(|e| e.control != Control::None && e.id != "private-copies")
        .filter_map(|e| Some((e, e.id.replace('-', "_"), settings.get(e.id)?)))
}

// Whether somebody has decided what a file may do with this setting.
fn classified(key: &str) -> bool {
    [&TAKEN[..], &LIMITS, &ACTS, &HISTORY, &OF_THIS_COMPUTER]
        .iter()
        .any(|list| list.contains(&key))
}

pub fn export(settings: &Settings, path: &Path) -> Result<(), String> {
    let mut doc = DocumentMut::new();
    for (_, key, value) in settings_of(settings) {
        if classified(&key) && !OF_THIS_COMPUTER.contains(&key.as_str()) {
            doc.insert(&key, Item::Value(value));
        }
    }
    let text = format!("{HEADER}{}\n{doc}", env!("CARGO_PKG_VERSION"));
    // It is made to be taken along, so like any export it gets the permissions of its folder.
    replace(path, text.as_bytes(), |path| fs::File::create_new(path)).map_err(|_| {
        "The settings could not be written. Choose another folder and try again.".to_string()
    })
}

// The version that wrote the file, and what it holds.
fn open(path: &Path) -> Result<(semver::Version, DocumentMut), &'static str> {
    const UNREADABLE: &str = "The file could not be read. Check that it is there and try again.";
    const FOREIGN: &str = "This file is not a Hoardling settings file. Choose one that was made with Export settings.";
    const DAMAGED: &str = "The file is damaged, so nothing was changed. Export the settings again and use the new file.";

    // Opening a pipe would wait for ever.
    if !fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return Err(UNREADABLE);
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|_| UNREADABLE)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("The file is larger than 1 MB, so it is not a settings file from Hoardling.");
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let version = bytes
        .strip_prefix(HEADER.as_bytes())
        .and_then(|rest| rest.split(|&b| b == b'\n').next())
        .and_then(|line| std::str::from_utf8(line).ok())
        .and_then(|line| semver::Version::parse(line.trim_end()).ok())
        .ok_or(FOREIGN)?;
    let doc = std::str::from_utf8(bytes)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or(DAMAGED)?;
    Ok((version, doc))
}

pub fn read(path: &Path, current: &Settings) -> Result<Plan, String> {
    let (version, doc) = open(path)?;
    let ours = semver::Version::parse(env!("CARGO_PKG_VERSION"));
    let note = ours.is_ok_and(|ours| version > ours).then_some(
        "The file is from a newer version of Hoardling. Only what this version understands is listed.",
    );

    let mut plan = Plan {
        note,
        changes: Vec::new(),
        left_out: Vec::new(),
        unknown: Vec::new(),
    };
    let known: Vec<String> = settings_of(current).map(|(_, key, _)| key).collect();
    for (name, _) in doc.iter() {
        if name != "private_copies" && !known.iter().any(|key| key == name) {
            plan.unknown.push(name.to_string());
        }
    }
    // With everything taken so far, because a kind of clips can go by the limit for all of them.
    let mut after = current.clone();
    for (entry, key, old) in settings_of(current) {
        let Some(Ok(mut value)) = doc.get(&key).cloned().map(Item::into_value) else {
            continue;
        };
        if key == "keys" {
            keep_known_keys(&mut value, current, &mut plan);
        }
        let mut changed = after.clone();
        let fits = !too_long(&value) && changed.set(entry.id, value).is_ok();
        let new = changed.get(entry.id).filter(|_| fits);
        if new.as_ref().is_some_and(|new| same(new, &old)) {
            continue;
        }
        let deletes = stricter(current, &changed);
        match (refusal(&key, new.as_ref(), deletes), new) {
            (None, Some(value)) => {
                plan.changes.push(Change {
                    id: entry.id,
                    label: entry.label,
                    old: words(&key, &old, &value),
                    new: words(&key, &value, &old),
                    warning: warning(&key, &old, &value),
                    was: old,
                    value,
                });
                after = changed;
            }
            (why, _) => plan.left_out.push(LeftOut {
                label: entry.label,
                why: why.unwrap_or(NOT_UNDERSTOOD),
            }),
        }
    }
    plan.changes
        .sort_by_key(|change| (change.warning != Some(WEAKER), change.warning.is_none()));
    name_safely(&mut plan.unknown);
    Ok(plan)
}

/// Changes what the plan lists and nothing else. A setting that was changed since `read` stays as
/// it is, and so does a limit that would delete clips because of such a change. Their labels are
/// returned.
#[must_use]
pub fn apply(plan: &Plan, settings: &mut Settings) -> Vec<&'static str> {
    let before = settings.clone();
    let mut skipped = Vec::new();
    for change in &plan.changes {
        let mut changed = settings.clone();
        let is_as_it_was = settings
            .get(change.id)
            .is_some_and(|v| same(&v, &change.was));
        if is_as_it_was
            && changed.set(change.id, change.value.clone()).is_ok()
            && !stricter(&before, &changed)
        {
            *settings = changed;
        } else {
            skipped.push(change.label);
        }
    }
    skipped
}

const NOT_UNDERSTOOD: &str =
    "The file holds something here that this version cannot use. Set it yourself if you need it.";

// Why a value from a file is not taken over. `new` is `None` when it cannot be used at all, and
// `deletes` says that with it some clips are kept for a shorter time, or fewer of them.
fn refusal(key: &str, new: Option<&Value>, deletes: bool) -> Option<&'static str> {
    // Turning this off is always safe.
    let off = key == "record_origin" && new.and_then(Value::as_bool) == Some(false);
    if OF_THIS_COMPUTER.contains(&key) {
        return Some("It belongs to the computer it was set on.");
    }
    if ACTS.contains(&key) && !off {
        return Some(
            "A file must not change what runs, listens, types or records on this computer. Change it here if you want it.",
        );
    }
    if HISTORY.contains(&key) {
        return Some("It can delete or lock your history. Change it here if you want it.");
    }
    if !classified(key) {
        return Some("This version does not let a file change it. Change it here if you want it.");
    }
    let new = new?;
    let text = new.as_str().unwrap_or("");
    if deletes {
        return Some(match key {
            "kind_limits" => {
                "It could delete clips that you have now. A kind without a limit of its own goes by “Keep history for”. Set the limits here if you want them."
            }
            _ => "It could delete clips that you have now. Set the limit here if you want it.",
        });
    }
    let typed = match key {
        "paste_separator" => {
            text.chars().count() > 8 || !text.chars().all(|c| " \t\n,;|-_./:".contains(c))
        }
        // The letters of the date and time, and no words.
        "timestamp_format" => text
            .chars()
            .any(|c| c.is_control() || c.is_alphabetic() && !"YMDHmsTZ".contains(c)),
        _ => false,
    };
    if typed {
        return Some(
            "It holds text that would be pasted into other apps. Type it here if you want it.",
        );
    }
    if key == "hotkey" && global_hotkey(text).is_ok_and(|found| found.warning.is_some()) {
        return Some("It would take a key away from other apps. Set it here if you want it.");
    }
    None
}

const WEAKER: &str =
    "It weakens your privacy: something may no longer be left out, hidden or cleared as it was.";

fn warning(key: &str, old: &Value, new: &Value) -> Option<&'static str> {
    match key {
        _ if weakens(key, old, new) => Some(WEAKER),
        "enter_does" if new.as_str() == Some("paste-enter") => Some(
            "Enter will also press Enter in the other program, which can run a command in a terminal.",
        ),
        "file_rules" if new.as_array().is_some_and(|rules| !rules.is_empty()) => Some(
            "New clips that match go into a group automatically, where the history limits and clearing leave them.",
        ),
        _ => None,
    }
}

fn weakens(key: &str, old: &Value, new: &Value) -> bool {
    let list = |v: &Value| -> Vec<String> {
        let entries = v.as_array().into_iter().flatten();
        entries
            .map(Value::to_string)
            .map(|s| s.trim().to_string())
            .collect()
    };
    let (was, is) = (list(old), list(new));
    let lost = was.iter().any(|entry| !is.contains(entry));
    // 0 means never.
    let seconds = |v: &Value| v.as_integer().filter(|&n| n > 0).unwrap_or(i64::MAX);
    match key {
        "skip_apps" | "skip_windows" | "skip_pages" | "skip_patterns" | "never_send_apps" => lost,
        // An empty list records every app.
        "only_apps" => !was.is_empty() && (is.is_empty() || is.iter().any(|e| !was.contains(e))),
        // The order can matter, so only adding at the end is known to be harmless.
        "app_formats" => !is.starts_with(&was),
        "hide_text" => old.as_bool() == Some(true) && new.as_bool() == Some(false),
        "clear_clipboard_after" => seconds(old) < seconds(new),
        _ => false,
    }
}

fn same(a: &Value, b: &Value) -> bool {
    a.to_string() == b.to_string()
}

fn too_long(value: &Value) -> bool {
    match value {
        Value::Array(list) => list.len() > MAX_ENTRIES || list.iter().any(too_long),
        Value::InlineTable(table) => {
            table.len() > MAX_ENTRIES || table.iter().any(|(_, v)| too_long(v))
        }
        _ => false,
    }
}

// Takes out the commands this version does not know and those in `OWN_KEYS`. This computer keeps
// its own keys for both.
fn keep_known_keys(value: &mut Value, current: &Settings, plan: &mut Plan) {
    let Some(table) = value.as_inline_table() else {
        return;
    };
    let split = |key: &str| {
        let (name, which) = key.split_at(key.find(':').unwrap_or(key.len()));
        (name.replace('_', "-"), which.to_string())
    };
    let command = |name: &str| help::entry(name).filter(|e| e.control == Control::None);
    let mut taken = InlineTable::new();
    for (key, chord) in table {
        let (name, which) = split(key);
        let Some(entry) = command(&name) else {
            plan.unknown.push(format!("keys.{key}"));
            continue;
        };
        if !OWN_KEYS.contains(&entry.id) {
            taken.insert(key, chord.clone());
            continue;
        }
        let asked = chord
            .as_str()
            .map(|c| normalize(c).unwrap_or(c.to_string()));
        if asked.as_deref() != Some(current.keys.chord(&(name + which.as_str()))) {
            plan.left_out.push(LeftOut {
                label: entry.label,
                why: "A file must not move keys that delete clips, quit or press Enter. Your own key stays.",
            });
        }
    }
    let here = current.get("keys");
    for (key, chord) in here.iter().filter_map(Value::as_inline_table).flatten() {
        let (name, _) = split(key);
        if command(&name).is_none_or(|e| OWN_KEYS.contains(&e.id)) {
            taken.insert(key, chord.clone());
        }
    }
    *value = Value::InlineTable(taken);
}

// A value for people, nothing cut off. Of a table only what differs from `other` is told, and of
// most lists what differs comes first.
fn words(key: &str, value: &Value, other: &Value) -> String {
    let control = help::entry(&key.replace('_', "-")).map(|e| e.control);
    let zero = match control {
        Some(Control::Number {
            zero_means_none: true,
            ..
        }) => Some("no limit"),
        _ if key == "kind_limits" => Some("like all clips"),
        _ => None,
    };
    match value {
        Value::String(text) if matches!(control, Some(Control::Choice(_))) => shown(text.value()),
        Value::Array(list) if !list.is_empty() => {
            let mut entries: Vec<String> = list.iter().map(|v| one(v, None)).collect();
            if !ORDERED.contains(&key) {
                let had: Vec<String> = other
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|v| one(v, None))
                    .collect();
                entries.sort_by_key(|entry| had.contains(entry));
            }
            let count = entries.len();
            let noun = if count == 1 { "entry" } else { "entries" };
            format!("{count} {noun}: {}", entries.join("; "))
        }
        Value::InlineTable(table) => {
            let empty = InlineTable::new();
            let other = other.as_inline_table().unwrap_or(&empty);
            // Also the names that only the other side has, so that a removed key is named.
            let gone = other.iter().filter(|(name, _)| !table.contains_key(name));
            table
                .iter()
                .map(|(name, _)| name)
                .chain(gone.map(|(name, _)| name))
                .filter(|name| {
                    table.get(name).map(Value::to_string) != other.get(name).map(Value::to_string)
                })
                .map(|name| {
                    let now = table.get(name).map(|v| one(v, zero));
                    format!("{}: {}", shown(name), now.as_deref().unwrap_or("not set"))
                })
                .collect::<Vec<_>>()
                .join(", ")
        }
        _ => one(value, zero),
    }
}

// `zero` is what 0 reads as, if it is more than a number.
fn one(value: &Value, zero: Option<&str>) -> String {
    match value {
        Value::Boolean(on) => if *on.value() { "on" } else { "off" }.to_string(),
        Value::Integer(n) => match (n.value(), zero) {
            (0, Some(zero)) => zero.to_string(),
            (n, _) => n.to_string(),
        },
        Value::String(text) if text.value().is_empty() => "not set".to_string(),
        Value::String(text) => format!("\"{}\"", shown(text.value())),
        Value::Array(list) if list.is_empty() => "none".to_string(),
        Value::Array(list) => {
            let entries: Vec<String> = list.iter().map(|v| one(v, None)).collect();
            entries.join(", ")
        }
        Value::InlineTable(table) => table
            .iter()
            .map(|(name, v)| format!("{} {}", shown(name), one(v, zero)))
            .filter(|part| !part.ends_with(" not set") && !part.ends_with(" none"))
            .collect::<Vec<_>>()
            .join(" "),
        _ => "?".to_string(),
    }
}

// Text from a file, made fit to show: on one line, with nothing that is invisible or turns the
// line around, and with no quote that could be taken for the end of it.
fn shown(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            c if invisible(c) => out.push_str(&format!("<U+{:04X}>", u32::from(c))),
            c => out.push(c),
        }
    }
    out
}

fn invisible(c: char) -> bool {
    c.is_control()
        || c.is_whitespace() && c != ' '
        || matches!(
            c,
            '\u{ad}'
                | '\u{34f}'
                | '\u{61c}'
                | '\u{115f}'
                | '\u{1160}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{3164}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{ffa0}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e007f}'
                | '\u{e0100}'..='\u{e01ef}'
        )
}

fn name_safely(names: &mut Vec<String>) {
    let more = names.len().saturating_sub(SHOWN_NAMES);
    names.truncate(SHOWN_NAMES);
    for name in names.iter_mut() {
        let start: String = name.chars().take(SHOWN_CHARS).collect();
        let cut = if start.len() < name.len() { "…" } else { "" };
        *name = shown(&start) + cut;
    }
    if more > 0 {
        names.push(format!("and {more} more"));
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use std::fs;

    const HEAD: &str = "# Hoardling settings, written by version 0.0.1\n";

    fn plan_of(body: &str, current: &Settings) -> Plan {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("in.toml");
        fs::write(&path, format!("{HEAD}{body}")).unwrap();
        read(&path, current).ok().unwrap()
    }

    fn refusal(bytes: &[u8]) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("in.toml");
        fs::write(&path, bytes).unwrap();
        read(&path, &Settings::default()).err().unwrap()
    }

    fn set(settings: &mut Settings, body: &str) {
        let plan = plan_of(body, settings);
        assert!(apply(&plan, settings).is_empty());
    }

    fn ids(plan: &Plan) -> Vec<&str> {
        plan.changes.iter().map(|c| c.id).collect()
    }

    #[test]
    fn an_export_can_be_imported() {
        let mut from = Settings::default();
        from.max_clips = None;
        from.ocr = true;
        from.skip_apps = vec!["KeePass".into()];
        from.keys.bind("copy-only", Some("Ctrl+D")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.toml");
        fs::write(&path, "old").unwrap();
        export(&from, &path).unwrap();
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        let text = fs::read_to_string(&path).unwrap();
        let first = text.lines().next().unwrap();
        assert!(
            first.starts_with("# Hoardling settings, written by version "),
            "{first}"
        );

        let mut to = Settings::default();
        let plan = read(&path, &to).ok().unwrap();
        assert!(plan.note.is_none() && plan.left_out.is_empty() && plan.unknown.is_empty());
        assert!(apply(&plan, &mut to).is_empty());
        assert!(to == from);
        assert!(read(&path, &to).ok().unwrap().changes.is_empty());
    }

    #[test]
    fn export_holds_no_paths_of_this_computer() {
        let mut s = Settings::default();
        s.theme_file = Some("/home/me/warm.toml".into());
        s.outside_editor.text = Some("/home/me/editor".into());
        s.scheduled_backup.folder = "/home/me/backup".into();
        s.active_group = vec!["homework".into()];
        s.programs = vec![crate::settings::Program {
            name: "jq".into(),
            path: "/home/me/jq".into(),
            args: Vec::new(),
        }];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.toml");
        export(&s, &path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("home"), "{text}");
    }

    #[test]
    fn a_failed_export_says_so_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.toml");
        fs::create_dir(&path).unwrap();
        assert!(export(&Settings::default(), &path).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn import_cannot_switch_on_what_acts_or_opens() {
        let body = "scripts = true\noutside_programs = true\nprograms = [{ name = 'a', path = '/a' }]\n\
            command_line = true\nsync = true\nelevated_mode = true\nupdate_check = true\nwin_v = true\n\
            autostart = true\nrecord_origin = true\nclear_on_quit = true\nencrypted_database = true\n\
            clean_clipboard = true\nclean_replace = [{ pattern = 'a', replace = 'b' }]\n\
            app_keystrokes = [{ app = 'term', paste = ['Enter'] }]\n\
            command_hotkeys = [{ command = 'quit', keys = 'Ctrl+Q' }]\ntheme_file = '//host/x'\n\
            scheduled_backup = { every = 'day', folder = '//host/x' }\noutside_editor = { text = '/a' }\n\
            active_group = ['g']\nmax_clips = 5\nmax_age_days = 1\nmax_history_mb = 1\n\
            kind_limits = { image = 1 }\npaste_separator = \"; rm x\\n\"\n\
            timestamp_format = \"YYYY\\nx\"\nhotkey = 'Ctrl+Alt+E'\nsync = 'broken'\n";
        let body = body.replace("sync = true\n", "");
        let mut now = Settings::default();
        let plan = plan_of(&body, &now);
        let hotkey_warns = !cfg!(target_os = "macos");
        let harmless: &[&str] = if hotkey_warns { &[] } else { &["hotkey"] };
        assert_eq!(ids(&plan), harmless);
        assert_eq!(plan.left_out.len(), 21 - usize::from(!hotkey_warns));
        assert_eq!(plan.unknown.len(), 6);
        assert!(apply(&plan, &mut now).is_empty());
        if hotkey_warns {
            assert!(now == Settings::default());
        }
    }

    #[test]
    fn import_may_switch_off_recording_of_origin_and_loosen_limits() {
        let mut now = Settings::default();
        now.record_origin = true;
        now.max_age_days = Some(3);
        set(
            &mut now,
            "record_origin = false\nmax_age_days = 9\nmax_clips = 0\n",
        );
        assert!(!now.record_origin);
        assert_eq!((now.max_age_days, now.max_clips), (Some(9), None));
    }

    #[test]
    fn a_file_never_makes_a_kind_go_by_a_stricter_limit() {
        let with = |age, image| {
            let mut settings = Settings::default();
            settings.max_age_days = age;
            settings.kind_limits.image = image;
            settings
        };
        // The file has no limit for images, so the 30 days would hold for them too.
        let mut now = with(Some(30), Some(365));
        let file = "max_age_days = 30\nkind_limits = { image = 0 }\n";
        let plan = plan_of(file, &now);
        assert_eq!(ids(&plan), [""; 0]);
        let [left] = &plan.left_out[..] else {
            panic!("{}", plan.left_out.len());
        };
        assert_eq!(left.label, "Limits by kind");
        assert!(left.why.contains("could delete clips"), "{}", left.why);
        assert!(left.why.contains("Keep history for"), "{}", left.why);
        assert!(apply(&plan, &mut now).is_empty());
        assert_eq!(now.kind_limits.image, Some(365));

        // Here they are kept longer than before, and the list says what holds for them.
        let mut now = with(Some(30), Some(20));
        let plan = plan_of(file, &now);
        assert_eq!(plan.changes[0].new, "image: like all clips");
        assert!(apply(&plan, &mut now).is_empty());
        assert_eq!(now.kind_limits.image, None);

        // Together with a longer time for all clips nothing goes sooner, and without it the images do.
        let file = "max_age_days = 365\nkind_limits = { image = 0 }\n";
        let mut now = with(Some(30), Some(365));
        let plan = plan_of(file, &now);
        assert_eq!(ids(&plan), ["max-age-days", "kind-limits"]);
        let mut changed = with(Some(40), Some(365));
        assert_eq!(
            apply(&plan, &mut changed),
            ["Keep history for", "Limits by kind"]
        );
        assert!(changed == with(Some(40), Some(365)));
        assert!(apply(&plan, &mut now).is_empty());
        assert!(now == with(Some(365), None));
    }

    #[test]
    fn import_lists_changes_first_and_applies_only_those() {
        let now = Settings::default();
        let plan = plan_of("theme = 'dark'\nocr = true\nmax_age_days = 0\n", &now);
        let c = &plan.changes[0];
        assert_eq!(
            (c.label, c.old.as_str(), c.new.as_str()),
            ("Light or dark", "system", "dark")
        );
        assert_eq!(
            (plan.changes[1].old.as_str(), plan.changes[1].new.as_str()),
            ("off", "on")
        );
        assert_eq!(ids(&plan), ["theme", "ocr"]);
        assert!(now == Settings::default());
    }

    #[test]
    fn weaker_privacy_stands_first_and_is_marked() {
        let mut now = Settings::default();
        now.skip_apps = vec!["a".into(), "b".into()];
        now.only_apps = vec!["word".into()];
        now.hide_text = true;
        now.clear_clipboard_after = Some(10);
        set(
            &mut now,
            "skip_patterns = [{ pattern = 'x' }]\napp_formats = [{ app = 'w', skip = ['rtf'] }]\n",
        );
        for body in [
            "skip_apps = ['a']",
            "only_apps = []",
            "only_apps = ['word', 'x']",
            "hide_text = false",
            "skip_patterns = []",
            "app_formats = [{ app = 'w' }]",
            "clear_clipboard_after = 0",
            "clear_clipboard_after = 60",
        ] {
            let plan = plan_of(&format!("theme = 'dark'\n{body}\n"), &now);
            assert_eq!(plan.changes[0].warning, Some(WEAKER), "{body}");
            assert_eq!(plan.changes[1].warning, None, "{body}");
        }
        for body in [
            "skip_apps = ['b', 'a', 'c']",
            "skip_windows = ['x']",
            "clear_clipboard_after = 5",
        ] {
            let plan = plan_of(body, &now);
            assert_eq!(plan.changes[0].warning, None, "{body}");
        }
    }

    #[test]
    fn a_list_that_cannot_be_read_whole_is_left_out() {
        let mut now = Settings::default();
        now.skip_apps = vec!["a".into()];
        let many = format!("skip_windows = [{}]", "'x',".repeat(1001));
        for body in [
            "skip_apps = ['a', 5]",
            "skip_patterns = [{ pattern = 'x', new = 1 }]",
            &many,
        ] {
            let plan = plan_of(body, &now);
            assert!(plan.changes.is_empty(), "{body}");
            assert_eq!(plan.left_out.len(), 1, "{body}");
        }
    }

    #[test]
    fn unknown_entries_are_kept_out_and_named() {
        let now = Settings::default();
        let plan = plan_of(
            "\"bad\\u202ename\" = 1\n[keys]\ncopy_only = 'Ctrl+D'\nfold_clip = 'Ctrl+J'\n[newer]\nx = 1\n",
            &now,
        );
        assert_eq!(plan.unknown, ["bad<U+202E>name", "newer", "keys.fold_clip"]);
        assert_eq!(ids(&plan), ["keys"]);
        assert_eq!(plan.changes[0].new, "copy_only: \"Ctrl+D\"");
        let many: String = (0..100)
            .map(|n| format!("k{n}{} = 1\n", "x".repeat(200)))
            .collect();
        let plan = plan_of(&many, &now);
        assert_eq!(plan.unknown.len(), 21);
        assert!(plan.unknown.iter().all(|name| name.chars().count() <= 61));
    }

    #[test]
    fn keys_of_a_newer_version_here_stay() {
        let mut now = Settings::default();
        now.keys.bind("fold-clip", Some("Ctrl+J")).unwrap();
        set(&mut now, "[keys]\ncopy_only = 'Ctrl+D'\n");
        assert_eq!(now.keys.chord("fold-clip"), "Ctrl+J");
        assert_eq!(now.keys.chord("copy-only"), "Ctrl+D");
    }

    #[test]
    fn a_newer_version_is_read_as_far_as_understood() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("in.toml");
        fs::write(
            &path,
            "\u{feff}# Hoardling settings, written by version 99.0.0\r\nocr = true\r\n",
        )
        .unwrap();
        let plan = read(&path, &Settings::default()).ok().unwrap();
        assert!(plan.note.unwrap().contains("newer"));
        assert_eq!(ids(&plan), ["ocr"]);
    }

    #[test]
    fn hostile_files_are_refused_with_a_sentence() {
        for bytes in [
            &b""[..],
            b"ocr = true\n",
            b"# Hoardling settings, written by version x\n",
        ] {
            assert!(refusal(bytes).contains("not a Hoardling settings file"));
        }
        assert!(refusal(&[HEAD.as_bytes(), b"ocr = [\n"].concat()).contains("damaged"));
        assert!(refusal(&[HEAD.as_bytes(), &[0xff]].concat()).contains("damaged"));
        for deep in [
            format!("x = {}", "[".repeat(500_000)),
            format!("x = {}", "{a=".repeat(200_000)),
            format!("[{}a]\n", "a.".repeat(400_000)),
            format!("{}a = 1\n", "a.".repeat(400_000)),
        ] {
            assert!(refusal(format!("{HEAD}{deep}").as_bytes()).contains("damaged"));
        }
        let large = format!("{HEAD}#{}", "x".repeat(1 << 20));
        assert!(refusal(large.as_bytes()).contains("larger than 1 MB"));
        let dir = tempfile::tempdir().unwrap();
        assert!(read(dir.path(), &Settings::default()).is_err());
    }

    #[test]
    fn import_does_not_move_keys_that_delete() {
        let mut now = Settings::default();
        now.keys.bind("delete-group", Some("Ctrl+G")).unwrap();
        let body = "[keys]\nclear_history = 'Down'\nforget_deleted = 'Up'\ndelete = 'F2'\n\
            paste_enter = 'Enter'\ndelete_group = ''\n\"wipe_after_paste:x\" = 'F3'\ncopy_only = 'F4'\n";
        let plan = plan_of(body, &now);
        assert_eq!(plan.left_out.len(), 6);
        let labels: Vec<_> = plan.left_out.iter().map(|l| l.label).collect();
        assert!(labels.contains(&"Clear history"), "{labels:?}");
        assert!(apply(&plan, &mut now).is_empty());
        assert_eq!(now.keys.chord("copy-only"), "F4");
        assert_eq!(now.keys.chord("delete"), "Delete");
        assert_ne!(now.keys.chord("paste-enter"), "Enter");
        assert_eq!(now.keys.chord("delete-group"), "Ctrl+G");
        for id in ["clear-history", "forget-deleted", "wipe-after-paste:x"] {
            assert_eq!(now.keys.chord(id), "", "{id}");
        }
        assert!(
            plan_of("[keys]\ndelete = 'del'\n", &Settings::default())
                .left_out
                .is_empty()
        );
    }

    #[test]
    fn every_setting_is_in_exactly_one_list() {
        let lists = [&TAKEN[..], &LIMITS, &ACTS, &HISTORY, &OF_THIS_COMPUTER];
        let mut count = 0;
        let settings = Settings::default();
        let stored = help::ALL.iter().filter(|e| settings.get(e.id).is_some());
        for entry in stored.filter(|e| e.id != "private-copies") {
            let key = entry.id.replace('-', "_");
            let found = lists.iter().filter(|list| list.contains(&key.as_str()));
            assert_eq!(
                found.count(),
                1,
                "{key}: decide what a settings file may do with it"
            );
            count += 1;
        }
        assert_eq!(lists.iter().map(|list| list.len()).sum::<usize>(), count);
        let value = Value::from("x");
        assert!(super::refusal("not_decided", Some(&value), false).is_some());
    }

    #[test]
    fn nothing_that_differs_is_cut() {
        let long = "x".repeat(100);
        let mut now = Settings::default();
        set(
            &mut now,
            &format!("skip_patterns = [{{ pattern = '{long}a' }}]\n"),
        );
        let plan = plan_of(
            &format!("skip_patterns = [{{ pattern = '{long}b' }}]\n"),
            &now,
        );
        assert!(plan.changes[0].old.contains(&format!("{long}a")));
        assert!(plan.changes[0].new.contains(&format!("{long}b")));

        let many: String = (0..30).map(|n| format!("'app{n}',")).collect();
        let plan = plan_of(&format!("skip_apps = [{many}]\n"), &Settings::default());
        assert!(plan.changes[0].new.contains("\"app29\""));

        let rule = format!("file_rules = [{{ pattern = '{long}', group = ['Target'] }}]\n");
        let plan = plan_of(&rule, &Settings::default());
        assert!(
            plan.changes[0].new.contains("Target"),
            "{}",
            plan.changes[0].new
        );

        let plan = plan_of("skip_apps = ['x\"; \"KeePass']\n", &Settings::default());
        assert_eq!(plan.changes[0].new, r#"1 entry: "x\"; \"KeePass""#);
    }

    #[test]
    fn a_removed_key_is_named() {
        let mut now = Settings::default();
        now.keys.bind("text-upper", Some("Ctrl+U")).unwrap();
        let plan = plan_of("[keys]\ncopy_only = 'F4'\n", &now);
        let new = &plan.changes[0].new;
        assert!(new.contains("text_upper: not set"), "{new}");
    }

    #[test]
    fn invisible_characters_are_told_apart() {
        for c in [
            '\u{34f}',
            '\u{115f}',
            '\u{1160}',
            '\u{180b}',
            '\u{3164}',
            '\u{fe0f}',
            '\u{ffa0}',
            '\u{fff9}',
            '\u{e0100}',
            '\u{200b}',
        ] {
            let plan = plan_of(&format!("skip_apps = ['a{c}']\n"), &Settings::default());
            let code = format!("\"a<U+{:04X}>\"", u32::from(c));
            assert!(plan.changes[0].new.ends_with(&code), "{code}");
        }
    }

    #[test]
    fn risky_settings_are_taken_with_a_warning() {
        let mut now = Settings::default();
        now.skip_apps = vec!["bank".into()];
        let body = "theme = 'dark'\nenter_does = 'paste-enter'\nskip_apps = []\n\
            file_rules = [{ pattern = 'a', group = ['g'] }]\n";
        let plan = plan_of(body, &now);
        assert_eq!(
            ids(&plan),
            ["skip_apps", "file-rules", "enter-does", "theme"].map(|id| id.replace('_', "-"))
        );
        let warnings: Vec<_> = plan.changes.iter().map(|c| c.warning).collect();
        assert_eq!(warnings[0], Some(WEAKER));
        assert!(warnings[1].unwrap().contains("history limits"));
        assert!(warnings[2].unwrap().contains("terminal"));
        assert_eq!(warnings[3], None);
    }

    #[test]
    fn apply_leaves_what_changed_meanwhile() {
        let mut now = Settings::default();
        let plan = plan_of("skip_apps = ['a']\nocr = true\n", &now);
        now.skip_apps = vec!["bank".into()];
        let label = help::entry("skip-apps").unwrap().label;
        assert_eq!(apply(&plan, &mut now), [label]);
        assert_eq!(now.skip_apps, ["bank"]);
        assert!(now.ocr);
    }

    #[test]
    fn only_plain_marks_are_taken_as_text_to_type() {
        for body in [
            "paste_separator = \"\\u001b\"",
            "paste_separator = \"\\r\\n\"",
            "paste_separator = ':(){ :|:& };:'",
            "paste_separator = ',,,,,,,,,'",
            "timestamp_format = 'rm x'",
        ] {
            let plan = plan_of(body, &Settings::default());
            assert!(plan.changes.is_empty(), "{body}");
            assert_eq!(plan.left_out.len(), 1, "{body}");
        }
        let fine = "paste_separator = \" | \\t\"\ntimestamp_format = 'DD.MM.YYYY THH:mm:ss Z'";
        assert_eq!(plan_of(fine, &Settings::default()).changes.len(), 2);
    }

    // Rules for one account only would shut out the other computer that it is meant for.
    #[test]
    fn an_export_has_the_permissions_of_any_new_file_there() {
        use crate::data_folder::tests::{of, open_up};
        let dir = tempfile::tempdir().unwrap();
        open_up(dir.path());
        let (path, other) = (dir.path().join("out.toml"), dir.path().join("other"));
        export(&Settings::default(), &path).unwrap();
        fs::write(&other, "").unwrap();
        assert_eq!(of(&path), of(&other));
        #[cfg(windows)]
        assert_eq!(of(&path), hoardling_sys::volume::Access::Open);
    }
}
