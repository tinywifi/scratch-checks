//! The words of the interface. English for commands and settings stays in `help.rs`, other
//! sentences that can be translated are in `lang/en.toml`, and a translation is one file beside it.

use std::borrow::Cow;
use std::collections::HashMap;

use hoardling_core::transform::timestamp;
use toml_edit::{DocumentMut, TableLike};

use crate::help::{Area, Entry};

const ENGLISH: &str = include_str!("../lang/en.toml");

/// Every translation, with the language's own name. Only the one in use is read into memory.
const LANGUAGES: &[(&str, &str, &str)] = &[("de", "Deutsch", include_str!("../lang/de.toml"))];

type Table = HashMap<String, String>;

pub struct Lang {
    code: &'static str,
    english: Table,
    chosen: Table,
}

impl Lang {
    /// `setting` is the `language` setting, `system` the user's languages, the best one first.
    /// To change the language, make a new value and draw again.
    pub fn new(setting: &str, system: &[String]) -> Lang {
        let found = if setting == "system" {
            system.iter().find_map(|wanted| find(wanted))
        } else {
            find(setting)
        };
        let code = found.unwrap_or("en");
        // The tests keep the shipped files valid.
        let chosen = LANGUAGES
            .iter()
            .find(|(other, ..)| *other == code)
            .and_then(|(_, _, file)| parse(file).ok())
            .map(|(table, _)| table);
        Lang {
            code,
            english: parse(ENGLISH).unwrap_or_default().0,
            chosen: chosen.unwrap_or_default(),
        }
    }

    /// The codes `new` accepts, English first.
    pub fn codes() -> impl Iterator<Item = &'static str> {
        Lang::languages().map(|(code, _)| code)
    }

    /// Each code with the name its own speakers use for it, English first.
    pub fn languages() -> impl Iterator<Item = (&'static str, &'static str)> {
        let translated = LANGUAGES.iter().map(|(code, name, _)| (*code, *name));
        std::iter::once(("en", "English")).chain(translated)
    }

    pub fn code(&self) -> &'static str {
        self.code
    }

    pub fn label<'a>(&'a self, entry: &Entry) -> &'a str {
        // The labels of the command line are what one types.
        if entry.area == Area::CommandLine {
            return entry.label;
        }
        self.translated(&format!("help.{}.label", entry.id))
            .unwrap_or(entry.label)
    }

    pub fn text<'a>(&'a self, entry: &Entry) -> &'a str {
        self.translated(&format!("help.{}.text", entry.id))
            .unwrap_or(entry.text)
    }

    pub fn area(&self, area: Area) -> &str {
        self.translated(&area_key(area)).unwrap_or(area.label())
    }

    /// The sentence `key` of `en.toml` with each `{name}` replaced by its value. A key that
    /// nothing has comes back as itself, so that the mistake shows.
    pub fn say(&self, key: &str, values: &[(&str, &str)]) -> String {
        let key_in_file = format!("say.{key}");
        let template = self
            .translated(&key_in_file)
            .or_else(|| self.english.get(&key_in_file).map(String::as_str));
        fill(template.unwrap_or(key), values)
    }

    /// Like `say`, in the plural form that goes with `count`, which also fills `{count}`.
    pub fn count(&self, key: &str, count: u64, values: &[(&str, &str)]) -> String {
        let key_for = |code: &str| {
            let form = plural(code).map_or("other", |(_, form)| form(count));
            format!("say.{key}.{form}")
        };
        let template = self
            .translated(&key_for(self.code))
            .or_else(|| self.english.get(&key_for("en")).map(String::as_str));
        let number = self.number(count);
        let mut values = values.to_vec();
        values.push(("count", &number));
        fill(template.unwrap_or(key), &values)
    }

    /// Such as 2,098 in English and 2.098 in German.
    pub fn number(&self, number: u64) -> String {
        let digits = number.to_string();
        let mark = self.say("write.thousands", &[]);
        let mut written = String::new();
        for (at, digit) in digits.chars().enumerate() {
            if at > 0 && (digits.len() - at).is_multiple_of(3) {
                written.push_str(&mark);
            }
            written.push(digit);
        }
        written
    }

    /// A day and time, such as 25 Dec 2026, 14:30 in English and 25.12.2026, 14:30 in German.
    pub fn moment(&self, unix_ms: i64, offset_minutes: i32) -> String {
        let stamp = timestamp(unix_ms, offset_minutes);
        let parts = || {
            let (date, time) = stamp.split_once(' ')?;
            let (rest, day) = date.rsplit_once('-')?;
            let (year, month) = rest.rsplit_once('-')?;
            Some((year, month.parse::<usize>().ok()?, day, time))
        };
        let months = self.say("write.months", &[]);
        let written = parts().and_then(|(year, month, day, time)| {
            let month = months.split_whitespace().nth(month.checked_sub(1)?)?;
            let day = day.trim_start_matches('0');
            let values = [
                ("year", year),
                ("month", month),
                ("day", day),
                ("time", time),
            ];
            Some(self.say("write.moment", &values))
        });
        written.unwrap_or(stamp)
    }

    /// For a sentence that is written in English where it arises, which may be on another thread or
    /// in a crate that knows no language. The `[english]` table of a language file has it word for
    /// word, with `{}` where a value stands. A sentence that the table lacks stays English.
    pub fn english<'a>(&'a self, said: &'a str) -> Cow<'a, str> {
        if self.chosen.is_empty() {
            return said.into();
        }
        let exact = |text: &str| self.translated(&format!("english.{text}"));
        if let Some(text) = exact(said) {
            return text.into();
        }
        // Callers end a sentence with one full stop, whatever it had.
        if let Some(text) = said.strip_suffix('.').and_then(exact) {
            return format!("{}.", text.trim_end_matches('.')).into();
        }
        let best = self
            .chosen
            .iter()
            .filter_map(|(key, german)| {
                let pattern = key.strip_prefix("english.")?;
                // Short ones such as "{} of {}" belong to `@tr` and would fit much else.
                if pattern.replace("{}", "").len() < 12 {
                    return None;
                }
                let values = captures(pattern, said)?;
                Some((pattern.len(), german, values))
            })
            .max_by_key(|(length, ..)| *length);
        let Some((_, german, values)) = best else {
            return said.into();
        };
        let mut values = values.into_iter();
        let mut parts = german.split("{}");
        let mut text = parts.next().unwrap_or_default().to_string();
        for part in parts {
            if let Some(value) = values.next() {
                text.push_str(&self.english(value));
            }
            text.push_str(part);
        }
        text.into()
    }

    fn translated(&self, key: &str) -> Option<&str> {
        let text = self.chosen.get(key)?;
        (!text.is_empty()).then_some(text)
    }
}

/// The shipped code for `wanted`, which may name a region, as in `de-AT` or `de_AT`.
pub(crate) fn find(wanted: &str) -> Option<&'static str> {
    let language = wanted.split(['-', '_']).next()?;
    let same = |other: &str| Lang::codes().find(|code| code.eq_ignore_ascii_case(other));
    same(wanted).or_else(|| same(language))
}

/// What stands in `said` where `pattern` has `{}`, if the rest is the same.
fn captures<'a>(pattern: &str, said: &'a str) -> Option<Vec<&'a str>> {
    let mut parts = pattern.split("{}");
    let mut rest = said.strip_prefix(parts.next()?)?;
    let mut parts: Vec<&str> = parts.collect();
    let last = parts.pop()?;
    let mut values = Vec::new();
    for part in parts {
        let at = rest.find(part).filter(|_| !part.is_empty())?;
        values.push(&rest[..at]);
        rest = &rest[at + part.len()..];
    }
    values.push(rest.strip_suffix(last)?);
    Some(values)
}

/// Replaces in one pass, so that a name with braces in it is not filled in again.
fn fill(template: &str, values: &[(&str, &str)]) -> String {
    let mut filled = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        filled.push_str(&rest[..open]);
        rest = &rest[open + 1..];
        let found = values.iter().find_map(|(name, value)| {
            let after = rest.strip_prefix(name)?.strip_prefix('}')?;
            Some((value, after))
        });
        match found {
            Some((value, after)) => {
                filled.push_str(value);
                rest = after;
            }
            None => filled.push('{'),
        }
    }
    filled + rest
}

/// The texts of a file, and the keys whose value is not text.
fn parse(file: &str) -> Result<(Table, Vec<String>), toml_edit::TomlError> {
    let (mut table, mut not_text) = (Table::new(), Vec::new());
    let document = file.parse::<DocumentMut>()?;
    flatten("", document.as_table(), &mut table, &mut not_text);
    Ok((table, not_text))
}

/// Turns `[help.paste] text = "..."` into the key `help.paste.text`.
fn flatten(prefix: &str, from: &dyn TableLike, into: &mut Table, not_text: &mut Vec<String>) {
    for (name, item) in from.iter() {
        let key = format!("{prefix}{name}");
        if let Some(table) = item.as_table_like() {
            flatten(&format!("{key}."), table, into, not_text);
        } else if let Some(text) = item.as_str() {
            into.insert(key, text.to_string());
        } else {
            not_text.push(key);
        }
    }
}

fn area_key(area: Area) -> String {
    format!("area.{}", format!("{area:?}").to_lowercase())
}

type Rule = (&'static [&'static str], fn(u64) -> &'static str);

fn plural(code: &str) -> Option<Rule> {
    // The rules for whole numbers from the Unicode CLDR.
    Some(match code {
        "en" | "de" => (&["one", "other"], |n| if n == 1 { "one" } else { "other" }),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::*;
    use crate::help::{self, ALL};

    fn made(code: &'static str, chosen: &str, english: &str) -> Lang {
        Lang {
            code,
            english: parse(english).unwrap().0,
            chosen: parse(chosen).unwrap().0,
        }
    }

    fn placeholders(text: &str) -> BTreeSet<&str> {
        let after_brace = text.split('{').skip(1);
        after_brace
            .filter_map(|rest| rest.split_once('}'))
            .map(|(name, _)| name)
            .collect()
    }

    /// What a translation should hold: key, English text, and whether it may leave out
    /// `{count}` because the form stands for one fixed number.
    fn wanted(code: &str, english: &Table) -> Vec<(String, String, bool)> {
        let mut wanted = Vec::new();
        for entry in ALL {
            if entry.area != Area::CommandLine {
                let key = format!("help.{}.label", entry.id);
                wanted.push((key, entry.label.to_string(), false));
            }
            let key = format!("help.{}.text", entry.id);
            wanted.push((key, entry.text.to_string(), false));
            let key = area_key(entry.area);
            if !wanted.iter().any(|(other, ..)| *other == key) {
                wanted.push((key, entry.area.label().to_string(), false));
            }
        }
        let (forms, _) = plural(code).expect("plural rule missing in lang.rs");
        for (key, text) in english {
            if let Some(stem) = plural_stem(key) {
                for form in forms {
                    let exact = ["zero", "one", "two"].contains(form);
                    wanted.push((format!("{stem}.{form}"), text.clone(), exact));
                }
            } else if !key.ends_with(".one") {
                wanted.push((key.clone(), text.clone(), false));
            }
        }
        wanted
    }

    /// The key of a counted sentence without its form. A part of a table may be called "other".
    fn plural_stem(key: &str) -> Option<&str> {
        let stem = key.strip_suffix(".other");
        stem.filter(|stem| *stem != "say.part")
    }

    type Missing = Vec<(String, String)>;

    /// The missing keys with their English text, and what is wrong.
    fn check(code: &str, file: &str, english: &Table) -> (Missing, Vec<String>) {
        let (mut given, not_text) = match parse(file) {
            Ok(parsed) => parsed,
            Err(error) => return (Vec::new(), vec![format!("not valid TOML: {error}")]),
        };
        let mut missing = Vec::new();
        let mut wrong: Vec<String> = not_text
            .iter()
            .map(|key| format!("not text in quotes: {key}"))
            .collect();
        for (key, source, may_drop_count) in wanted(code, english) {
            let Some(text) = given.remove(&key).filter(|text| !text.is_empty()) else {
                missing.push((key, source));
                continue;
            };
            let (want, have) = (placeholders(&source), placeholders(&text));
            let lost = want
                .difference(&have)
                .any(|name| !(may_drop_count && *name == "count"));
            if lost || !have.is_subset(&want) {
                wrong.push(format!("placeholders differ: {key} (English: {source:?})"));
            }
        }
        for (key, text) in &given {
            match key.strip_prefix("english.") {
                Some(english) if english.matches("{}").count() == text.matches("{}").count() => {}
                Some(_) => wrong.push(format!("placeholders differ: {key}")),
                None => wrong.push(format!("unknown: {key}")),
            }
        }
        missing.sort();
        wrong.sort();
        (missing, wrong)
    }

    /// The missing lines under their headings, as a language file has them.
    fn paste_ready(missing: &Missing) -> String {
        let mut headings = BTreeMap::<&str, String>::new();
        for (key, english) in missing {
            if let Some((heading, name)) = key.rsplit_once('.') {
                let lines = headings.entry(heading).or_default();
                lines.push_str(&format!("{name} = {english:?}\n"));
            }
        }
        let tables = headings.iter();
        tables
            .map(|(heading, lines)| format!("[{heading}]\n{lines}"))
            .collect()
    }

    #[test]
    fn language_files_have_no_problems() {
        let (english, not_text) = parse(ENGLISH).unwrap();
        assert!(not_text.is_empty(), "en.toml: {not_text:?}");
        for key in english.keys() {
            if let Some(stem) = plural_stem(key) {
                assert!(english.contains_key(&format!("{stem}.one")), "{stem}");
            }
        }
        for (code, _, file) in LANGUAGES {
            let (missing, wrong) = check(code, file, &english);
            println!("{code}: {} missing", missing.len());
            println!("{}", paste_ready(&missing));
            assert!(wrong.is_empty(), "{code}: {wrong:#?}");
            assert!(missing.is_empty(), "{code} is incomplete");
        }
    }

    /// Every key stands in these files as one literal.
    #[test]
    fn every_sentence_of_the_editor_has_a_text_in_both_languages() {
        let (en, de) = (Lang::new("en", &[]), Lang::new("de", &[]));
        for (prefix, source, least) in [
            ("edit.", include_str!("edit_view.rs"), 25),
            ("external.", include_str!("external.rs"), 12),
        ] {
            let keys: BTreeSet<&str> = source
                .split('"')
                .filter(|part| {
                    part.strip_prefix(prefix).is_some_and(|name| {
                        !name.is_empty()
                            && name
                                .chars()
                                .all(|c| c.is_ascii_lowercase() || "-8".contains(c))
                    })
                })
                .collect();
            assert!(keys.len() >= least, "{keys:?}");
            for key in keys {
                let counted = format!("{key}.other");
                let has = |key: &str| en.english.contains_key(&format!("say.{key}"));
                let key = if has(key) { key } else { &counted };
                assert!(has(key), "{key}: no English");
                assert_ne!(de.say(key, &[]), en.say(key, &[]), "{key}: no German");
            }
        }
    }

    #[test]
    fn check_finds_missing_unknown_and_lost_placeholder() {
        let english = parse("[say]\nhello = \"Hello {name}\"\nbye = \"Bye\"")
            .unwrap()
            .0;
        let file = "[say]\nhello = \"Hallo {nmae}\"\nextra = \"x\"\nbye = 5";
        let (missing, wrong) = check("de", file, &english);
        assert!(missing.contains(&("say.bye".to_string(), "Bye".to_string())));
        assert!(!missing.iter().any(|(key, _)| key == "say.hello"));
        assert_eq!(wrong.len(), 3, "{wrong:?}");
        assert_eq!(wrong[0], "not text in quotes: say.bye");
        assert!(wrong[1].starts_with("placeholders differ: say.hello"));
        assert_eq!(wrong[2], "unknown: say.extra");
    }

    #[test]
    fn missing_lines_can_be_pasted_into_a_file() {
        let english = "[say]\nquoted = \"a \\\"b\\\" \\\\ {c}\"\n[say.clips]\none = \"{count} clip\"\nother = \"{count} clips\"";
        let english = parse(english).unwrap().0;
        let (missing, _) = check("de", "", &english);
        let pasted = paste_ready(&missing);
        assert!(
            pasted.contains("[help.paste]\nlabel = \"Paste\"\ntext = "),
            "{pasted}"
        );
        assert_eq!(check("de", &pasted, &english), (Vec::new(), Vec::new()));
    }

    #[test]
    fn missing_key_falls_back_to_english() {
        let lang = made(
            "de",
            "[say]\na = \"A auf Deutsch\"\nb = \"\"\n[say.clips]\nother = \"{count} Clips\"",
            "[say]\na = \"A\"\nb = \"B\"\nc = \"C\"\n[say.clips]\none = \"{count} clip\"\nother = \"{count} clips\"",
        );
        assert_eq!(lang.say("a", &[]), "A auf Deutsch");
        assert_eq!(lang.say("b", &[]), "B");
        assert_eq!(lang.say("c", &[]), "C");
        assert_eq!(lang.say("nowhere", &[]), "nowhere");
        assert_eq!(lang.count("clips", 1, &[]), "1 clip");
        assert_eq!(lang.count("clips", 2, &[]), "2 Clips");
        let paste = help::entry("paste").unwrap();
        assert_eq!(lang.label(paste), paste.label);
        assert_eq!(lang.text(paste), paste.text);
        assert_eq!(lang.area(Area::Clips), "Clips");
    }

    #[test]
    fn numbers_and_moments_are_written_as_in_the_language() {
        let (en, de) = (Lang::new("en", &[]), Lang::new("de", &[]));
        for (number, english, german) in [
            (0, "0", "0"),
            (999, "999", "999"),
            (2_098, "2,098", "2.098"),
            (100_000, "100,000", "100.000"),
            (1_234_567, "1,234,567", "1.234.567"),
        ] {
            assert_eq!(en.number(number), english);
            assert_eq!(de.number(number), german);
        }
        assert_eq!(en.count("clips", 2_098, &[]), "2,098 clips");
        assert_eq!(en.moment(1_798_209_000_000, 0), "25 Dec 2026, 14:30");
        assert_eq!(de.moment(1_798_209_000_000, 60), "25.12.2026, 15:30");
        assert_eq!(de.moment(0, 0), "1.1.1970, 00:00");
        for (code, ..) in LANGUAGES {
            let months = Lang::new(code, &[]).say("write.months", &[]);
            assert_eq!(months.split_whitespace().count(), 12, "{code}");
        }
        en.moment(i64::MIN, i32::MIN);
        en.moment(i64::MAX, i32::MAX);
    }

    /// The settings screen says this sentence once above these settings and takes it off each.
    #[test]
    fn settings_that_spare_clips_end_with_the_same_sentence() {
        let translated = LANGUAGES.iter().map(|(code, ..)| *code);
        for code in translated.chain(["en"]) {
            let lang = Lang::new(code, &[]);
            let spared = lang.say("note.spared", &[]);
            let ids = ["max-age-days", "kind-limits", "max-clips"];
            for id in ids.into_iter().chain(["max-history-mb", "clear-on-quit"]) {
                let text = lang.text(help::entry(id).unwrap());
                assert!(text.ends_with(&format!(". {spared}")), "{code}: {id}");
            }
        }
    }

    #[test]
    fn language_changes_without_a_restart() {
        let paste = help::entry("paste").unwrap();
        let mut lang = Lang::new("en", &[]);
        assert_eq!(lang.label(paste), "Paste");
        assert_eq!(lang.count("clips", 2, &[]), "2 clips");
        lang = Lang::new("de", &[]);
        assert_eq!(lang.label(paste), "Einfügen");
        assert_eq!(lang.count("clips", 1, &[]), "1 Clip");
        assert_eq!(lang.area(Area::Pasting), "Einfügen");
        lang = Lang::new("en", &[]);
        assert_eq!(lang.label(paste), "Paste");
    }

    #[test]
    fn setting_and_system_pick_the_language() {
        let system = |codes: &[&str]| codes.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        let pick = |setting, codes: &[&str]| Lang::new(setting, &system(codes)).code();
        assert_eq!(pick("system", &["de-AT"]), "de");
        assert_eq!(pick("system", &["fr-FR", "de_DE"]), "de");
        assert_eq!(pick("system", &["en-GB", "de-DE"]), "en");
        assert_eq!(pick("system", &[]), "en");
        assert_eq!(pick("DE", &["en"]), "de");
        assert_eq!(pick("xx", &["de"]), "en");
    }

    #[test]
    fn values_are_filled_in_once() {
        let lang = made("en", "", "[say]\nmoved = \"{name} to {group}, {other}\"");
        let said = lang.say("moved", &[("name", "{group}"), ("group", "work")]);
        assert_eq!(said, "{group} to work, {other}");
    }

    #[test]
    fn plural_forms_follow_the_language() {
        let (_, form) = plural("en").unwrap();
        assert_eq!([form(0), form(1), form(2)], ["other", "one", "other"]);
        assert!(plural("xx").is_none());
    }
}
