use crate::direction::is_rtl;
use crate::help;
use crate::keymap::{Keymap, readable};
use crate::lang::Lang;
use crate::paste_run::{Form, form_of};
use crate::settings::{EnterDoes, Settings};
use crate::{ClipRow, KeyHint, LookName, PreviewKind, Span, WrappedCode, wrap};
use hoardling_core::Kind;
use slint::{Model, ModelRc, SharedString, VecModel};
use std::ops::Range;
use std::time::Duration;

/// What else can be done with the picked clips, the most important first, and after that the ways from
/// the list to somewhere else. `primary` has what Enter does. Ask again when the clips or the search
/// changed.
pub fn hints(
    picked: &[ClipRow],
    searches: bool,
    look: LookName,
    settings: &Settings,
    lang: &Lang,
) -> ModelRc<KeyHint> {
    let keys = &settings.keys;
    let all = |test: fn(&ClipRow) -> bool| !picked.is_empty() && picked.iter().all(test);
    let (text, files) = (all(is_text), all(is_files));
    let kept = all(|row| row.pinned);
    let plain = pastes(picked, true, settings);
    let keep = if kept { "stop-keeping" } else { "keep" };
    let actions = [
        (
            "paste-plain",
            plain,
            (text || files) && plain != enter_does(picked, settings),
        ),
        ("keep", keep, kept || all(|row| !row.pinned)),
        ("delete", "delete", !picked.is_empty()),
        (
            "preview",
            "preview",
            // The other two have it in sight all the time.
            !picked.is_empty() && !matches!(look, LookName::Sheet | LookName::Workbench),
        ),
    ];
    let actions = actions.into_iter().filter(|(_, _, applies)| *applies);
    let actions = actions.map(|(id, does, _)| match picked.len() as u64 {
        count @ 2.. if id != "preview" => {
            let does = lang.count(&format!("do-several.{does}"), count, &[]);
            translated(id, &does, keys, lang)
        }
        _ => translated(id, &lang.say(&format!("do.{does}"), &[]), keys, lang),
    });
    let mut hints: Vec<KeyHint> = actions.filter(|hint| !hint.key.is_empty()).collect();

    // These keys are not in the table of keys, so nobody can change them.
    let way = |id: &str, key: String| {
        let mut hint = translated(id, &lang.say(&format!("do.{id}"), &[]), keys, lang);
        if hint.key.is_empty() {
            hint.key = key.into();
        }
        if hint.label.is_empty() {
            hint.label = hint.action.clone();
        }
        hint
    };
    hints.push(way("places", readable("Shift+Tab")));
    hints.push(way("commands", ">".into()));
    if !picked.is_empty() {
        hints.push(way("actions", readable("Tab")));
    }
    let clear = escape(picked.len(), searches, settings, lang);
    if !clear.key.is_empty() {
        // Still draws this one in another place.
        let closes = look == LookName::Still && picked.len() < 2 && !searches;
        hints.push(KeyHint {
            id: if closes { "close" } else { "clear" }.into(),
            ..clear
        });
    }
    ModelRc::new(VecModel::from(hints))
}

/// What Esc does. It is also all that is left to do in an empty list.
pub fn escape(picked: usize, searches: bool, settings: &Settings, lang: &Lang) -> KeyHint {
    let does = match (picked, searches) {
        (2.., _) => "do.clear-picks",
        (_, true) => "do.clear",
        _ => "do.close",
    };
    translated("clear", &lang.say(does, &[]), &settings.keys, lang)
}

/// What Enter does with the picked clips, with the name of the program that gets them if that is known.
pub fn primary(
    receiver: Option<&str>,
    picked: &[ClipRow],
    settings: &Settings,
    lang: &Lang,
) -> KeyHint {
    let does = match (enter_does(picked, settings), receiver, picked.len()) {
        ("paste", Some(app), _) => lang.say("do.paste-into", &[("app", app)]),
        // Only one clip can be copied.
        (does, _, count @ 2..) if does != "copy" => {
            lang.count(&format!("do-several.{does}"), count as u64, &[])
        }
        (does, ..) => lang.say(&format!("do.{does}"), &[]),
    };
    let hint = translated("paste", &does, &settings.keys, lang);
    match help::entry(settings.enter_does.name()) {
        Some(entry) => KeyHint {
            label: lang.label(entry).into(),
            description: lang.text(entry).into(),
            ..hint
        },
        None => hint,
    }
}

fn is_text(row: &ClipRow) -> bool {
    use PreviewKind::{Code, Colour, Prose};
    matches!(row.kind, Prose | Code | Colour)
}

fn is_files(row: &ClipRow) -> bool {
    row.kind == PreviewKind::Files
}

/// What one of the two paste commands makes of the picked clips, as the last part of a key of the
/// language files.
fn pastes(picked: &[ClipRow], plain: bool, settings: &Settings) -> &'static str {
    let kind = match picked {
        [] => Kind::Other,
        _ if picked.iter().all(is_text) => Kind::Text,
        _ if picked.iter().all(is_files) => Kind::Files,
        _ => Kind::Other,
    };
    match form_of(kind, plain, settings) {
        Form::PlainText => "paste-plain",
        Form::Paths => "paste-paths",
        Form::AsCopied if plain && kind == Kind::Text => "paste-formatted",
        Form::AsCopied => "paste",
    }
}

fn enter_does(picked: &[ClipRow], settings: &Settings) -> &'static str {
    match settings.enter_does {
        EnterDoes::Paste => pastes(picked, false, settings),
        EnterDoes::PastePlain => pastes(picked, true, settings),
        EnterDoes::PasteEnter => "paste-enter",
        EnterDoes::CopyOnly => "copy",
    }
}

/// `key_hint` with the words of the command in the language of the person.
pub(crate) fn translated(id: &str, action: &str, keys: &Keymap, lang: &Lang) -> KeyHint {
    let words = help::entry(id).map_or(("", ""), |entry| (lang.label(entry), lang.text(entry)));
    KeyHint {
        label: words.0.into(),
        description: words.1.into(),
        ..key_hint(id, action, keys)
    }
}

/// The words of a command and its key, if it has one that works. `settings` of the window takes one, with
/// no action.
pub fn key_hint(id: &str, action: &str, keys: &Keymap) -> KeyHint {
    let chord = keys.chord(id);
    let works = keys.command(chord) == Some(id);
    let (label, description) = help::entry(id).map_or(("", ""), |entry| (entry.label, entry.text));
    KeyHint {
        id: id.into(),
        key: if works {
            readable(chord)
        } else {
            String::new()
        }
        .into(),
        action: action.into(),
        label: label.into(),
        description: description.into(),
    }
}

/// What `row-keys` of the window takes: the digits, or whatever else is held together with Ctrl or Cmd.
pub fn row_keys(keys: &Keymap) -> ModelRc<SharedString> {
    let held = if cfg!(target_os = "macos") {
        "Cmd+"
    } else {
        "Ctrl+"
    };
    let shown = (1..=9).map(|n| {
        let id = format!("paste-row:{n}");
        let chord = keys.chord(&id);
        let key = chord.strip_prefix(held).unwrap_or_default();
        let fits = key.chars().count() == 1 && keys.command(chord) == Some(&id);
        if fits {
            key.into()
        } else {
            SharedString::new()
        }
    });
    ModelRc::new(shown.collect::<VecModel<_>>())
}

/// Fills in how long ago a clip was used.
pub fn set_age(row: &mut ClipRow, age: Duration, lang: &Lang) {
    let minutes = age.as_secs() / 60;
    let days = minutes / 1440;
    let (number, unit, spoken) = match minutes {
        0 => {
            row.age = lang.say("age.now", &[]).into();
            row.age_unit = SharedString::new();
            row.spoken_age = lang.say("age.just-now", &[]).into();
            return;
        }
        1..60 => (minutes, "minute", "transfer.age.minutes"),
        60..1440 => (minutes / 60, "hour", "transfer.age.hours"),
        _ if days < 14 => (days, "day", "transfer.age.days"),
        _ if days < 52 * 7 => (days / 7, "week", "age.weeks"),
        // 52 weeks are a day short of a year.
        _ => ((days / 365).max(1), "year", "age.years"),
    };
    row.age = number.to_string().into();
    row.age_unit = lang.say(&format!("age.{unit}"), &[]).into();
    row.spoken_age = lang.count(spoken, number, &[]).into();
}

/// Every match has a mark of its own to draw.
const MOST_MATCHES: usize = 1000;

/// What the window takes as `matches`: the parts of `text` that the search found, in bytes and in
/// their order. A part that `text` does not have is left out, for a text that was cut.
pub fn spans(text: &str, found: &[Range<usize>]) -> ModelRc<Span> {
    let parts = found.iter().flat_map(|part| in_one_direction(text, part));
    let known = parts.filter_map(|part| {
        let (last, _) = text.get(part.clone())?.char_indices().next_back()?;
        Some(Span {
            start: part.start as i32,
            last: (part.start + last) as i32,
            end: part.end as i32,
        })
    });
    ModelRc::new(known.take(MOST_MATCHES).collect::<VecModel<_>>())
}

// Between its first and its last letter, a match with letters in both directions has others too.
fn in_one_direction(text: &str, part: &Range<usize>) -> Vec<Range<usize>> {
    let found = text.get(part.clone()).unwrap_or_default();
    let kind = |c: char| match is_rtl(c.encode_utf8(&mut [0; 4])) {
        true => 2,
        false => u8::from(c.is_alphanumeric()),
    };
    if ![1, 2].iter().all(|k| found.chars().any(|c| kind(c) == *k)) {
        return vec![part.clone()];
    }
    let mut last = None;
    let mut runs: Vec<Range<usize>> = Vec::new();
    for (at, c) in found.char_indices() {
        let end = part.start + at + c.len_utf8();
        match runs.last_mut() {
            Some(run) if last == Some(kind(c)) => run.end = end,
            _ => runs.push(part.start + at..end),
        }
        last = Some(kind(c));
    }
    runs
}

/// The answer to `wrap-code` of the window.
pub fn wrap_code(text: SharedString, matches: ModelRc<Span>, columns: i32) -> WrappedCode {
    let found: Vec<_> = matches
        .iter()
        .map(|part| part.start as usize..part.end as usize)
        .collect();
    let (text, found) = wrap::code(&text, &found, columns.max(0) as usize);
    WrappedCode {
        matches: spans(&text, &found),
        text: text.into(),
    }
}

/// Whether a clip is shown in the fixed-width font, given its text on one line, which may be cut.
/// Ask once and use the answer for the list and the preview.
pub fn is_code(line: &str) -> bool {
    // Without such a sign a line has no address and is code only by its first words. Most lines are like
    // that, and every row asks.
    let is_sign = |b: u8| b.is_ascii_punctuation() && !b".,-!?')".contains(&b);
    let plain = !line.bytes().any(is_sign);
    let is_word = |w: &&str| !w.starts_with("www.") && (plain || !is_address(w));
    let words: Vec<&str> = line.split_whitespace().filter(is_word).collect();
    let Some((&first, rest)) = words.split_first() else {
        return false;
    };
    let by_words = is_command(first, rest) || is_import(first, rest) || is_sql(first, rest);
    if by_words || plain && first != "import" {
        return by_words;
    }
    let text = words.join(" ") + " ";
    let has = |parts: &[&str]| parts.iter().any(|part| text.contains(part));
    let any = |test: fn(&str) -> bool| words.iter().any(|word| test(word));
    let joined_by_semicolons = text.matches(';').count() - text.matches("; ").count() > 1;
    let starts = ["#!", "#include", "$ ", "//", "/*", "<!", "<?"];
    if starts.iter().any(|start| text.starts_with(start))
        || has(&[
            "()", ") {", "){", " { ", "={", "=$", "${", "$(", "</", "/>", "\": \"",
        ])
        || has(&["&&", "||", "!=", "+=", ":=", " = [", " = \"", " = '"])
        || any(|word| is_call(word) && word.contains(['"', '\'']))
        || any(is_comparison)
        || any(is_tag)
        || any(is_path_of_names)
        || text.starts_with(['{', '[']) && has(&["\":"])
        || first == "import" && has(&[" from '", " from \""])
        || joined_by_semicolons
    {
        return true;
    }
    // One of these also turns up in ordinary text.
    let signs = [
        STARTS.contains(&first),
        has(&["->", "=>"]),
        has(&[" = "]),
        has(&["):"]),
        text.ends_with("; "),
        any(is_call),
        any(is_assignment),
        any(is_snake_case),
    ];
    signs.iter().filter(|sign| **sign).count() > 1
}

// Words at the start of a line of code that start no sentence.
const STARTS: [&str; 16] = [
    "async",
    "const",
    "def",
    "enum",
    "extern",
    "fn",
    "func",
    "impl",
    "int",
    "namespace",
    "pub",
    "static",
    "struct",
    "val",
    "var",
    "void",
];

fn is_address(word: &str) -> bool {
    let scheme = word.split_once("://").map_or("", |(scheme, _)| scheme);
    let quoted = word.contains(['(', '"']);
    word.starts_with("www.")
        || word.contains('@') && !quoted
        || !scheme.is_empty() && scheme.bytes().all(|b| b.is_ascii_alphanumeric())
}

// "ffmpeg -i in.mkv", "git push", "Get-ChildItem -Recurse"
fn is_command(first: &str, rest: &[&str]) -> bool {
    const PROGRAMS: [&str; 27] = [
        "brew", "cargo", "chmod", "curl", "docker", "dotnet", "ffmpeg", "gh", "git", "grep",
        "java", "kubectl", "ls", "npm", "openssl", "pip", "pnpm", "python", "python3", "rsync",
        "scp", "ssh", "tar", "uv", "wget", "winget", "yarn",
    ];
    const DOES: [&str; 22] = [
        "add", "apply", "build", "checkout", "clone", "commit", "compose", "diff", "exec", "fetch",
        "get", "init", "install", "log", "logs", "pull", "push", "run", "status", "test", "update",
        "upgrade",
    ];
    let next = rest.first().copied().unwrap_or_default();
    let short = rest.iter().filter(|word| is_flag(word, "-")).count();
    let long = rest.iter().any(|word| is_flag(word, "--"));
    let known = PROGRAMS.contains(&first);
    let in_lower_case = first
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-/~+".contains(&b));
    let cmdlet = first.split_once('-').is_some_and(|(verb, noun)| {
        let word = |part: &str| part.len() > 2 && part.as_bytes()[0].is_ascii_uppercase();
        word(verb) && word(noun)
    });
    ["sudo", "npx"].contains(&first)
        || known && (DOES.contains(&next) || short > 0)
        || in_lower_case && (long || short > 1)
        || cmdlet && short > 0
}

// "-i", "-Recurse", "--oneline" and "--color=auto"
fn is_flag(word: &str, dashes: &str) -> bool {
    let name = word.strip_prefix(dashes).unwrap_or_default();
    let name = name.split(['=', ':']).next().unwrap_or_default().as_bytes();
    name.first().is_some_and(u8::is_ascii_alphabetic)
        && name.last().is_some_and(u8::is_ascii_alphanumeric)
        && name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

fn is_import(first: &str, rest: &[&str]) -> bool {
    let then = rest.get(1).copied().unwrap_or_default();
    first == "from" && then == "import" || first == "import" && ["import", "as"].contains(&then)
}

fn is_sql(first: &str, rest: &[&str]) -> bool {
    let is = |word: &str, other: &str| word.eq_ignore_ascii_case(other);
    let then = |text: &str| rest.iter().any(|word| is(word, text));
    let sign = |word: &&str| word.contains(['*', '_', '=']) || is_call(word);
    if is(first, "create") || is(first, "alter") || is(first, "drop") {
        let thing = rest
            .first()
            .is_some_and(|word| is(word, "table") || is(word, "index"));
        return thing && rest.iter().any(|word| sign(word) || word.starts_with('('));
    }
    let query = is(first, "select") && then("from")
        || is(first, "insert") && then("into") && then("values")
        || is(first, "update") && then("set")
        || is(first, "delete") && then("from") && then("where");
    query && (first.bytes().all(|b| b.is_ascii_uppercase()) || rest.iter().any(sign))
}

// "a==b" and "===", but not a line drawn with them or the end of a key
fn is_comparison(word: &str) -> bool {
    ["==", "==="].contains(&word)
        || word.contains("==") && !word.starts_with('=') && !word.ends_with('=')
}

// "<div" and "retry<T>(", but not "<3" or "<ann@example.org>"
fn is_tag(word: &str) -> bool {
    let tag = word.strip_prefix('<').unwrap_or_default();
    let name = tag.split('>').next().unwrap_or_default().as_bytes();
    name.first().is_some_and(u8::is_ascii_alphabetic) && name.iter().all(u8::is_ascii_alphanumeric)
        || word.contains(">(")
}

// "std::vec", but not "fe80::1"
fn is_path_of_names(word: &str) -> bool {
    word.split_once("::").is_some_and(|(before, after)| {
        before.ends_with(|c: char| c.is_ascii_alphabetic())
            && after.starts_with(|c: char| c.is_ascii_alphabetic())
            && !word.bytes().all(|b| b.is_ascii_hexdigit() || b == b':')
    })
}

// "count(*)" and "f(x)", but not "clip(s)" or "colo(u)r"
fn is_call(word: &str) -> bool {
    word.split_once('(').is_some_and(|(name, inside)| {
        let ending = inside.split(')').next().unwrap_or_default();
        let optional =
            inside.contains(')') && ["s", "es", "n", "en", "in", "e", "r", "u"].contains(&ending);
        name.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_') && !optional
    })
}

// "PATH=/usr/bin"
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, value)| {
        let named = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
        !name.is_empty() && !value.trim_matches('=').is_empty() && name.bytes().all(named)
    })
}

fn is_snake_case(word: &str) -> bool {
    let mut names = word.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    names.any(|name| {
        name.trim_matches('_').contains('_') && name.starts_with(|c: char| c.is_ascii_lowercase())
    })
}

/// The `line` and the `more` of a row, from what the history says about a clip of files: "lease.pdf and
/// 4 more", or the name alone.
pub fn file_row(line: &str) -> (&str, &str) {
    line.strip_suffix(" more")
        .and_then(|l| l.rsplit_once(" and "))
        .filter(|(_, n)| n.trim_end_matches('+').parse::<usize>().is_ok())
        .unwrap_or((line, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_names_the_program_that_gets_the_clip() {
        let says = |code: &str, receiver| {
            let hint = primary(receiver, &[], &Settings::default(), &Lang::new(code, &[]));
            assert_eq!(
                (hint.id.as_str(), hint.key.as_str()),
                ("paste", &*readable("Enter"))
            );
            hint.action
        };
        assert_eq!(says("en", Some("Outlook")), "Paste into Outlook");
        assert_eq!(says("de", Some("Outlook")), "In Outlook einfügen");
        assert_eq!(says("en", None), "Paste");
    }

    #[test]
    fn ages_have_one_rule() {
        let (en, de) = (Lang::new("en", &[]), Lang::new("de", &[]));
        const DAY: u64 = 24 * 60;
        for (minutes, age, spoken) in [
            (0, "now", "just now"),
            (1, "1m", "1 minute ago"),
            (59, "59m", "59 minutes ago"),
            (60, "1h", "1 hour ago"),
            (DAY - 1, "23h", "23 hours ago"),
            (DAY, "1d", "1 day ago"),
            (14 * DAY - 1, "13d", "13 days ago"),
            (14 * DAY, "2w", "2 weeks ago"),
            (52 * 7 * DAY - 1, "51w", "51 weeks ago"),
            (52 * 7 * DAY, "1y", "1 year ago"),
            (2 * 365 * DAY - 1, "1y", "1 year ago"),
            (2 * 365 * DAY, "2y", "2 years ago"),
        ] {
            let mut row = ClipRow::default();
            let since = Duration::from_secs(minutes * 60 + 59);
            set_age(&mut row, since, &en);
            assert_eq!(format!("{}{}", row.age, row.age_unit), age);
            assert_eq!(row.spoken_age, spoken);
            // There is room for one letter.
            set_age(&mut row, since, &de);
            assert!(row.age_unit.chars().count() < 2);
        }
        let mut row = ClipRow::default();
        set_age(&mut row, Duration::from_secs(14 * DAY * 60), &de);
        assert_eq!(
            (row.age_unit.as_str(), row.spoken_age.as_str()),
            ("W", "vor 2 Wochen")
        );
    }

    #[test]
    fn matches_come_with_their_last_letter() {
        let of = |text: &str, found: &[Range<usize>]| -> Vec<(i32, i32, i32)> {
            let spans = spans(text, found);
            spans.iter().map(|s| (s.start, s.last, s.end)).collect()
        };
        assert_eq!(of("one two", &[0..1, 4..7]), [(0, 0, 1), (4, 6, 7)]);
        assert_eq!(of("\u{5e9}\u{5dc}", &[0..4, 4..4]), [(0, 2, 4)]);
        // Behind the end, and in the middle of a letter.
        assert_eq!(of("\u{e9}a", &[2..9, 1..3, 2..3]), [(2, 2, 3)]);
        let many: Vec<_> = (0..1500).map(|at| at..at + 1).collect();
        assert_eq!(of(&"a".repeat(1500), &many).len(), 1000);
    }

    #[test]
    fn a_match_in_both_directions_comes_in_parts() {
        let of = |text: &str| -> Vec<String> {
            let spans = spans(text, &[0..text.len(), 0..0]);
            let part = |s: Span| text[s.start as usize..s.end as usize].to_string();
            spans.iter().map(part).collect()
        };
        let text = "\u{5e9}\u{5dc} Leipzig, \u{5de} 14:20";
        let parts = [
            "\u{5e9}\u{5dc}",
            " ",
            "Leipzig",
            ", ",
            "\u{5de}",
            " ",
            "14",
            ":",
            "20",
        ];
        assert_eq!(of(text), parts);
        // One is enough where all letters go the same way, whatever stands between them.
        for text in ["one, two 14:20", "\u{5e9}\u{5dc}, \u{5de}!", "14:20", " - "] {
            assert_eq!(of(text), [text]);
        }
    }

    #[test]
    fn code_is_recognised() {
        for text in [
            "fn retry<T, E>(mut attempts: u32, run: impl Fn() -> Result<T, E>) -> Result<T, E> {",
            "git log --oneline --graph --decorate --all",
            "ffmpeg -i talk.mkv -vf \"scale=1280:-2\" -c:v libx264 -crf 23 -preset slow talk.mp4",
            "select customer_id, count(*) as orders, sum(total) as spent from orders where",
            "SELECT * FROM clips ORDER BY used_at DESC",
            "UPDATE clips SET kept = 1 WHERE id = 7;",
            "let total = items.iter().sum();",
            "const parts = line.split(\",\");",
            "def area(width, height): return width * height",
            "for (int i = 0; i < 10; i++) {",
            "if (user == null) return;",
            "console.log(\"ready\");",
            "from pathlib import Path",
            "#include <stdio.h> int main(void) { return 0; }",
            "#!/bin/sh set -e",
            "<div class=\"row\"><span>Total</span></div>",
            "{\"name\": \"hoardling\", \"private\": true}",
            "\"lodash\": \"^4.17.21\",",
            ".row { color: red; margin: 0; }",
            "use std::collections::HashMap;",
            "export PATH=$HOME/bin:$PATH",
            "npm install && npm test",
            "git push origin main",
            "cargo build",
            "$ ls",
            "docker run --rm -it ubuntu bash",
            "Get-ChildItem -Recurse -Filter *.log",
            "public static void main(String[] args) {",
            "std::fs::read(path)?",
            "02.01.2026;77.53 03.01.2026;114.06 04.01.2026;151.59",
            "sudo systemctl restart nginx",
            "import os import sys",
            "import React from 'react';",
            "print(\"hi\")",
            "x = [1, 2, 3]",
            "var x = document.getElementById('a')",
            "$total = $price * 2;",
            "function greet(name) { alert(name) }",
            "class Clip(BaseModel): id: int",
            "struct Point { x: f64, y: f64 }",
            "CREATE TABLE clips (id INTEGER PRIMARY KEY, seq INTEGER)",
            "curl -sSL https://example.org/install.sh | sh",
            "ssh -p 2222 mira@example.org",
            "import React from 'react'",
            "ls -la",
            "java -jar server.jar",
            "SELECT name FROM users",
            "[package] name = \"hoardling\" version = \"0.1.0\"",
            "<?php echo 1; ?>",
            "docker compose up -d",
            "python3 manage.py migrate --noinput",
            "[1, 2, 3].map(x => x * 2)",
            "@media (max-width: 600px) { .row { display: none; } }",
            "git status",
            "body { margin: 0 }",
        ] {
            assert!(is_code(text), "{text}");
        }
    }

    #[test]
    fn ordinary_text_is_no_code() {
        for text in [
            "",
            "Could we move Thursday's call to 3 pm? The room is booked until half past two.",
            "Best regards, Mira Holub Technical editing and translation",
            "2 onions, 400 g chickpeas, coconut milk, spinach, cumin, rice",
            "The numbers in the March sheet are net, the ones in April are gross.",
            "https://www.bahn.de/buchung/fahrplan/suche#sts=true&so=Leipzig%20Hbf&zo=Praha%20hl.n.",
            "https://en.wikipedia.org/wiki/Rust_(programming_language)",
            "www.example.org/a?b=1&c=2",
            "mira.holub@example.org",
            "Mira Holub <mira@example.org>",
            "DE02 1203 0000 0000 2020 51",
            "1184.50",
            "+49 341 9683-0",
            "Hoardling",
            "東京都渋谷区神宮前1丁目14番30号",
            "שלום מירה, הרכבת מגיעה ב-14:20 לתחנת Leipzig Hbf.",
            "Karl-Liebknecht-Straße 14, 04107 Leipzig",
            "Select one, two or three from the list (see below).",
            "Update the plan and set a date; then tell me.",
            "let me know if you can come (maybe at 5)",
            "class starts at nine, for the first time",
            "import duties are about 4 % of the price",
            "Please bring the document(s) and your key(s)",
            "Fish & chips - 9,50 € -> cheaper on Mondays",
            "- milk - bread - 6 eggs",
            "I like it :) see you <3",
            "holiday_photo_2026.jpg",
            "C:\\Users\\Mira\\Documents\\lease 2027.pdf",
            "/home/mira/notes/todo.txt",
            "fe80::1ff:fe23:4567:890a",
            "Home | About us | Contact",
            "git is a tool that keeps old versions",
            "price = 20 €",
            "Hello {name}, your order has been sent",
            "My favourite line from \"Hamlet\" is in the second act.",
            "I got an email from 'Support' this morning, is it real?",
            "See the chapter \"Rent\": it lists every fee.",
            "Bitte den Abschnitt \"Termine\": dort stehen alle Daten.",
            "==== Notes ====",
            "it was -5 degrees, well -known for the season",
            "9:30-10:15 stand-up; 11:00 dentist; 14:00 call",
            "$120 for two nights",
            "192.168.178.1",
            "Hoardling (beta) is here; more soon",
            "Meet at 5 (bring: chairs, tables); call me",
            "a -> b -> c => d",
            "1 + 1 = 2",
            "return the book; thanks",
            "if you can, come early;",
            "from Leipzig to Praha (Tuesday)",
            "use the side door (code 4711);",
            "try the soup -it is good",
            "add 3 -5 degrees",
            "Order #4711: 2x shirt (M), 1x cap",
            "type A(2) flu",
            "public holiday on 3 October;",
            "Q&A at 5, R&D at 6",
            "2026-12-25T07:15:00+07:00",
            "mira_holub",
            "@mira_holub check this out",
            "final_version_2.docx",
            "Betreff: Wohnung in der Karl-Heine-Str. 5 (2. OG)",
            "WLAN: Holub-5G / Passwort: x9_Kd==",
            "aGVsbG8gd29ybGQ=",
            "550e8400-e29b-41d4-a716-446655440000",
            "Version 1.2.0 -> 1.3.0",
            "s/he, and/or, w/o",
            "hello;world",
            "She said (loudly): no!",
            "<3 <3 <3",
            "%APPDATA%\\Hoardling",
        ] {
            assert!(!is_code(text), "{text}");
        }
    }

    #[test]
    fn file_rows_give_their_first_name_and_a_number() {
        for (line, name, more) in [
            ("lease.pdf and 4 more", "lease.pdf", "4"),
            ("a and b.txt and 20+ more", "a and b.txt", "20+"),
            ("lease.pdf", "lease.pdf", ""),
            ("once and more", "once and more", ""),
            ("", "", ""),
        ] {
            assert_eq!(file_row(line), (name, more), "{line}");
        }
    }
}
