use std::fmt;
use std::time::{Duration, Instant};

use super::lines::segments;
use crate::bounded::{Clock, Exceeded, Pattern};

const MAX_PARTS: usize = 1_000;
const MAX_PATTERN: usize = 1_000;
const TIME_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SplitError {
    TooManyParts { limit: usize },
    PatternTooLong { limit: usize },
    BadPattern { reason: String },
    OnlyEmptyMatches,
    TooSlow,
}

impl fmt::Display for SplitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyParts { limit } => write!(f, "this would make more than {limit} parts"),
            Self::PatternTooLong { limit } => {
                write!(f, "the pattern is longer than {limit} bytes")
            }
            Self::BadPattern { reason } => write!(f, "the pattern cannot be used: {reason}"),
            Self::OnlyEmptyMatches => write!(
                f,
                "the pattern matches no characters, so there is nothing to cut out"
            ),
            Self::TooSlow => write!(f, "splitting took too long and was stopped"),
        }
    }
}

impl std::error::Error for SplitError {}

/// Lines without text are left out, and the others keep their own spaces.
pub fn split_lines(text: &str) -> Result<Vec<&str>, SplitError> {
    let mut parts = Vec::new();
    for (line, _) in segments(text) {
        add_part(&mut parts, line)?;
    }
    Ok(parts)
}

/// Cuts out every match. Parts without text are left out, and an empty match cuts nothing.
pub fn split_pattern<'t>(text: &'t str, pattern: &str) -> Result<Vec<&'t str>, SplitError> {
    let mut clock = Clock::until(Instant::now() + TIME_LIMIT);
    if pattern.len() > MAX_PATTERN {
        return Err(SplitError::PatternTooLong { limit: MAX_PATTERN });
    }
    let compiled = Pattern::new(pattern).map_err(|reason| SplitError::BadPattern { reason })?;
    // A `\n` in the pattern also means the line break of Windows, so the search runs on a
    // text without the `\r`, unless the pattern asks for it.
    let unix = (text.contains("\r\n") && !names_carriage_return(pattern))
        .then(|| text.replace("\r\n", "\n"));
    let (mut found_at, mut original_at) = (0, 0);
    // Offsets have to come in rising order.
    let mut original = |found: usize| {
        if unix.is_none() {
            return found;
        }
        while found_at < found {
            let is_break = text.as_bytes()[original_at..].starts_with(b"\r\n");
            original_at += if is_break { 2 } else { 1 };
            found_at += 1;
        }
        original_at
    };
    let mut parts = Vec::new();
    let mut part_start = 0;
    let mut empty_match = false;
    let mut added = Ok(());
    let searched = unix.as_deref().unwrap_or(text);
    compiled
        .each_match(searched, &mut clock, |start, end| {
            if start == end {
                empty_match = true;
                return true;
            }
            added = add_part(&mut parts, &text[part_start..original(start)]);
            part_start = original(end);
            added.is_ok()
        })
        .map_err(|Exceeded| SplitError::TooSlow)?;
    added?;
    if empty_match && part_start == 0 {
        return Err(SplitError::OnlyEmptyMatches);
    }
    add_part(&mut parts, &text[part_start..])?;
    Ok(parts)
}

// As itself, as `\r` or by its number, such as `\x0D` or `\u{D}`.
fn names_carriage_return(pattern: &str) -> bool {
    let is_return = |escape: &str| {
        let digits = match escape.get(..1) {
            Some("r") => return true,
            Some("x") => 2,
            Some("u") => 4,
            Some("U") => 8,
            _ => return false,
        };
        let number = match escape[1..].strip_prefix('{') {
            Some(braced) => braced.split('}').next(),
            None => escape.get(1..=digits),
        };
        number.is_some_and(|n| u32::from_str_radix(n, 16) == Ok(0x0d))
    };
    pattern.contains('\r') || pattern.split('\\').skip(1).any(is_return)
}

fn add_part<'t>(parts: &mut Vec<&'t str>, part: &'t str) -> Result<(), SplitError> {
    if part.trim().is_empty() {
        return Ok(());
    }
    if parts.len() == MAX_PARTS {
        return Err(SplitError::TooManyParts { limit: MAX_PARTS });
    }
    parts.push(part);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAMILY: &str = "👨\u{200d}👩\u{200d}👧";

    #[test]
    fn every_line_with_text_is_a_part() {
        assert_eq!(
            split_lines("one\r\n\r\n  zwei é \n \t\nשלום\nпривет\n").unwrap(),
            ["one", "  zwei é ", "שלום", "привет"]
        );
        assert_eq!(split_lines(FAMILY).unwrap(), [FAMILY]);
        assert!(split_lines(" \n\r\n").unwrap().is_empty());
        assert!(split_lines("").unwrap().is_empty());
    }

    #[test]
    fn a_pattern_cuts_where_it_matches() {
        assert_eq!(
            split_pattern("a, b;c", r"[,;]\s*").unwrap(),
            ["a", "b", "c"]
        );
        assert_eq!(
            split_pattern("one\ntwo\n\nthree\n\n\n", r"\n{2,}").unwrap(),
            ["one\ntwo", "three"]
        );
        assert_eq!(split_pattern("no match", "x").unwrap(), ["no match"]);
        assert!(split_pattern("aaa", "a").unwrap().is_empty());
        assert!(split_pattern("", "a").unwrap().is_empty());
    }

    #[test]
    fn an_empty_match_does_not_cut() {
        let text = format!("e\u{301}x{FAMILY}, שלום");
        assert_eq!(
            split_pattern(&text, r",?\s*").unwrap(),
            [format!("e\u{301}x{FAMILY}").as_str(), "שלום"]
        );
    }

    #[test]
    fn a_pattern_without_any_text_to_cut_is_an_error() {
        for pattern in ["", r"\b", "(?m)^", "x*"] {
            assert_eq!(
                split_pattern("one two", pattern).unwrap_err(),
                SplitError::OnlyEmptyMatches,
                "{pattern:?}"
            );
        }
    }

    #[test]
    fn a_line_break_in_a_pattern_also_means_a_windows_one() {
        let text = "é\r\nb;\r\n\r\nc\r\r\nd\r\n";
        for (pattern, parts) in [
            (r"\n\n", &["é\r\nb;", "c\r\r\nd\r\n"][..]),
            (r"\n", &["é", "b;", "c\r", "d"]),
            (r"\r\n", &["é", "b;", "c\r", "d"]),
            (r"(?m);$", &["é\r\nb", "\r\n\r\nc\r\r\nd\r\n"]),
            (r"\x0D\x0A", &["é", "b;", "c\r", "d"]),
            (r"\x{d}\n", &["é", "b;", "c\r", "d"]),
            (r"\u000D\u{0A}", &["é", "b;", "c\r", "d"]),
            (r"\xD0|b;\n\n", &["é\r\n", "c\r\r\nd\r\n"]),
            ("x", &[text]),
        ] {
            assert_eq!(split_pattern(text, pattern).unwrap(), parts, "{pattern}");
        }
    }

    #[test]
    fn too_many_parts_is_an_error() {
        let full = "x\n".repeat(MAX_PARTS);
        assert_eq!(split_lines(&full).unwrap().len(), MAX_PARTS);
        assert_eq!(split_pattern(&full, "\n").unwrap().len(), MAX_PARTS);

        let over = "x\n".repeat(MAX_PARTS + 1);
        let error = SplitError::TooManyParts { limit: MAX_PARTS };
        assert_eq!(split_lines(&over).unwrap_err(), error);
        assert_eq!(split_pattern(&over, "\n").unwrap_err(), error);
        assert!(error.to_string().contains("1000"));
    }

    #[test]
    fn a_bad_pattern_says_why() {
        let error = split_pattern("text", "(open").unwrap_err();
        assert!(matches!(&error, SplitError::BadPattern { .. }), "{error:?}");
        assert!(error.to_string().contains("unclosed group"), "{error}");

        let long = "a".repeat(MAX_PATTERN + 1);
        assert_eq!(
            split_pattern("text", &long).unwrap_err(),
            SplitError::PatternTooLong { limit: MAX_PATTERN }
        );
        let error = split_pattern("text", r"(\w+\s*){1000}{1000}").unwrap_err();
        assert!(matches!(&error, SplitError::BadPattern { .. }), "{error:?}");
    }

    #[test]
    fn a_long_text_can_be_split_by_letters_and_digits() {
        let text = format!("one@é, Chapter 12, end{}", " ".repeat(512 * 1024));
        assert_eq!(split_pattern(&text, r"(?i)chapter \d+").unwrap().len(), 2);
        assert_eq!(split_pattern(&text, r"\w+@\w+").unwrap().len(), 1);
    }

    // The first is one endless search, the second one long search for every letter.
    #[test]
    fn a_slow_pattern_is_stopped() {
        let text = "A".repeat(256 * 1024);
        for pattern in ["A[AB]{900}[CD]", "(?s)A.*[^A]|A"] {
            let start = Instant::now();
            assert_eq!(
                split_pattern(&text, pattern).unwrap_err(),
                SplitError::TooSlow
            );
            assert!(start.elapsed() < 5 * TIME_LIMIT, "{pattern}");
        }
    }
}
