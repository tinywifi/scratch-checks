mod case;
mod colour;
mod encode;
mod json;
mod lines;
mod paths;
mod split;
mod stamp;

use std::fmt;

use case::{
    camel_line, invert_case, join_words, keep_letters, sentence_case, slug_line, title_case,
    to_ascii,
};
pub use colour::hex_colour;
use encode::{base64_decode, base64_encode, url_decode, url_encode};
use json::reformat_json;
use lines::{
    collapse_spaces, join_lines, join_non_empty, join_wrapped, per_line, sort_lines, unique_lines,
};
use paths::{convert_paths, to_posix, to_windows};
pub use split::{SplitError, split_lines, split_pattern};
pub use stamp::{guid, timestamp};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transform {
    Upper,
    Lower,
    Title,
    Sentence,
    Camel,
    Snake,
    Kebab,
    Invert,
    Trim,
    TrimLines,
    CollapseSpaces,
    JoinLines,
    JoinWrapped,
    OneBreakBetween,
    TwoBreaksBetween,
    Slug,
    Ascii,
    ForwardSlashes,
    BackSlashes,
    PosixPath,
    WindowsPath,
    PrettyJson,
    MinifyJson,
    SortLines,
    UniqueLines,
    Base64Encode,
    Base64Decode,
    UrlEncode,
    UrlDecode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransformError {
    InvalidJson { line: usize, column: usize },
    InvalidBase64 { line: usize, column: usize },
    InvalidPercent { line: usize, column: usize },
    NotText,
    JsonTooDeep { limit: usize },
    TooLarge { limit: usize },
    UnclearPath { line: usize, column: usize },
    NoAscii { line: usize },
}

impl fmt::Display for TransformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidJson { line, column } => {
                write!(f, "not valid JSON (line {line}, column {column})")
            }
            Self::InvalidBase64 { line, column } => {
                write!(f, "not valid base64 (line {line}, column {column})")
            }
            Self::InvalidPercent { line, column } => {
                write!(
                    f,
                    "a % is not followed by two hex digits (line {line}, column {column})"
                )
            }
            Self::NoAscii { line } => write!(
                f,
                "line {line} has no letters that plain ASCII can write, so nothing was changed"
            ),
            Self::NotText => write!(f, "the decoded data is not text"),
            Self::JsonTooDeep { limit } => {
                write!(f, "this JSON is nested more than {limit} levels deep")
            }
            Self::TooLarge { limit } => {
                write!(f, "the result would be larger than {} MB", limit >> 20)
            }
            Self::UnclearPath { line, column } => write!(
                f,
                "it is unclear how to read this path (line {line}, column {column})"
            ),
        }
    }
}

impl std::error::Error for TransformError {}

impl Transform {
    pub const ALL: &[Transform] = &[
        Transform::Upper,
        Transform::Lower,
        Transform::Title,
        Transform::Sentence,
        Transform::Camel,
        Transform::Snake,
        Transform::Kebab,
        Transform::Invert,
        Transform::Trim,
        Transform::TrimLines,
        Transform::CollapseSpaces,
        Transform::JoinLines,
        Transform::JoinWrapped,
        Transform::OneBreakBetween,
        Transform::TwoBreaksBetween,
        Transform::Slug,
        Transform::Ascii,
        Transform::ForwardSlashes,
        Transform::BackSlashes,
        Transform::PosixPath,
        Transform::WindowsPath,
        Transform::PrettyJson,
        Transform::MinifyJson,
        Transform::SortLines,
        Transform::UniqueLines,
        Transform::Base64Encode,
        Transform::Base64Decode,
        Transform::UrlEncode,
        Transform::UrlDecode,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Transform::Upper => "upper",
            Transform::Lower => "lower",
            Transform::Title => "title",
            Transform::Sentence => "sentence",
            Transform::Camel => "camel",
            Transform::Snake => "snake",
            Transform::Kebab => "kebab",
            Transform::Invert => "invert",
            Transform::Trim => "trim",
            Transform::TrimLines => "trim-lines",
            Transform::CollapseSpaces => "collapse-spaces",
            Transform::JoinLines => "join-lines",
            Transform::JoinWrapped => "join-wrapped",
            Transform::OneBreakBetween => "one-break",
            Transform::TwoBreaksBetween => "two-breaks",
            Transform::Slug => "slug",
            Transform::Ascii => "ascii",
            Transform::ForwardSlashes => "forward-slashes",
            Transform::BackSlashes => "back-slashes",
            Transform::PosixPath => "posix-path",
            Transform::WindowsPath => "windows-path",
            Transform::PrettyJson => "pretty-json",
            Transform::MinifyJson => "minify-json",
            Transform::SortLines => "sort-lines",
            Transform::UniqueLines => "unique-lines",
            Transform::Base64Encode => "base64-encode",
            Transform::Base64Decode => "base64-decode",
            Transform::UrlEncode => "url-encode",
            Transform::UrlDecode => "url-decode",
        }
    }

    pub fn apply(self, input: &str) -> Result<String, TransformError> {
        Ok(match self {
            Transform::Upper => input.to_uppercase(),
            Transform::Lower => input.to_lowercase(),
            Transform::Title => title_case(input),
            Transform::Sentence => sentence_case(input),
            Transform::Camel => per_line(input, camel_line),
            Transform::Snake => per_line(input, |line| join_words(line, '_')),
            Transform::Kebab => per_line(input, |line| join_words(line, '-')),
            Transform::Invert => invert_case(input),
            Transform::Trim => input.trim().to_string(),
            Transform::TrimLines => per_line(input, |line| line.trim().to_string()),
            Transform::CollapseSpaces => collapse_spaces(input),
            Transform::JoinLines => join_lines(input),
            Transform::JoinWrapped => join_wrapped(input),
            Transform::OneBreakBetween => join_non_empty(input, 1),
            Transform::TwoBreaksBetween => join_non_empty(input, 2),
            Transform::Slug => per_line(input, slug_line),
            Transform::Ascii => {
                keep_letters(input)?;
                to_ascii(input)
            }
            Transform::ForwardSlashes => input.replace('\\', "/"),
            Transform::BackSlashes => input.replace('/', "\\"),
            Transform::PosixPath => convert_paths(input, to_posix)?,
            Transform::WindowsPath => convert_paths(input, to_windows)?,
            Transform::PrettyJson => reformat_json(input, true)?,
            Transform::MinifyJson => reformat_json(input, false)?,
            Transform::SortLines => sort_lines(input),
            Transform::UniqueLines => unique_lines(input),
            Transform::Base64Encode => base64_encode(input),
            Transform::Base64Decode => base64_decode(input)?,
            Transform::UrlEncode => url_encode(input),
            Transform::UrlDecode => url_decode(input)?,
        })
    }
}

// Line and column of a byte offset, both counted from 1.
fn position_of(text: &str, offset: usize) -> (usize, usize) {
    let before = text.get(..offset).unwrap_or(text);
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().map_or(0, |s| s.chars().count()) + 1;
    (line, column)
}

/// The tool at `step`, counted from 0, could not be used on what the steps before it made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainError {
    pub step: usize,
    pub tool: Transform,
    pub error: TransformError,
}

impl fmt::Display for ChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "step {} ({})", self.step + 1, self.tool.id())?;
        if self.step > 0 {
            write!(f, " on the result of step {}", self.step)?;
        }
        write!(f, ": {}", self.error)
    }
}

impl std::error::Error for ChainError {}

/// Runs each tool on the result of the one before it.
pub fn chain(input: &str, tools: &[Transform]) -> Result<String, ChainError> {
    let mut text = input.to_string();
    for (step, &tool) in tools.iter().enumerate() {
        text = tool
            .apply(&text)
            .map_err(|error| ChainError { step, tool, error })?;
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    pub(super) fn run(t: Transform, input: &str) -> String {
        t.apply(input).expect("transform should succeed")
    }

    #[test]
    fn slashes_flip() {
        assert_eq!(run(Transform::ForwardSlashes, "C:\\a\\b/c"), "C:/a/b/c");
        assert_eq!(run(Transform::BackSlashes, "a/b\\c"), "a\\b\\c");
    }

    #[test]
    fn a_chain_runs_its_tools_in_order() {
        use Transform::*;
        assert_eq!(
            chain(" b\na \nb", &[TrimLines, UniqueLines, SortLines]).unwrap(),
            "a\nb"
        );
        assert_eq!(chain("é", &[UrlEncode, Lower]).unwrap(), "%c3%a9");
        assert_eq!(chain("é", &[Lower, UrlEncode]).unwrap(), "%C3%A9");
        assert_eq!(chain("as it was", &[]).unwrap(), "as it was");
    }

    #[test]
    fn a_chain_names_the_tool_that_failed() {
        use Transform::*;
        let error = chain("eyJhIjo=", &[Trim, Base64Decode, PrettyJson, Upper]).unwrap_err();
        assert_eq!(
            error,
            ChainError {
                step: 2,
                tool: PrettyJson,
                error: TransformError::InvalidJson { line: 1, column: 6 },
            }
        );
        assert_eq!(
            error.to_string(),
            "step 3 (pretty-json) on the result of step 2: not valid JSON (line 1, column 6)"
        );
        assert_eq!(
            chain("{", &[PrettyJson]).unwrap_err().to_string(),
            "step 1 (pretty-json): not valid JSON (line 1, column 2)"
        );
    }

    // A release build takes 16 MiB, and --nocapture shows the slowest text for each tool.
    #[test]
    fn large_inputs_finish_quickly() {
        let size = if cfg!(debug_assertions) {
            1 << 17
        } else {
            1 << 24
        };
        let fill = |unit: &str| unit.repeat(size / unit.len());
        let numbered: String = (0..size / 16)
            .map(|i| format!("Line {:010}\n", i * 7_919 % 1_000_003))
            .collect();
        let texts = [
            ("lines", numbered),
            ("breaks", fill("\n")),
            ("spaces", fill(" ")),
            ("letters", fill("a")),
            ("marks", fill("\u{301}\u{316}")),
            ("words", fill("Crème Brûlée שלום Привет 👩\u{200d}👧 ")),
            ("json", format!("[{}0]", fill("{\"k\": [1.0, \"é\"]},"))),
            ("codes", fill("%D7%A9")),
            ("paths", fill("\"file:///C:/a%20b/c\"\r\n")),
        ];
        for &tool in Transform::ALL {
            let (time, name) = texts
                .iter()
                .map(|(name, text)| {
                    let start = Instant::now();
                    let _ = tool.apply(text);
                    (start.elapsed(), name)
                })
                .max()
                .expect("there are texts");
            println!("{:<16} {time:>8.2?} on {name}", tool.id());
            assert!(time < Duration::from_secs(20), "{} on {name}", tool.id());
        }
    }

    #[test]
    fn never_panics_on_odd_input() {
        let inputs = [
            "",
            "ß",
            "İ",
            "ΑΣ ΑΣ.",
            "e\u{301}e\u{301}\u{301} A\u{300}",
            "👨\u{200d}👩\u{200d}👧 family",
            "a\r\nb\r\n",
            "\r",
            "\n\n\n",
            "\u{feff}\u{0}\u{7f}",
            "\"",
            "{",
        ];
        for t in Transform::ALL {
            for input in inputs {
                let _ = t.apply(input);
            }
        }
    }

    // Hotkeys and settings store these, so a released id may never change.
    #[test]
    fn ids_never_change() {
        let ids: Vec<_> = Transform::ALL.iter().map(|t| t.id()).collect();
        assert_eq!(
            ids,
            [
                "upper",
                "lower",
                "title",
                "sentence",
                "camel",
                "snake",
                "kebab",
                "invert",
                "trim",
                "trim-lines",
                "collapse-spaces",
                "join-lines",
                "join-wrapped",
                "one-break",
                "two-breaks",
                "slug",
                "ascii",
                "forward-slashes",
                "back-slashes",
                "posix-path",
                "windows-path",
                "pretty-json",
                "minify-json",
                "sort-lines",
                "unique-lines",
                "base64-encode",
                "base64-decode",
                "url-encode",
                "url-decode",
            ]
        );
    }

    #[test]
    fn ids_are_unique() {
        let ids: HashSet<_> = Transform::ALL.iter().map(|t| t.id()).collect();
        assert_eq!(ids.len(), Transform::ALL.len());
        let guids: HashSet<_> = (0..1000).map(|_| guid()).collect();
        assert_eq!(guids.len(), 1000);
    }
}
