//! What a search sees of a text. What is typed, what is in the index, what is read
//! from the clips and what is marked all come through here, so that they agree.

use std::borrow::Cow;
use std::iter::once;
use std::ops::Range;
use unicode_normalization::char::canonical_combining_class;
use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfc_quick};

/// A text without its NULs, and with a letter and its accent as one sign.
pub(crate) struct Seen<'t> {
    pub(crate) text: Cow<'t, str>,
    // The parts that differ: where they are here, and where in the text itself.
    changed: Vec<(Range<usize>, Range<usize>)>,
}

impl<'t> Seen<'t> {
    pub(crate) fn new(text: &'t str) -> Seen<'t> {
        let mut seen = Seen {
            text: Cow::Borrowed(text),
            changed: Vec::new(),
        };
        if is_seen_as_it_is(text) {
            return seen;
        }
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        while at < text.len() {
            let mut rest = text[at..].char_indices();
            let first = rest.next().map(|(_, c)| c).filter(|c| stands_alone(*c));
            let len = rest
                .find(|(_, c)| stands_alone(*c))
                .map_or(text.len() - at, |(len, _)| len);
            let part = &text[at..at + len];
            match first {
                Some(c) if c.len_utf8() == len => out.push(known(c)),
                _ => {
                    let letters = part.chars().filter(|c| *c != '\0').map(known);
                    let new: String = letters.nfc().collect();
                    let same: usize = part
                        .chars()
                        .zip(new.chars())
                        .take_while(|(a, b)| a == b)
                        .map(|(a, _)| a.len_utf8())
                        .sum();
                    let start = out.len() + same;
                    out.push_str(&new);
                    if same < len {
                        seen.changed.push((start..out.len(), at + same..at + len));
                    }
                }
            }
            at += len;
        }
        seen.text = Cow::Owned(out);
        seen
    }

    /// Where a part of what is seen is in the text itself.
    pub(crate) fn place(&self, part: &Range<usize>) -> Range<usize> {
        let after = |n: usize, at: usize| match self.changed[..n].last() {
            Some((here, there)) => there.end + at - here.end,
            None => at,
        };
        let n = self.changed.partition_point(|c| c.0.end <= part.start);
        let start = match self.changed.get(n) {
            Some((here, there)) if here.start < part.start => there.start,
            _ => after(n, part.start),
        };
        let n = self.changed.partition_point(|c| c.0.end < part.end);
        let end = match self.changed.get(n) {
            Some((here, there)) if here.start < part.end => there.end,
            _ => after(n, part.end),
        };
        start..end
    }
}

/// With one space for every run of white space, and none at the ends.
pub(crate) fn one_space(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_seen_as_it_is(text: &str) -> bool {
    !text.contains('\0')
        && (text.is_ascii()
            || text.chars().all(is_of_a_common_script)
            || !text.contains(['\u{fffe}', '\u{ffff}'])
                && is_nfc_quick(text.chars()) == IsNormalized::Yes)
}

// Whether nothing before the letter can change it.
fn stands_alone(c: char) -> bool {
    c != '\0'
        && (is_of_a_common_script(c)
            || canonical_combining_class(c) == 0 && is_nfc_quick(once(c)) == IsNormalized::Yes)
}

// Some that stand alone, for speed: in a Russian text it takes many times as long to
// look up every letter, and a pattern then gets through fewer clips in its time.
fn is_of_a_common_script(c: char) -> bool {
    matches!(
        c,
        '\u{1}'..='\u{2ff}' // Latin
            | '\u{38e}'..='\u{482}' // Greek, Cyrillic
            | '\u{48a}'..='\u{52f}'
            | '\u{5d0}'..='\u{5ea}' // Hebrew
            | '\u{60c}' // Arabic
            | '\u{61b}'..='\u{64a}'
            | '\u{671}'..='\u{6d3}'
            | '\u{2010}'..='\u{2027}' // dashes, quotes
            | '\u{3001}'..='\u{3029}' // Japanese and Chinese
            | '\u{3041}'..='\u{3096}'
            | '\u{309b}'..='\u{30ff}'
            | '\u{4e00}'..='\u{9fff}'
            | '\u{ac00}'..='\u{d7a3}' // Korean
            | '\u{ff01}'..='\u{ffef}'
    )
}

// SQLite reads the last two signs as the one before them.
fn known(c: char) -> char {
    match c {
        '\u{fffe}' | '\u{ffff}' => '\u{fffd}',
        c => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_have_one_form_and_no_nul_is_seen() {
        for (text, seen) in [
            ("", ""),
            ("plain, größe", "plain, größe"),
            ("cafe\u{301}!", "café!"),
            ("a\0b\0", "ab"),
            ("\0\0", ""),
            ("e\0\u{301}", "é"),
            ("x\u{301}\u{323}", "x\u{323}\u{301}"),
            ("\u{301}a", "\u{301}a"),
            ("\u{212b}\u{1112}\u{1161}\u{11ab}", "Å한"),
            ("a\u{ffff}b", "a\u{fffd}b"),
        ] {
            assert_eq!(Seen::new(text).text, seen, "{text:?}");
            assert_eq!(Seen::new(seen).text, seen, "{seen:?}");
        }
    }

    #[test]
    fn letters_of_common_scripts_stand_alone() {
        for c in ('\u{1}'..=char::MAX).filter(|c| is_of_a_common_script(*c)) {
            assert_eq!(canonical_combining_class(c), 0, "{c:?}");
            assert_eq!(is_nfc_quick(once(c)), IsNormalized::Yes, "{c:?}");
        }
    }

    #[test]
    fn every_part_has_its_place_in_the_text() {
        let place = |text: &str, part| Seen::new(text).place(&part);
        assert_eq!(place("größe", 1..4), 1..4);
        // "ré" and "sumé" of résumé
        assert_eq!(place("re\u{301}sume\u{301}!", 0..3), 0..4);
        assert_eq!(place("re\u{301}sume\u{301}!", 3..8), 4..10);
        assert_eq!(place("re\u{301}sume\u{301}!", 8..9), 10..11);
        // A NUL between two parts belongs to neither.
        assert_eq!(place("\0ab\0cd", 0..2), 1..3);
        assert_eq!(place("\0ab\0cd", 2..4), 4..6);
        assert_eq!(place("\0ab\0cd", 1..3), 2..5);
        // Half of what changed together stands for all of it.
        assert_eq!(place("ax\u{301}\u{323}b", 2..4), 2..6);
        assert_eq!(place("ax\u{301}\u{323}b", 4..7), 2..7);
    }
}
