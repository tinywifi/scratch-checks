use std::ops::Range;

use hoardling_core::compare::{Change, Line, compare, counts, lines_of};
use hoardling_core::qr::qr;
use regex::{Regex, RegexBuilder};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

use crate::lang::Lang;

/// The most places one search looks at, so that a key press reads the text once and
/// stores a bounded number of matches.
const MATCH_LIMIT: usize = 1_000_000;
/// The longest text that Replace all may produce.
const MAX_RESULT: usize = 64 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct Find {
    hits: Vec<Range<usize>>,
    more: bool,
    too_long: bool,
}

pub fn find(text: &str, needle: &str, match_case: bool) -> Find {
    find_at_most(text, needle, match_case, MATCH_LIMIT)
}

fn find_at_most(text: &str, needle: &str, match_case: bool, limit: usize) -> Find {
    let pattern = match pattern(needle, match_case) {
        Ok(Some(pattern)) => pattern,
        other => {
            return Find {
                too_long: other.is_err(),
                ..Find::default()
            };
        }
    };
    // Fused, so that asking for more after the last place does not read the text again.
    let mut places = places(text, &pattern).fuse();
    let hits = places.by_ref().take(limit).flatten().collect();
    Find {
        hits,
        more: places.next().is_some(),
        too_long: false,
    }
}

/// `None` for an empty search.
fn pattern(needle: &str, match_case: bool) -> Result<Option<Regex>, ReplaceError> {
    if needle.is_empty() {
        return Ok(None);
    }
    // An escaped text is always a valid pattern, so it can only be too big.
    RegexBuilder::new(&regex::escape(needle))
        .case_insensitive(!match_case)
        .build()
        .map(Some)
        .map_err(|_| ReplaceError::SearchTooLong)
}

/// Every place where the search text stands, from left to right without overlap. A
/// place that would split a character is `None`, so that it can be counted too.
fn places<'a>(
    text: &'a str,
    pattern: &'a Regex,
) -> impl Iterator<Item = Option<Range<usize>>> + 'a {
    let mut at = 0;
    std::iter::from_fn(move || {
        let found = pattern.find_at(text, at)?;
        if whole(text, found.start()) && whole(text, found.end()) {
            at = found.end();
            Some(Some(found.range()))
        } else {
            at = found.start() + text[found.start()..].chars().next()?.len_utf8();
            Some(None)
        }
    })
}

/// Whether `at` lies between two characters as a person sees them.
fn whole(text: &str, at: usize) -> bool {
    let bytes = text.as_bytes();
    // Between two ASCII bytes there is always a break, but for CR LF, which may be split.
    if at == 0 || at == text.len() || (bytes[at - 1].is_ascii() && bytes[at].is_ascii()) {
        return true;
    }
    // shortcut: only 256 bytes on each side are looked at, so that one check never reads
    // the whole text. A run of more than 30 flag emoji can be judged wrong.
    let start = text.floor_char_boundary(at.saturating_sub(256));
    let end = text.ceil_char_boundary(at.saturating_add(256).min(text.len()));
    GraphemeCursor::new(at - start, end - start, true)
        .is_boundary(&text[start..end], 0)
        .unwrap_or(false)
}

impl Find {
    pub fn len(&self) -> usize {
        self.hits.len()
    }
    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }
    pub fn get(&self, index: usize) -> Option<Range<usize>> {
        self.hits.get(index).cloned()
    }
    pub fn next(&self, from: usize) -> Option<usize> {
        let index = self.hits.partition_point(|hit| hit.start < from);
        (!self.is_empty()).then(|| index % self.len())
    }
    pub fn previous(&self, before: usize) -> Option<usize> {
        let index = self.hits.partition_point(|hit| hit.end <= before);
        (!self.is_empty()).then(|| (index + self.len() - 1) % self.len())
    }
    pub fn index_of(&self, selection: Range<usize>) -> Option<usize> {
        let index = self
            .hits
            .binary_search_by_key(&selection.start, |hit| hit.start)
            .ok()?;
        (self.hits[index] == selection).then_some(index)
    }
    pub fn status(&self, current: Option<usize>, lang: &Lang) -> String {
        if self.too_long {
            return ReplaceError::SearchTooLong.sentence(lang);
        }
        let count = self.len() as u64;
        match (self.is_empty(), self.more, current) {
            (true, true, _) => lang.say("edit.too-many-places", &[]),
            (true, false, _) => lang.say("edit.not-found", &[]),
            (false, more, Some(index)) => {
                let key = if more {
                    "edit.place-more"
                } else {
                    "edit.place"
                };
                let number = lang.number(index as u64 + 1);
                lang.say(key, &[("number", &number), ("count", &lang.number(count))])
            }
            (false, more, None) => {
                let key = if more {
                    "edit.found-more"
                } else {
                    "edit.found"
                };
                lang.count(key, count, &[])
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplaceError {
    ResultTooLong,
    SearchTooLong,
}

impl ReplaceError {
    pub fn sentence(self, lang: &Lang) -> String {
        let key = match self {
            ReplaceError::ResultTooLong => "edit.result-too-long",
            ReplaceError::SearchTooLong => "edit.search-too-long",
        };
        lang.say(key, &[])
    }
}

/// The new text and where the cursor goes, or `None` if the selection is no match.
pub fn replace_one(
    text: &str,
    selection: Range<usize>,
    needle: &str,
    match_case: bool,
    replacement: &str,
) -> Result<Option<(String, usize)>, ReplaceError> {
    let Some(pattern) = pattern(needle, match_case)? else {
        return Ok(None);
    };
    if text.get(selection.clone()).is_none() {
        return Ok(None);
    }
    let found = pattern.find_at(text, selection.start).map(|m| m.range());
    if found.as_ref() != Some(&selection)
        || !whole(text, selection.start)
        || !whole(text, selection.end)
    {
        return Ok(None);
    }
    if text.len() - selection.len() + replacement.len() > MAX_RESULT {
        return Err(ReplaceError::ResultTooLong);
    }
    let cursor = selection.start + replacement.len();
    let mut out = text.to_string();
    out.replace_range(selection, replacement);
    Ok(Some((out, cursor)))
}

pub fn replace_all(
    text: &str,
    needle: &str,
    match_case: bool,
    replacement: &str,
) -> Result<(String, usize), ReplaceError> {
    let Some(pattern) = pattern(needle, match_case)? else {
        return Ok((text.to_string(), 0));
    };
    let (mut out, mut copied, mut count) = (String::new(), 0, 0);
    for found in places(text, &pattern).flatten() {
        let kept = &text[copied..found.start];
        if out.len() + kept.len() + replacement.len() > MAX_RESULT {
            return Err(ReplaceError::ResultTooLong);
        }
        out.push_str(kept);
        out.push_str(replacement);
        copied = found.end;
        count += 1;
    }
    let rest = &text[copied..];
    if count > 0 && out.len() + rest.len() > MAX_RESULT {
        return Err(ReplaceError::ResultTooLong);
    }
    out.push_str(rest);
    Ok((out, count))
}

pub fn replaced_sentence(count: usize, lang: &Lang) -> String {
    match count {
        0 => lang.say("edit.nothing-replaced", &[]),
        _ => lang.count("edit.replaced", count as u64, &[]),
    }
}

/// A line longer than this many characters is cut.
const LINE_CHARS: usize = 500;
/// And never after more than this many bytes, since one character can be long.
const LINE_BYTES: usize = 2_000;
/// How much of the shared start stays before the first difference in two long lines.
const BEFORE: usize = 80;
/// The most lines of both texts together. A comparison needs a few hundred bytes a
/// line, so this and a copy of two full texts stay below about 200 MB.
const MAX_LINES: usize = 200_000;
/// Unchanged lines shown before and after a change.
const CONTEXT: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Row<'a> {
    Line {
        change: Change,
        left: Option<usize>,
        right: Option<usize>,
        text: &'a str,
        cut_start: bool,
        cut_end: bool,
    },
    Folded(usize),
}

pub struct Rows {
    lines: Vec<Line>,
    items: Vec<Item>,
    coarse: bool,
}

#[derive(Clone, Copy)]
enum Item {
    Line {
        index: usize,
        left: Option<usize>,
        right: Option<usize>,
    },
    Folded(usize),
}

pub enum Comparison {
    NoRows(NoRows),
    Rows(Rows),
}

/// Why there are no lines to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoRows {
    NoText,
    SameText,
    SameLines,
    TooManyLines,
}

impl NoRows {
    pub fn sentence(self, lang: &Lang) -> String {
        let key = match self {
            NoRows::NoText => "edit.no-text",
            NoRows::SameText => "edit.same-text",
            NoRows::SameLines => "edit.same-lines",
            NoRows::TooManyLines => "edit.too-many-lines",
        };
        lang.say(key, &[("most", &lang.number(MAX_LINES as u64))])
    }
}

pub fn comparison(old: Option<&str>, new: Option<&str>) -> Comparison {
    let (Some(old), Some(new)) = (old, new) else {
        return Comparison::NoRows(NoRows::NoText);
    };
    if old == new {
        return Comparison::NoRows(NoRows::SameText);
    }
    let count = |text: &str| lines_of(text).take(MAX_LINES + 1).count();
    if count(old) + count(new) > MAX_LINES {
        return Comparison::NoRows(NoRows::TooManyLines);
    }
    let (lines, coarse) = compare(old, new);
    if lines.iter().all(|line| line.change == Change::Same) {
        return Comparison::NoRows(NoRows::SameLines);
    }
    let items = items(&lines);
    Comparison::Rows(Rows {
        lines,
        items,
        coarse,
    })
}

fn items(lines: &[Line]) -> Vec<Item> {
    let mut items = Vec::new();
    let (mut left, mut right, mut index) = (0, 0, 0);
    for run in lines.chunk_by(|a, b| (a.change == Change::Same) == (b.change == Change::Same)) {
        let same = run[0].change == Change::Same;
        let head = if index == 0 { 0 } else { CONTEXT };
        let tail = if index + run.len() == lines.len() {
            0
        } else {
            CONTEXT
        };
        // A fold takes a row itself, so hiding one line would gain nothing.
        let hidden = match run.len().saturating_sub(head + tail) {
            hidden if same && hidden > 1 => head..head + hidden,
            _ => 0..0,
        };
        for (i, line) in run.iter().enumerate() {
            left += usize::from(line.change != Change::Added);
            right += usize::from(line.change != Change::Removed);
            if !hidden.contains(&i) {
                items.push(Item::Line {
                    index: index + i,
                    left: (line.change != Change::Added).then_some(left),
                    right: (line.change != Change::Removed).then_some(right),
                });
            } else if i == hidden.start {
                items.push(Item::Folded(hidden.len()));
            }
        }
        index += run.len();
    }
    items
}

/// Where to begin with two lines that stand side by side. 0, unless their cut starts would
/// not show where they differ.
fn shown_from(old: &str, new: &str) -> usize {
    let ((old_start, old_cut), (new_start, new_cut)) = (cut(old), cut(new));
    if !old_cut && !new_cut {
        return 0;
    }
    let differs = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    if differs < old_start.len().min(new_start.len()) {
        return 0;
    }
    let mut at = old.floor_char_boundary(differs.saturating_sub(BEFORE));
    // Bounded, since one character can be any length.
    for _ in 0..BEFORE {
        if whole(old, at) {
            break;
        }
        at = old.floor_char_boundary(at - 1);
    }
    at
}

/// The start of a long line, ending between two characters.
fn cut(line: &str) -> (&str, bool) {
    let start = &line[..line.floor_char_boundary(LINE_BYTES + 4)];
    let end = start
        .grapheme_indices(true)
        .map(|(at, grapheme)| at + grapheme.len())
        .take(LINE_CHARS)
        .take_while(|&end| end <= LINE_BYTES)
        .last()
        .unwrap_or(0);
    (&line[..end], end < line.len())
}

impl Rows {
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    /// What to say above the rows, if the comparison is not the best one.
    pub fn note(&self, lang: &Lang) -> Option<String> {
        self.coarse.then(|| lang.say("edit.rough", &[]))
    }
    /// All of a line, however long it is.
    pub fn line(&self, index: usize) -> Option<&str> {
        match *self.items.get(index)? {
            Item::Folded(_) => None,
            Item::Line { index, .. } => Some(&self.lines[index].text),
        }
    }
    /// `beside` is the row that this one is shown next to. Two long lines are cut so that both
    /// show the first place where they differ.
    pub fn row(&self, index: usize, beside: Option<usize>) -> Option<Row<'_>> {
        let other = beside.and_then(|beside| self.line(beside));
        Some(match *self.items.get(index)? {
            Item::Folded(count) => Row::Folded(count),
            Item::Line { index, left, right } => {
                let line = &self.lines[index];
                let from = other.map_or(0, |other| shown_from(&line.text, other));
                let (text, cut_end) = cut(&line.text[from..]);
                Row::Line {
                    change: line.change,
                    left,
                    right,
                    text,
                    cut_start: from > 0,
                    cut_end,
                }
            }
        })
    }
}

pub fn folded_sentence(count: usize, lang: &Lang) -> String {
    lang.count("edit.folded", count as u64, &[])
}

/// The empty border around the code, in squares, as ISO/IEC 18004 asks.
const QUIET: usize = 4;
/// The bytes that fit into the largest code, whatever they are.
const QR_BYTES: u64 = 2_953;

/// Black squares on white, whatever the theme, so that a phone can read it.
pub struct Picture {
    pub side: u32,
    /// RGBA, row by row.
    pub pixels: Vec<u8>,
}

pub fn qr_picture(text: &str, room: u32, lang: &Lang) -> Result<Picture, String> {
    if text.is_empty() {
        return Err(lang.say("edit.no-code", &[]));
    }
    let code = qr(text).map_err(|_| {
        let most = lang.number(QR_BYTES);
        lang.count("edit.code-too-long", text.len() as u64, &[("most", &most)])
    })?;
    let modules = code.size + 2 * QUIET;
    // No camera can read squares of one pixel. The picture is larger than the room then.
    let scale = (room as usize / modules).max(2);
    let side = modules * scale;
    let mut pixels = vec![255; side * side * 4];
    for (i, _) in code.dark.iter().enumerate().filter(|(_, dark)| **dark) {
        let x = (i % code.size + QUIET) * scale;
        let y = (i / code.size + QUIET) * scale;
        for row in y..y + scale {
            let from = (row * side + x) * 4;
            for pixel in pixels[from..from + scale * 4].as_chunks_mut::<4>().0 {
                pixel[..3].fill(0);
            }
        }
    }
    Ok(Picture {
        side: side as u32,
        pixels,
    })
}

/// A letter of a script that puts no spaces between words: Chinese, Japanese, Thai,
/// Lao, Burmese or Khmer. `counts` takes each Chinese character for a word there.
fn unspaced(c: char) -> bool {
    matches!(c,
        '\u{e00}'..='\u{eff}' | '\u{1000}'..='\u{109f}' | '\u{1780}'..='\u{17ff}'
        | '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{ff66}'..='\u{ff9f}'
        | '\u{20000}'..='\u{3ffff}')
}

pub fn counts_line(text: &str, lang: &Lang) -> String {
    let counts = counts(text);
    let counted = |key, number: usize| lang.count(key, number as u64, &[]);
    let mut parts = vec![counted("edit.characters", counts.chars)];
    if !text.chars().any(unspaced) {
        parts.push(counted("edit.words", counts.words));
    }
    parts.push(counted("edit.lines", counts.lines));
    parts.push(counted("edit.bytes", counts.bytes));
    parts.join(", ")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Save {
    Nothing,
    Text,
    LosesFormatting,
    /// The history refuses it, and the clip stays as it was.
    Empty,
    /// The history refuses it. This is the most bytes that a clip may have.
    TooLarge(u64),
}

impl Save {
    pub fn warning(self, lang: &Lang) -> Option<String> {
        let (key, most) = match self {
            Save::Nothing | Save::Text => return None,
            Save::LosesFormatting => ("edit.loses-formatting", 0),
            Save::Empty => ("edit.empty", 0),
            Save::TooLarge(most) => ("edit.too-large", most >> 20),
        };
        Some(lang.say(key, &[("most", &lang.number(most))]))
    }
}

/// `most` is the maximum size of a clip in bytes.
pub fn save(original: &str, edited: &str, formatted: bool, most: u64) -> Save {
    if original == edited {
        Save::Nothing
    } else if edited.is_empty() {
        Save::Empty
    } else if edited.len() as u64 > most {
        Save::TooLarge(most)
    } else if formatted {
        Save::LosesFormatting
    } else {
        Save::Text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn en() -> Lang {
        Lang::new("en", &[])
    }

    fn de() -> Lang {
        Lang::new("de", &[])
    }

    fn found<'a>(text: &'a str, needle: &str, match_case: bool) -> Vec<&'a str> {
        let find = find(text, needle, match_case);
        (0..find.len())
            .map(|i| &text[find.get(i).unwrap()])
            .collect()
    }

    #[test]
    fn matches_are_counted_and_named_by_their_place() {
        let find = find("one two one two one", "one", true);
        assert_eq!(find.status(Some(1), &en()), "2 of 3");
        assert_eq!(find.status(Some(1), &de()), "2 von 3");
        assert_eq!(find.status(None, &en()), "3 found");
        assert_eq!(find.status(None, &de()), "3 gefunden");
        let none = self::find("abc", "x", true);
        assert_eq!(none.status(None, &en()), "Not found");
        assert_eq!(none.status(None, &de()), "Nicht gefunden");
        let many = self::find(&"a".repeat(1234), "a", true);
        assert_eq!(many.status(Some(1233), &en()), "1,234 of 1,234");
        assert_eq!(many.status(Some(1233), &de()), "1.234 von 1.234");
        assert_eq!(many.status(None, &de()), "1.234 gefunden");
    }

    #[test]
    fn next_and_previous_start_at_the_cursor_and_wrap_around() {
        let find = find("ab ab ab", "ab", true);
        assert_eq!(find.next(0), Some(0));
        assert_eq!(find.next(2), Some(1));
        assert_eq!(find.next(7), Some(0));
        assert_eq!(find.previous(8), Some(2));
        assert_eq!(find.previous(5), Some(1));
        assert_eq!(find.previous(1), Some(2));
        assert_eq!(find.index_of(3..5), Some(1));
        assert_eq!(find.index_of(3..4), None);
        assert_eq!(self::find("ab", "x", true).next(0), None);
    }

    #[test]
    fn upper_and_lower_case_count_only_when_asked() {
        assert_eq!(found("Ärger ärger", "ärger", true), ["ärger"]);
        assert_eq!(found("Ärger ärger", "ärger", false), ["Ärger", "ärger"]);
    }

    #[test]
    fn the_search_text_is_no_pattern() {
        assert_eq!(found("a.c abc", "a.c", false), ["a.c"]);
    }

    #[test]
    fn an_empty_search_finds_nothing() {
        assert!(find("abc", "", true).is_empty());
        assert_eq!(replace_all("abc", "", true, "x"), Ok(("abc".into(), 0)));
    }

    #[test]
    fn a_letter_is_never_taken_from_its_accent() {
        assert_eq!(found("cafe\u{301} e", "e", true), ["e"]);
        assert_eq!(find("cafe\u{301} e", "e", true).get(0), Some(7..8));
        assert!(find("cafe\u{301}", "\u{301}", true).is_empty());
        assert!(find("\u{1F468}\u{200D}\u{1F469}", "\u{1F469}", true).is_empty());
        // A rejected place must not hide a good one that overlaps it.
        assert_eq!(find("x\u{301}xx", "xx", true).get(0), Some(3..5));
        assert_eq!(found("a\r\nb", "\n", true), ["\n"]);
    }

    #[test]
    fn a_very_common_search_stops_counting_and_says_so() {
        let find = find_at_most("aaaaa", "a", true, 3);
        assert_eq!(find.len(), 3);
        assert_eq!(
            find.status(Some(0), &en()),
            "1 of 3 found, not all of the text was searched"
        );
        assert_eq!(
            find.status(None, &en()),
            "3 found, not all of the text was searched"
        );
        assert_eq!(
            find.status(Some(0), &de()),
            "1 von 3 gefundenen, nicht der ganze Text wurde durchsucht"
        );
        assert_eq!(
            find.status(None, &de()),
            "3 gefunden, nicht der ganze Text wurde durchsucht"
        );
        // Places that split a character count against the limit as well.
        let find = find_at_most("e\u{301}e\u{301}e", "e", true, 2);
        assert_eq!(
            find.status(None, &en()),
            "Too many places to search. Type more of what you look for."
        );
        assert_eq!(
            find.status(None, &de()),
            "Zu viele Stellen zum Durchsuchen. Geben Sie mehr von dem ein, was Sie suchen."
        );
    }

    #[test]
    fn replace_changes_only_the_selected_match() {
        let done = replace_one("ab ab", 3..5, "ab", true, "abab");
        assert_eq!(done, Ok(Some(("ab abab".into(), 7))));
        assert_eq!(replace_one("ab ab", 1..3, "ab", true, "x"), Ok(None));
        assert_eq!(replace_one("ab", 0..9, "ab", true, "x"), Ok(None));
    }

    #[test]
    fn replace_never_cuts_an_accent_off_its_letter() {
        let done = replace_one("cafe\u{301}", 3..4, "e", true, "a");
        assert_eq!(done, Ok(None));
        let done = replace_one("e\u{301}", 1..3, "\u{301}", true, "a");
        assert_eq!(done, Ok(None));
    }

    #[test]
    fn replace_all_says_how_many_and_does_not_search_its_own_work() {
        let done = replace_all("a-a-a", "a", true, "aa");
        assert_eq!(done, Ok(("aa-aa-aa".into(), 3)));
        for (count, english, german) in [
            (0, "Nothing to replace.", "Es gibt nichts zu ersetzen."),
            (1, "1 match replaced.", "1 Stelle ersetzt."),
            (3, "3 matches replaced.", "3 Stellen ersetzt."),
            (1234, "1,234 matches replaced.", "1.234 Stellen ersetzt."),
        ] {
            assert_eq!(replaced_sentence(count, &en()), english);
            assert_eq!(replaced_sentence(count, &de()), german);
        }
    }

    #[test]
    fn replace_all_refuses_a_result_that_is_too_long() {
        let long = "x".repeat(MAX_RESULT / 2 + 1);
        assert_eq!(
            replace_all("aa", "a", true, &long),
            Err(ReplaceError::ResultTooLong)
        );
        // Too long only with the text after the last match.
        let long = "x".repeat(MAX_RESULT - 5);
        assert_eq!(
            replace_all("abbbbbbbbbb", "a", true, &long),
            Err(ReplaceError::ResultTooLong)
        );
        assert_eq!(
            replace_one("abbbbbbbbbb", 0..1, "a", true, &long),
            Err(ReplaceError::ResultTooLong)
        );
    }

    #[test]
    fn a_search_text_too_long_to_search_for_is_said_to_be_so() {
        let long = "a".repeat(1 << 20);
        assert_eq!(
            find(&long, &long, false).status(None, &en()),
            "The search text is too long. Search for a shorter part of it."
        );
        assert_eq!(
            find(&long, &long, false).status(None, &de()),
            "Der gesuchte Text ist zu lang. Suchen Sie nach einem kürzeren Teil davon."
        );
        assert_eq!(
            replace_all(&long, &long, false, "b"),
            Err(ReplaceError::SearchTooLong)
        );
        assert_eq!(
            replace_one(&long, 0..long.len(), &long, false, "b"),
            Err(ReplaceError::SearchTooLong)
        );
    }

    fn rows(old: &str, new: &str) -> Rows {
        match comparison(Some(old), Some(new)) {
            Comparison::Rows(rows) => rows,
            Comparison::NoRows(why) => panic!("{why:?}"),
        }
    }

    fn drawn(rows: &Rows) -> Vec<String> {
        (0..rows.len())
            .map(|i| match rows.row(i, None).unwrap() {
                Row::Folded(n) => folded_sentence(n, &en()),
                Row::Line {
                    change,
                    left,
                    right,
                    text,
                    ..
                } => {
                    let sign = match change {
                        Change::Same => ' ',
                        Change::Added => '+',
                        Change::Removed => '-',
                    };
                    let n = |n: Option<usize>| n.map_or(".".into(), |n| n.to_string());
                    format!("{sign}{} {} {text}", n(left), n(right))
                }
            })
            .collect()
    }

    #[test]
    fn changed_lines_show_both_numbers_and_long_same_parts_fold() {
        let old: String = (1..=20).map(|i| format!("l{i}\n")).collect();
        let new = old.replace("l10\n", "new\n");
        assert_eq!(
            drawn(&rows(&old, &new)),
            [
                "6 lines are the same",
                " 7 7 l7",
                " 8 8 l8",
                " 9 9 l9",
                "-10 . l10",
                "+. 10 new",
                " 11 11 l11",
                " 12 12 l12",
                " 13 13 l13",
                "7 lines are the same",
            ]
        );
        assert_eq!(folded_sentence(2098, &de()), "2.098 Zeilen sind gleich");
    }

    #[test]
    fn a_single_hidden_line_is_shown_instead_of_folded() {
        assert_eq!(drawn(&rows("a\nb\nc\nd\nx", "a\nb\nc\nd\ny"))[0], " 1 1 a");
    }

    #[test]
    fn long_lines_are_cut_between_characters_and_marked() {
        for long in [
            "e\u{301}".repeat(600),
            format!("a{}", "\u{301}".repeat(5000)),
        ] {
            let rows = rows(&long, "short");
            let Some(Row::Line { text, cut_end, .. }) = rows.row(0, None) else {
                panic!("no row");
            };
            assert!(cut_end);
            assert!(text.len() <= LINE_BYTES && long.starts_with(text));
            assert!(text.graphemes(true).count() <= LINE_CHARS);
        }
        let rows = rows(&"é".repeat(600), "é");
        let Some(Row::Line { text, cut_end, .. }) = rows.row(0, None) else {
            panic!("no row");
        };
        assert_eq!((text.chars().count(), cut_end), (LINE_CHARS, true));
    }

    fn no_rows(old: Option<&str>, new: Option<&str>) -> NoRows {
        match comparison(old, new) {
            Comparison::NoRows(why) => why,
            Comparison::Rows(_) => panic!("rows"),
        }
    }

    #[test]
    fn a_sentence_stands_for_equal_texts_and_for_what_is_no_text() {
        assert_eq!(no_rows(Some("a"), Some("a")), NoRows::SameText);
        assert_eq!(no_rows(Some("a\r\n"), Some("a")), NoRows::SameLines);
        assert_eq!(no_rows(Some("a\rb"), Some("a\nb")), NoRows::SameLines);
        assert_eq!(no_rows(None, Some("a")), NoRows::NoText);
        assert_eq!(no_rows(None, None), NoRows::NoText);
        for (why, english, german) in [
            (
                NoRows::NoText,
                "Only text can be compared, and at least one of the two clips has none.",
                "Nur Text lässt sich vergleichen, und mindestens einer der beiden Clips hat keinen.",
            ),
            (
                NoRows::SameText,
                "Both texts are the same.",
                "Beide Texte sind gleich.",
            ),
            (
                NoRows::SameLines,
                "The lines are the same. Only the line endings differ.",
                "Die Zeilen sind gleich. Nur die Zeilenenden unterscheiden sich.",
            ),
        ] {
            assert_eq!(why.sentence(&en()), english);
            assert_eq!(why.sentence(&de()), german);
        }
    }

    #[test]
    fn too_many_lines_get_a_sentence_instead_of_a_comparison() {
        let old = "a\r".repeat(MAX_LINES / 2);
        let new = "b\n".repeat(MAX_LINES / 2 + 1);
        let why = no_rows(Some(&old), Some(&new));
        assert_eq!(why, NoRows::TooManyLines);
        assert_eq!(
            why.sentence(&en()),
            "These two texts have more than 200,000 lines together, which is too many to compare."
        );
        assert_eq!(
            why.sentence(&de()),
            "Die beiden Texte haben zusammen mehr als 200.000 Zeilen. Das sind zu viele für einen Vergleich."
        );
    }

    #[test]
    fn a_rough_comparison_says_that_it_is_one() {
        let mut rows = rows("a", "b");
        assert_eq!(rows.note(&en()), None);
        rows.coarse = true;
        assert_eq!(
            rows.note(&en()).unwrap(),
            "The comparison took too long, so some equal lines may show as removed and added."
        );
        assert_eq!(
            rows.note(&de()).unwrap(),
            "Der Vergleich hat zu lange gedauert. Deshalb können gleiche Zeilen als entfernt und hinzugefügt erscheinen."
        );
    }

    /// The text of two rows side by side, and whether its start and its end are cut.
    fn pieces(rows: &Rows, old: usize, new: usize) -> [(&str, bool, bool); 2] {
        [(old, new), (new, old)].map(|(row, beside)| match rows.row(row, Some(beside)) {
            Some(Row::Line {
                text,
                cut_start,
                cut_end,
                ..
            }) => (text, cut_start, cut_end),
            _ => panic!("no line"),
        })
    }

    #[test]
    fn long_lines_that_differ_far_in_show_the_difference() {
        let old = format!("{}old{}", "é".repeat(3000), "z".repeat(3000));
        let new = old.replace("old", "new");
        // Another line above it must not get in the way.
        for (before, at) in [("", 0), ("short\n", 1)] {
            let rows = rows(&format!("{before}{old}"), &new);
            let pieces = pieces(&rows, at, at + 1);
            for (piece, word) in pieces.iter().zip(["old", "new"]) {
                assert!(piece.0.starts_with(&"é".repeat(40)));
                assert!(piece.0.contains(word));
                assert_eq!((piece.1, piece.2), (true, true));
            }
            assert_eq!(rows.line(at), Some(&*old));
        }
    }

    #[test]
    fn a_difference_near_the_start_leaves_the_start_alone() {
        let old = "a".repeat(600);
        let rows = rows(&old, &format!("b{old}"));
        assert!(pieces(&rows, 0, 1).iter().all(|piece| !piece.1));
    }

    #[test]
    fn the_code_is_black_on_white_in_whole_squares_with_a_quiet_edge() {
        let modules = hoardling_core::qr::qr("hi").unwrap().size + 2 * QUIET;
        let picture = qr_picture("hi", 300, &en()).unwrap();
        let scale = 300 / modules;
        assert_eq!(picture.side as usize, modules * scale);
        assert_eq!(picture.pixels.len(), (modules * scale).pow(2) * 4);
        let at = |x: usize, y: usize| {
            let i = (y * picture.side as usize + x) * 4;
            picture.pixels[i..i + 4].to_vec()
        };
        let code = hoardling_core::qr::qr("hi").unwrap();
        for y in 0..modules {
            for x in 0..modules {
                let inside = |n: usize| (QUIET..QUIET + code.size).contains(&n);
                let dark = inside(x) && inside(y) && code.dark[(y - QUIET) * code.size + x - QUIET];
                let shade = if dark { 0 } else { 255 };
                let centre = |n: usize| n * scale + scale / 2;
                assert_eq!(at(centre(x), centre(y)), [shade, shade, shade, 255]);
            }
        }
        let least = qr_picture("hi", 1, &en()).unwrap();
        assert_eq!(least.side as usize, 2 * modules);
    }

    /// What a scanner reads from the finished picture.
    fn scanned(picture: &Picture) -> Vec<u8> {
        let side = picture.side as usize;
        let mut image = rqrr::PreparedImage::prepare_from_greyscale(side, side, |x, y| {
            picture.pixels[(y * side + x) * 4]
        });
        let grids = image.detect_grids();
        assert_eq!(grids.len(), 1);
        let mut bytes = Vec::new();
        grids[0].decode_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn a_scanner_reads_back_exactly_the_bytes_of_the_clip() {
        for text in [
            "こんにちは世界、これは日本語のテキストです。".to_string(),
            "Съешь же ещё этих мягких французских булок".into(),
            "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} \u{1F600}".repeat(20),
            "aABCDEFGHIJ".repeat(268),
            "a".repeat(2953),
        ] {
            let picture = qr_picture(&text, 800, &en()).unwrap();
            assert_eq!(scanned(&picture), text.as_bytes());
        }
    }

    #[test]
    fn a_text_too_long_for_a_code_is_told_how_long_it_may_be() {
        let refused = |bytes, lang: &Lang| qr_picture(&"a".repeat(bytes), 100, lang).err();
        assert_eq!(refused(QR_BYTES as usize, &en()), None);
        assert_eq!(
            refused(2954, &en()).unwrap(),
            "This text is too long for a QR code. It has 2,954 bytes, and up to 2,953 always fit."
        );
        assert_eq!(
            refused(2954, &de()).unwrap(),
            "Dieser Text ist zu lang für einen QR-Code. Er hat 2.954 Bytes, und bis zu 2.953 passen immer hinein."
        );
        assert_eq!(
            refused(0, &en()).unwrap(),
            "There is no text to show as a QR code."
        );
        assert_eq!(
            refused(0, &de()).unwrap(),
            "Es gibt keinen Text, der sich als QR-Code zeigen lässt."
        );
    }

    #[test]
    fn counts_read_as_one_line() {
        let text = format!("{}ü", "word\n".repeat(1200));
        assert_eq!(
            counts_line(&text, &en()),
            "6,001 characters, 1,201 words, 1,201 lines, 6,002 bytes"
        );
        assert_eq!(
            counts_line(&text, &de()),
            "6.001 Zeichen, 1.201 Wörter, 1.201 Zeilen, 6.002 Bytes"
        );
        for (text, english, german) in [
            (
                "a",
                "1 character, 1 word, 1 line, 1 byte",
                "1 Zeichen, 1 Wort, 1 Zeile, 1 Byte",
            ),
            (
                "",
                "0 characters, 0 words, 0 lines, 0 bytes",
                "0 Zeichen, 0 Wörter, 0 Zeilen, 0 Bytes",
            ),
        ] {
            assert_eq!(counts_line(text, &en()), english);
            assert_eq!(counts_line(text, &de()), german);
        }
    }

    #[test]
    fn words_are_left_out_where_spaces_do_not_part_them() {
        assert_eq!(
            counts_line("中文很好", &en()),
            "4 characters, 1 line, 12 bytes"
        );
        assert_eq!(counts_line("ひら", &en()), "2 characters, 1 line, 6 bytes");
        assert_eq!(counts_line("ไทย", &en()), "3 characters, 1 line, 9 bytes");
        assert!(counts_line("한국어 글", &en()).contains("2 words"));
    }

    #[test]
    fn saving_is_offered_for_a_change_and_warns_about_formatting() {
        assert_eq!(save("a", "a", true, 1), Save::Nothing);
        assert_eq!(save("a", "b", false, 1), Save::Text);
        assert_eq!(save("a", "b", true, 1), Save::LosesFormatting);
        assert_eq!(Save::Nothing.warning(&en()), None);
        assert_eq!(Save::Text.warning(&en()), None);
        assert_eq!(
            Save::LosesFormatting.warning(&en()).unwrap(),
            "Saving keeps only the plain text, so this clip loses its formatting."
        );
        assert_eq!(
            Save::LosesFormatting.warning(&de()).unwrap(),
            "Beim Speichern bleibt nur der reine Text, deshalb verliert dieser Clip seine Formatierung."
        );
    }

    #[test]
    fn a_text_that_the_history_refuses_is_named_before_it_is_saved() {
        let most = 2 << 20;
        let full = "é".repeat(1 << 20);
        assert_eq!(save("a", &full, false, most), Save::Text);
        // A clip from before the maximum was lowered.
        let larger = format!("{full}a");
        assert_eq!(save(&larger, &larger, true, most), Save::Nothing);
        for (edited, english, german) in [
            (
                "",
                "An empty text is not saved, so this clip keeps the text it had.",
                "Ein leerer Text wird nicht gespeichert, deshalb behält dieser Clip seinen bisherigen Text.",
            ),
            (
                &larger,
                "A clip may have up to 2 MB, so this text is not saved yet. Shorten it, or raise “Maximum clip size”.",
                "Ein Clip darf höchstens 2 MB groß sein, deshalb ist dieser Text noch nicht gespeichert. Kürzen Sie ihn, oder erhöhen Sie „Maximale Clipgröße“.",
            ),
        ] {
            let save = save("a", edited, true, most);
            assert_eq!(save.warning(&en()).unwrap(), english);
            assert_eq!(save.warning(&de()).unwrap(), german);
        }
    }
}
