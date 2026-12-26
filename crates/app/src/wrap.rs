//! Where lines of code go on below when they are longer than the preview is wide.

use std::ops::Range;

/// Breaks every line that is longer than `columns` after a space, after a sign if what stands between
/// two spaces is too long for a line, and inside a word only if the word alone is. What goes on below is indented like its line, and by two more columns.
/// Tabs become spaces, because Slint gives every one of them the same width.
///
/// `found` are parts of `text` in their order. They come back as parts of the new text, each within a
/// line.
pub fn code(text: &str, found: &[Range<usize>], columns: usize) -> (String, Vec<Range<usize>>) {
    // A window that was never shown has no width.
    let columns = columns.max(20);
    // Without an end, deep lines would leave no room for their words.
    let deepest = columns - 10;
    let mut shown = Shown::default();
    let mut start = 0;
    for line in text.split('\n') {
        if start > 0 {
            shown.text.push('\n');
        }
        let mut at = start + line.len() - line.trim_start().len();
        let end = start + line.len();
        let indent = blank(&text[start..at], 0);
        let below = (indent + 2).min(deepest);
        let mut column = 0;
        let mut gap = indent.min(deepest);
        let mut whole = false;
        // Whether a word starts here, and not what is behind a sign.
        let mut fresh = true;
        while at < end {
            if fresh {
                whole = fits(&text[at..end], columns - below);
            }
            let word = &text[at..at + word_end(&text[at..end], whole)];
            let letters = word.trim_end();
            let wide: usize = letters.chars().map(width).sum();
            if column > 0 && column + gap + wide > columns {
                shown.text.push('\n');
                column = 0;
                gap = below;
            }
            // One space is what it was, and stays marked between two words.
            if column > 0 && gap == 1 {
                shown.push(at - 1, " ");
            } else {
                shown.blank(gap);
            }
            column += gap;
            for (offset, letter) in letters.char_indices() {
                if column + width(letter) > columns {
                    shown.text.push('\n');
                    shown.blank(below);
                    column = below;
                }
                shown.push(at + offset, &letters[offset..offset + letter.len_utf8()]);
                column += width(letter);
            }
            gap = blank(&word[letters.len()..], column);
            fresh = letters.len() < word.len();
            at += word.len();
        }
        start = end + 1;
    }
    let found = found.iter().flat_map(|part| shown.places(part)).collect();
    (shown.text, found)
}

#[derive(Default)]
struct Shown {
    text: String,
    /// Where the text came from, and where it is now. Everything in one of them stands side by side.
    parts: Vec<(Range<usize>, usize)>,
}

impl Shown {
    fn push(&mut self, from: usize, letters: &str) {
        match self.parts.last_mut() {
            Some((part, to)) if part.end == from && *to + part.len() == self.text.len() => {
                part.end += letters.len();
            }
            _ => self
                .parts
                .push((from..from + letters.len(), self.text.len())),
        }
        self.text.push_str(letters);
    }

    fn blank(&mut self, columns: usize) {
        self.text.extend(std::iter::repeat_n(' ', columns));
    }

    fn places<'a>(&'a self, found: &'a Range<usize>) -> impl Iterator<Item = Range<usize>> + 'a {
        let first = self
            .parts
            .partition_point(|(part, _)| part.end <= found.start);
        let parts = self.parts[first..].iter();
        parts
            .take_while(|(part, _)| part.start < found.end)
            .map(|(part, to)| {
                let start = found.start.max(part.start) - part.start;
                let end = found.end.min(part.end) - part.start;
                to + start..to + end
            })
    }
}

/// Whether `text` has a space within so many columns.
fn fits(text: &str, columns: usize) -> bool {
    let mut room = columns;
    for letter in text.chars().take_while(|c| !c.is_whitespace()) {
        let Some(left) = room.checked_sub(width(letter)) else {
            return false;
        };
        room = left;
    }
    true
}

/// The first place where a line may end, behind the spaces there. Signs are none if a word is to stay
/// `whole`.
fn word_end(text: &str, whole: bool) -> usize {
    let mut before = ' ';
    let mut letters = text.char_indices().peekable();
    while let Some((_, letter)) = letters.next() {
        let Some(&(at, next)) = letters.peek() else {
            break;
        };
        let space = letter.is_whitespace() && !next.is_whitespace();
        if space || !whole && ends(before, letter, next) {
            return at;
        }
        before = letter;
    }
    text.len()
}

// Names, numbers, flags and quoted words stay whole, and no line starts with a comma or a bracket that
// closes.
fn ends(before: char, letter: char, next: char) -> bool {
    let named = |c: char| c.is_alphanumeric() || c == '_';
    let opens = |c: char| named(c) || "([{<\"'`&*-!$#@".contains(c);
    match letter {
        ',' => opens(next) && !(before.is_ascii_digit() && next.is_ascii_digit()),
        ';' => opens(next),
        '(' => (named(before) || "!>".contains(before)) && opens(next),
        '{' => (named(before) || before == ')') && opens(next),
        ')' | '}' => named(next) || next == '{',
        '>' => (named(before) || "\"'/".contains(before)) && (named(next) || next == '<'),
        '.' => ")]}".contains(before) && named(next),
        '/' | '|' | '&' | '?' => named(before) && named(next),
        _ => width(letter) == 2 && named(next),
    }
}

/// How many columns the spaces and tabs in `text` take up from `column` on.
fn blank(text: &str, column: usize) -> usize {
    let end = text.chars().fold(column, |at, space| match space {
        '\t' => (at / TAB + 1) * TAB,
        _ => at + width(space),
    });
    end - column
}

const TAB: usize = 4;

/// How many columns of a fixed-width font a letter takes up.
fn width(letter: char) -> usize {
    match u32::from(letter) {
        // Accents, joiners and the variants of an emoji belong to the letter before them.
        0x300..=0x36f | 0x200b..=0x200f | 0x20d0..=0x20ff | 0xfe00..=0xfe0f | 0x1f3fb..=0x1f3ff => {
            0
        }
        0x1100..=0x115f
        | 0x2e80..=0xa4cf
        | 0xac00..=0xd7a3
        | 0xf900..=0xfaff
        | 0xfe30..=0xfe6f
        | 0xff00..=0xff60
        | 0xffe0..=0xffe6
        | 0x1f300..=0x1faff
        | 0x20000..=0x3fffd => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    fn code(text: &str, columns: usize) -> String {
        super::code(text, &[], columns).0
    }

    #[test]
    fn code_goes_on_below_after_a_space_or_a_sign() {
        for (text, columns, shown) in [
            ("", 20, ""),
            (
                "let a = 1;\n\nlet b = 2;\n",
                20,
                "let a = 1;\n\nlet b = 2;\n",
            ),
            // Exactly as long as the line, and one longer.
            ("aaaaaaaaa bbbbbbbbbb", 20, "aaaaaaaaa bbbbbbbbbb"),
            ("aaaaaaaaa bbbbbbbbbbb", 20, "aaaaaaaaa\n  bbbbbbbbbbb"),
            (
                "    fn run() -> Result<T, E> {",
                24,
                "    fn run() ->\n      Result<T, E> {",
            ),
            (
                "        Err(error) => return Err(error),",
                36,
                "        Err(error) => return\n          Err(error),",
            ),
            (
                "call(first_one, second_one, third_one)",
                22,
                "call(first_one,\n  second_one,\n  third_one)",
            ),
            (
                "select(first_one,second_one,third_one)",
                22,
                "select(first_one,\n  second_one,\n  third_one)",
            ),
            (
                "items.iter().map(double).filter(even).sum()",
                24,
                "items.iter().map(\n  double).filter(even).\n  sum()",
            ),
            (
                "/home/mira/projects/hoardling/notes",
                24,
                "/home/mira/projects/\n  hoardling/notes",
            ),
            // The end of a line is no reason to break it.
            (
                "aaaaaaaaa bbbbbbbbbb   \r\nc",
                20,
                "aaaaaaaaa bbbbbbbbbb\nc",
            ),
        ] {
            assert_eq!(code(text, columns), shown, "{text}");
        }
    }

    #[test]
    fn names_flags_and_numbers_stay_whole() {
        for word in [
            "--format=json",
            "-preset",
            "font-size",
            "snake_case",
            "1,234,567",
            "2026-10-01",
            "14:20",
            "\"quoted\"",
            "&mut",
            "$HOME",
            "Option<T>",
            "std::fs",
            "{:?}",
            "f()",
            "a[0]",
            "<div",
            "</div>",
            "talk.mp4",
            "0.75",
            "//",
            "->",
            "();",
        ] {
            let before = "a".repeat(19);
            let shown = code(&format!("{before} {word}"), 18 + word.len());
            assert_eq!(shown, format!("{before}\n  {word}"));
        }
    }

    #[test]
    fn a_word_longer_than_the_line_is_cut() {
        let long = "x".repeat(50);
        let shown = format!(
            "  let a =\n    {0}\n    {0}\n    {0}\n    xx;",
            "x".repeat(16)
        );
        assert_eq!(code(&format!("  let a = {long};"), 20), shown);
        assert_eq!(
            code(&long, 25),
            format!("{}\n  {}\n  xx", &long[..25], &long[..23])
        );
    }

    #[test]
    fn tabs_and_wide_signs_count_as_what_they_take_up() {
        for (text, columns, shown) in [
            ("\tif a {\n\t\tb();", 20, "    if a {\n        b();"),
            ("a\tb\nabcd\te", 20, "a   b\nabcd    e"),
            (
                "\tlet value = compute();",
                24,
                "    let value =\n      compute();",
            ),
            (
                "x = \"東京都渋谷区\"; // 神宮前",
                20,
                "x = \"東京都渋谷区\";\n  // 神宮前",
            ),
            // Nothing but the width ends a line in a script without spaces.
            (
                "東京都渋谷区神宮前丁目番号",
                20,
                "東京都渋谷区神宮前丁\n  目番号",
            ),
            ("e\u{301}e\u{301}e\u{301}", 20, "e\u{301}e\u{301}e\u{301}"),
        ] {
            assert_eq!(code(text, columns), shown, "{text}");
        }
    }

    #[test]
    fn a_deep_line_keeps_room_for_its_words() {
        let text = format!("{}deeply_nested(call);", " ".repeat(60));
        let shown = code(&text, 34);
        let rows: Vec<&str> = shown.lines().collect();
        assert_eq!(
            rows,
            [
                format!("{}deeply_nes", " ".repeat(24)),
                format!("{}ted(call);", " ".repeat(24)),
            ]
        );
    }

    #[test]
    fn no_line_is_longer_than_the_preview() {
        let text = include_str!("cues.rs");
        for columns in [20, 34, 61] {
            let shown = code(text, columns);
            assert!(shown.lines().all(|row| row.chars().count() <= columns));
            let letters = |text: &str| text.split_whitespace().collect::<String>();
            assert_eq!(letters(&shown), letters(text));
        }
    }

    #[test]
    fn matches_are_found_again() {
        for (text, part, shown) in [
            ("let a = 1;\nlet b = 2;", "let", vec!["let", "let"]),
            // The indentation below is no part of it.
            ("aaaaaaaaaaaaaaaa -> bbbbbb", "a -> b", vec!["a ->", "b"]),
            ("aaaaaaaaaaaaa b c dd", "b c d", vec!["b c d"]),
            ("a\tb", "a\tb", vec!["a", "b"]),
            ("\t\tname = 1", "name", vec!["name"]),
            ("a  b", "a  b", vec!["a", "b"]),
            ("東京都渋谷区神宮前丁目番号", "丁目", vec!["丁", "目"]),
            ("xxxxxxxxxxxxxxxxxxxyyxxx", "yy", vec!["y", "y"]),
            ("a\n\nb", "a\n\nb", vec!["a", "b"]),
        ] {
            let found: Vec<_> = text
                .match_indices(part)
                .map(|(at, part)| at..at + part.len())
                .collect();
            let (now, found) = super::code(text, &found, 20);
            let found: Vec<&str> = found.into_iter().map(|part| &now[part]).collect();
            assert_eq!(found, shown, "{text}");
        }
    }
}
