//! Placeholders that are filled in when a clip is pasted. docs/templates.md says how
//! they are written.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;

use unicode_segmentation::UnicodeSegmentation;

use crate::transform::timestamp;

/// In bytes. More than this is a template gone wrong rather than something to paste.
pub const MAX_FILLED: usize = 16 * 1024 * 1024;

/// Placeholders and the text between them.
#[derive(Debug)]
pub struct Template<'a> {
    /// What the person has to be asked for, each name once, in order of appearance.
    pub asks: Vec<&'a str>,
    parts: Vec<Part<'a>>,
}

#[derive(Debug, Clone, Copy)]
enum Part<'a> {
    Text(&'a str),
    Time { format: &'a str },
    Clipboard,
    Ask { name: &'a str, written: &'a str },
    Cursor,
}

#[derive(Debug, Clone, Copy)]
pub struct Values<'a> {
    /// Unix time in milliseconds.
    pub now: i64,
    /// Minutes east of UTC.
    pub offset_minutes: i32,
    pub clipboard: &'a str,
    /// In the order of `Template::asks`. A placeholder without an answer stays.
    pub answers: &'a [String],
}

#[derive(Debug, PartialEq, Eq)]
pub struct Filled {
    pub text: String,
    /// How far the cursor has to move back from the end, in characters as a person
    /// sees them, which is what one press of the left arrow key skips.
    pub back: usize,
}

/// The filled template would be larger than `MAX_FILLED`, so there is nothing to paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooLarge;

impl fmt::Display for TooLarge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the filled template is larger than {} MiB",
            MAX_FILLED / (1024 * 1024)
        )
    }
}

impl std::error::Error for TooLarge {}

pub fn parse(text: &str) -> Template<'_> {
    let mut asks = Vec::new();
    let mut asked = HashSet::new();
    let mut parts = Vec::new();
    let mut done = 0;
    let mut from = 0;
    while let Some(found) = text[from..].find("{=") {
        let open = from + found;
        let marks = text[open + 1..].bytes().take_while(|&b| b == b'=').count();
        let body = open + 1 + marks;
        from = body;
        let Some(length) = text[body..].find(['{', '}', '\r', '\n']) else {
            break;
        };
        let end = body + length;
        if !text[end..].starts_with('}') {
            continue;
        }
        let Some(part) = placeholder(&text[body..end], &text[open..=end]) else {
            continue;
        };
        from = end + 1;
        if marks > 1 {
            // Not to be filled in: only one of the marks is left out.
            parts.push(Part::Text(&text[done..=open]));
            done = open + 2;
            continue;
        }
        if let Part::Ask { name, .. } = part
            && asked.insert(name)
        {
            asks.push(name);
        }
        parts.extend([Part::Text(&text[done..open]), part]);
        done = from;
    }
    parts.push(Part::Text(&text[done..]));
    Template { asks, parts }
}

fn placeholder<'a>(body: &'a str, written: &'a str) -> Option<Part<'a>> {
    let (kind, detail) = match body.split_once(':') {
        Some((kind, detail)) if !detail.trim().is_empty() => (kind, Some(detail)),
        Some(_) => return None,
        None => (body, None),
    };
    Some(match (kind, detail) {
        ("date", None) => Part::Time {
            format: "YYYY-MM-DD",
        },
        ("time", None) => Part::Time { format: "HH:mm" },
        ("datetime", None) => Part::Time {
            format: "YYYY-MM-DD HH:mm",
        },
        ("date" | "time" | "datetime", Some(format)) => Part::Time { format },
        ("ask", Some(name)) => Part::Ask {
            name: name.trim(),
            written,
        },
        ("clipboard", None) => Part::Clipboard,
        ("cursor", None) => Part::Cursor,
        _ => return None,
    })
}

impl Template<'_> {
    /// Whether `Values::clipboard` is put in somewhere.
    pub fn takes_clipboard(&self) -> bool {
        self.parts
            .iter()
            .any(|part| matches!(part, Part::Clipboard))
    }

    /// Callers must not paste anything after an error.
    pub fn fill(&self, values: &Values) -> Result<Filled, TooLarge> {
        let answers: HashMap<_, _> = self.asks.iter().zip(values.answers).collect();
        let mut text = String::new();
        let mut cursor = None;
        for part in &self.parts {
            let piece: Cow<str> = match part {
                Part::Text(between) => (*between).into(),
                Part::Time { format } => format_time(format, values).into(),
                Part::Clipboard => values.clipboard.into(),
                Part::Ask { name, written } => {
                    answers.get(name).map_or(*written, |a| a.as_str()).into()
                }
                Part::Cursor => {
                    cursor.get_or_insert(text.len());
                    continue;
                }
            };
            if piece.len() > MAX_FILLED - text.len() {
                return Err(TooLarge);
            }
            text.push_str(&piece);
        }
        let back = cursor.map_or(0, |at| text[at..].graphemes(true).count());
        Ok(Filled { text, back })
    }
}

fn format_time(format: &str, values: &Values) -> String {
    // "YYYY-MM-DD HH:mm", and the year can be longer or negative.
    let stamp = timestamp(values.now, values.offset_minutes);
    let (date, clock) = stamp.split_once(' ').unwrap_or_default();
    let mut date = date.rsplitn(3, '-');
    let [day, month, year] = [(); 3].map(|()| date.next().unwrap_or_default());
    let (hour, minute) = clock.split_once(':').unwrap_or_default();
    let second = format!("{:02}", values.now.div_euclid(1000).rem_euclid(60));
    let units = [
        ("YYYY", year),
        ("YY", &year[year.len().saturating_sub(2)..]),
        ("MM", month),
        ("DD", day),
        ("HH", hour),
        ("mm", minute),
        ("ss", &second),
    ];
    let mut out = String::new();
    let mut rest = format;
    while let Some(c) = rest.chars().next() {
        let found = units.iter().find(|(unit, _)| rest.starts_with(unit));
        let length = found.map_or(c.len_utf8(), |(unit, _)| unit.len());
        out.push_str(found.map_or(&rest[..length], |(_, value)| value));
        rest = &rest[length..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // 2026-12-25 20:04:05.678 UTC, which is the next day in Bangkok.
    const NOW: Values = Values {
        now: 1_798_229_045_678,
        offset_minutes: 420,
        clipboard: "copied",
        answers: &[],
    };

    fn fill(text: &str) -> Filled {
        parse(text).fill(&NOW).unwrap()
    }

    fn filled(text: &str) -> String {
        fill(text).text
    }

    #[test]
    fn dates_use_the_time_and_offset_given() {
        assert_eq!(filled("{=date}"), "2026-12-26");
        assert_eq!(filled("at {=time}."), "at 03:04.");
        assert_eq!(filled("{=datetime}"), "2026-12-26 03:04");
        let early = Values {
            now: -1,
            offset_minutes: -60,
            ..NOW
        };
        let text = parse("{=datetime:YYYY-MM-DD HH:mm:ss YY}")
            .fill(&early)
            .unwrap()
            .text;
        assert_eq!(text, "1969-12-31 22:59:59 69");
    }

    #[test]
    fn a_format_can_be_given() {
        assert_eq!(filled("{=date:DD.MM.YYYY}"), "26.12.2026");
        assert_eq!(filled("{=time:HHhmm:ss}"), "03h04:05");
        assert_eq!(filled("{=datetime:YYYYMMDDTHHmmss}"), "20261226T030405");
        assert_eq!(filled("{=date:YYYY年MM月DD日}"), "2026年12月26日");
    }

    #[test]
    fn clipboard_is_inserted() {
        assert_eq!(filled("<{=clipboard}{=clipboard}>"), "<copiedcopied>");
    }

    #[test]
    fn a_name_is_asked_for_once() {
        let template = parse("{=ask:To} {=ask:From day} {=ask: To } {==ask:Not this}");
        assert_eq!(template.asks, ["To", "From day"]);
        let answers = ["Ann".to_owned(), "Monday".to_owned()];
        let values = Values {
            answers: &answers,
            ..NOW
        };
        assert_eq!(
            template.fill(&values).unwrap().text,
            "Ann Monday Ann {=ask:Not this}"
        );
        let values = Values {
            answers: &answers[..1],
            ..NOW
        };
        assert_eq!(
            template.fill(&values).unwrap().text,
            "Ann {=ask:From day} Ann {=ask:Not this}"
        );
    }

    #[test]
    fn inserted_values_are_never_expanded() {
        let answers = ["{=".to_owned(), "{=cursor}{=date}{==date}".to_owned()];
        let values = Values {
            clipboard: "{=date}{=cursor}",
            answers: &answers,
            ..NOW
        };
        let done = parse("{=clipboard}{=ask:a}date} {=ask:b}")
            .fill(&values)
            .unwrap();
        let expected = "{=date}{=cursor}{=date} {=cursor}{=date}{==date}";
        assert_eq!(
            done,
            Filled {
                text: expected.into(),
                back: 0
            }
        );
    }

    #[test]
    fn everything_else_stays_as_it_is() {
        for text in [
            "",
            "{=",
            "{=}",
            "{==}",
            "{=date",
            "{=date:}",
            "{=date\n}",
            "{= date}",
            "{=Date}",
            "{=today}",
            "{=ask}",
            "{=ask: }",
            "{=cursor:3}",
            "{=clipboard:text}",
            "{date} {{date}} ${date} %date% [[date]] <date>",
            "{{=it.name}} {{= time }}",
            "{==marked==} {=marked=} {==date==}",
            "`<br>`{=html}",
            "{=SUM(A1:A3)} {=TODAY()}",
            "ดู {=วันที่} 🙂 {==é}",
        ] {
            let done = fill(text);
            assert_eq!(
                done,
                Filled {
                    text: text.into(),
                    back: 0
                }
            );
            assert!(parse(text).asks.is_empty());
        }
        assert_eq!(filled("{={=date}}"), "{=2026-12-26}");
        assert_eq!(filled("{=ask:{=time}"), "{=ask:03:04");
    }

    #[test]
    fn one_more_mark_writes_a_placeholder_out() {
        assert_eq!(filled("{==date} {=date}"), "{=date} 2026-12-26");
        assert_eq!(filled("a{===cursor}b"), "a{==cursor}b");
        assert_eq!(filled("{==date:DD}{==clipboard}"), "{=date:DD}{=clipboard}");
    }

    #[test]
    fn the_cursor_moves_back_by_visible_characters() {
        for (after, back) in [
            ("", 0),
            ("</b>", 4),
            ("\r\n\n", 2),
            ("e\u{301}é", 2),
            ("👩‍👩‍👧🇹🇭", 2),
            ("{=clipboard}{=date}", 16),
        ] {
            let done = fill(&format!("<b>ก่{{=cursor}}{after}"));
            assert_eq!(done.back, back, "{after:?}");
            assert_eq!(done.text, format!("<b>ก่{}", filled(after)));
        }
    }

    #[test]
    fn only_the_first_cursor_counts() {
        let expected = Filled {
            text: "abc".into(),
            back: 2,
        };
        assert_eq!(fill("a{=cursor}b{=cursor}c"), expected);
    }

    #[test]
    fn a_filled_template_has_a_largest_size() {
        let clipboard = "c".repeat(MAX_FILLED / 2);
        let values = Values {
            clipboard: &clipboard,
            ..NOW
        };
        let size = |text: &str| parse(text).fill(&values).map(|f| f.text.len());
        assert_eq!(size("{=clipboard}{=cursor}{=clipboard}"), Ok(MAX_FILLED));
        assert_eq!(size("{=clipboard}{=clipboard}."), Err(TooLarge));
        assert_eq!(size(&"{=clipboard}".repeat(100)), Err(TooLarge));
    }

    #[test]
    fn a_long_text_of_open_marks_is_quick() {
        let text = "{=ask:".repeat(200_000);
        assert_eq!(filled(&text), text);
    }
}
