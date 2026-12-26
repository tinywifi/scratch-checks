use std::cmp::Ordering;
use std::collections::HashSet;

const BREAKS: [char; 3] = ['\n', '\r', '\u{2028}'];

/// Each line with the break that ends it, which only the last one can lack.
pub(super) fn segments(input: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut rest = input;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let (line, after) = rest.split_at(rest.find(BREAKS).unwrap_or(rest.len()));
        let length = if after.starts_with("\r\n") {
            2
        } else {
            after.chars().next().map_or(0, char::len_utf8)
        };
        let (ending, after) = after.split_at(length);
        rest = after;
        Some((line, ending))
    })
}

// A lone return or line separator inside a text with ordinary breaks must not take their place.
fn line_ending(input: &str) -> &str {
    let mut endings = segments(input).map(|(_, ending)| ending).peekable();
    let first = endings.peek().copied().filter(|ending| !ending.is_empty());
    endings
        .find(|ending| ending.ends_with('\n'))
        .or(first)
        .unwrap_or("\n")
}

// Unlike `segments`, this also gives the empty line after a last break.
fn lines_of(input: &str) -> impl Iterator<Item = &str> {
    let open = input.is_empty() || input.ends_with(BREAKS);
    segments(input)
        .map(|(line, _)| line)
        .chain(open.then_some(""))
}

// Each line keeps the break it came with, so a file with mixed endings stays mixed.
pub(super) fn per_line(input: &str, f: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(input.len());
    for (line, ending) in segments(input) {
        out.push_str(&f(line));
        out.push_str(ending);
    }
    out
}

fn is_space(c: char) -> bool {
    c.is_whitespace()
        && !matches!(
            c,
            '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
}

// The indent of a line stays, and so does a space that stands alone, because a no-break
// space is often there on purpose.
pub(super) fn collapse_spaces(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_indent = true;
    while let Some(c) = chars.next() {
        in_indent = if is_space(c) {
            in_indent
        } else {
            c.is_whitespace()
        };
        if in_indent {
            out.push(c);
            continue;
        }
        let mut several = false;
        while is_space(c) && chars.next_if(|&next| is_space(next)).is_some() {
            several = true;
        }
        out.push(if several || c == '\t' { ' ' } else { c });
    }
    out
}

fn starts_list_item(line: &str) -> bool {
    let Some((marker, _)) = line.trim_start().split_once(char::is_whitespace) else {
        return false;
    };
    if matches!(marker, "-" | "*" | "+" | "•" | "◦" | "▪" | "‣" | "·" | "–") {
        return true;
    }
    let mut label = marker.chars();
    let end = label.next_back();
    let label = label.as_str();
    // Four digits are more likely a year at the start of a wrapped line.
    let number = (1..=3).contains(&label.len()) && label.bytes().all(|b| b.is_ascii_digit());
    let letter = label.chars().count() == 1 && label.chars().all(char::is_alphabetic);
    match end {
        Some('.') => number,
        Some(')') => number || letter,
        _ => false,
    }
}

// Headings and table rows, as Markdown writes them.
fn stands_alone(line: &str) -> bool {
    let line = line.trim_start();
    let title = line.trim_start_matches('#');
    line.starts_with('|') || (title.len() < line.len() && title.starts_with(' '))
}

// Chinese and Japanese characters and their punctuation, which are written without spaces.
fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}' | '\u{3400}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}' | '\u{ff01}'..='\u{ff9f}' | '\u{20000}'..='\u{3ffff}')
}

fn joins_without_space(before: &str, after: &str) -> bool {
    let mut back = before.chars().rev();
    let last = back.next();
    // In "in- and outgoing" the hyphen stands for the rest of a word, and the space stays.
    let next = after
        .split(|c: char| c.is_whitespace() || matches!(c, '/' | ','))
        .next();
    let hyphenated = matches!(last, Some('-' | '\u{2010}'))
        && back.next().is_some_and(char::is_alphabetic)
        && after.starts_with(char::is_alphabetic)
        && !next.is_some_and(|word| ["and", "or", "und", "oder"].contains(&word));
    hyphenated || (last.is_some_and(is_cjk) && after.starts_with(is_cjk))
}

pub(super) fn join_wrapped(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_break = "";
    let mut in_paragraph = false;
    for (line, ending) in segments(input) {
        let blank = line.trim().is_empty();
        let alone = stands_alone(line);
        if in_paragraph && !blank && !alone && !starts_list_item(line) {
            let line = line.trim_start();
            out.truncate(out.trim_end().len());
            if !joins_without_space(&out, line) {
                out.push(' ');
            }
            out.push_str(line);
        } else {
            out.push_str(last_break);
            out.push_str(line);
        }
        last_break = ending;
        in_paragraph = !blank && !alone;
    }
    out.push_str(last_break);
    out
}

// Breaks at either end are dropped: a joined paste that ends in a space or a newline helps nobody.
pub(super) fn join_lines(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut after_break = false;
    for c in input.chars() {
        if BREAKS.contains(&c) {
            after_break = true;
            continue;
        }
        if after_break && !out.is_empty() {
            out.push(' ');
        }
        after_break = false;
        out.push(c);
    }
    out
}

pub(super) fn join_non_empty(input: &str, breaks: usize) -> String {
    let eol = line_ending(input);
    let (body, trailing) = trailing_break_split(input);
    let kept: Vec<&str> = lines_of(body)
        .filter(|line| !line.trim().is_empty())
        .collect();
    if kept.is_empty() {
        return String::new();
    }
    rebuild(&kept, &eol.repeat(breaks), eol, trailing)
}

// The last break, if any, is not part of the body.
fn trailing_break_split(input: &str) -> (&str, bool) {
    let body = input
        .strip_suffix("\r\n")
        .or_else(|| input.strip_suffix(BREAKS));
    (body.unwrap_or(input), body.is_some())
}

fn rebuild(lines: &[&str], separator: &str, eol: &str, trailing: bool) -> String {
    let mut out = lines.join(separator);
    if trailing {
        out.push_str(eol);
    }
    out
}

// Lower-cases while comparing, because a second copy of every line can take a lot of memory.
fn compare_lines(a: &str, b: &str) -> Ordering {
    let same = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    let start = a.floor_char_boundary(same);
    let [lower_a, lower_b] = [a, b].map(|line| line[start..].chars().flat_map(char::to_lowercase));
    lower_a.cmp(lower_b).then_with(|| a.cmp(b))
}

pub(super) fn sort_lines(input: &str) -> String {
    let (body, trailing) = trailing_break_split(input);
    let mut lines: Vec<&str> = lines_of(body).collect();
    lines.sort_by(|a, b| compare_lines(a, b));
    rebuild(&lines, line_ending(input), line_ending(input), trailing)
}

pub(super) fn unique_lines(input: &str) -> String {
    let (body, trailing) = trailing_break_split(input);
    let mut seen = HashSet::new();
    let lines: Vec<&str> = lines_of(body).filter(|line| seen.insert(*line)).collect();
    rebuild(&lines, line_ending(input), line_ending(input), trailing)
}

#[cfg(test)]
mod tests {
    use super::super::Transform;
    use super::super::tests::run;

    #[test]
    fn trim_strips_both_ends() {
        assert_eq!(run(Transform::Trim, "  \n hi there \t\n"), "hi there");
    }

    #[test]
    fn trim_lines_trims_each_line() {
        assert_eq!(run(Transform::TrimLines, " a  \n\t b\n\n c "), "a\nb\n\nc");
    }

    #[test]
    fn join_lines_makes_one_space_per_run() {
        assert_eq!(run(Transform::JoinLines, "a\nb\r\n\r\nc\n"), "a b c");
    }

    #[test]
    fn one_break_between_non_empty_lines() {
        assert_eq!(
            run(Transform::OneBreakBetween, "a\n\n\n b \n  \nc\n"),
            "a\n b \nc\n"
        );
        assert_eq!(run(Transform::OneBreakBetween, "a\n\nb"), "a\nb");
        assert_eq!(run(Transform::OneBreakBetween, " \n\n"), "");
    }

    #[test]
    fn two_breaks_between_non_empty_lines() {
        assert_eq!(
            run(Transform::TwoBreaksBetween, "a\nb\n\n\nc\n"),
            "a\n\nb\n\nc\n"
        );
        assert_eq!(run(Transform::TwoBreaksBetween, "a\r\nb"), "a\r\n\r\nb");
    }

    #[test]
    fn sort_lines_ignores_case_first() {
        assert_eq!(run(Transform::SortLines, "b\nC\na\n"), "a\nb\nC\n");
    }

    #[test]
    fn sort_lines_orders_by_small_letters_then_as_written() {
        let text =
            "éb\nÉ\nab\né\nAb\nZ\nßa\nß\nab c\nÉA\nдом\nДа\nשלום\nİ\ni\n👨\u{200d}👩\n👨\naB";
        let mut lines: Vec<&str> = text.split('\n').collect();
        lines.sort_by_key(|line| (line.to_lowercase(), *line));
        assert_eq!(run(Transform::SortLines, text), lines.join("\n"));
    }

    #[test]
    fn unique_lines_keeps_first_of_each() {
        assert_eq!(run(Transform::UniqueLines, "a\nb\na\nc\nb"), "a\nb\nc");
    }

    #[test]
    fn line_endings_are_kept() {
        let input = "  b \r\n\r\n a\r\n  b \r\n";
        let cases = [
            (Transform::TrimLines, "b\r\n\r\na\r\nb\r\n"),
            (Transform::OneBreakBetween, "  b \r\n a\r\n  b \r\n"),
            (
                Transform::TwoBreaksBetween,
                "  b \r\n\r\n a\r\n\r\n  b \r\n",
            ),
            (Transform::SortLines, "\r\n  b \r\n  b \r\n a\r\n"),
            (Transform::UniqueLines, "  b \r\n\r\n a\r\n"),
            (Transform::Camel, "b\r\n\r\na\r\nb\r\n"),
            (Transform::Snake, "b\r\n\r\na\r\nb\r\n"),
            (Transform::Kebab, "b\r\n\r\na\r\nb\r\n"),
            (Transform::Slug, "b\r\n\r\na\r\nb\r\n"),
        ];
        for (t, expected) in cases {
            assert_eq!(run(t, input), expected, "{}", t.id());
        }
        assert_eq!(run(Transform::SortLines, "b\r\na\r\n"), "a\r\nb\r\n");
        assert_eq!(run(Transform::UniqueLines, "a\nb\na\n"), "a\nb\n");
    }

    #[test]
    fn mixed_endings_stay_as_they_were() {
        assert_eq!(run(Transform::Camel, "A b\r\nc d\ne f"), "aB\r\ncD\neF");
        assert_eq!(run(Transform::TrimLines, " a \r\n b \n c "), "a\r\nb\nc");
    }

    #[test]
    fn runs_of_spaces_become_one() {
        let cases = [
            ("a  b\t\tc \t d", "a b c d"),
            ("  a\tb  ", "  a b "),
            ("a \r\n\r\n  b  c\n", "a \r\n\r\n  b c\n"),
            ("if  x:\n\t\treturn  1", "if x:\n\t\treturn 1"),
            ("a\r  b  c", "a\r  b c"),
            ("a\u{a0} \u{a0}b", "a b"),
            ("a\n \t \nb", "a\n \t \nb"),
        ];
        for (input, expected) in cases {
            assert_eq!(run(Transform::CollapseSpaces, input), expected, "{input:?}");
        }
    }

    #[test]
    fn a_lone_special_space_stays() {
        for text in [
            "«\u{a0}oui\u{a0}»",
            "日本\u{3000}語",
            "a\u{2028}b",
            "a\u{b}\u{b}b",
        ] {
            assert_eq!(run(Transform::CollapseSpaces, text), text);
        }
    }

    #[test]
    fn every_script_survives_the_line_tools() {
        let text = "e\u{301} שָׁלוֹם  привет\n👨\u{200d}👩\u{200d}👧  हिन्दी";
        assert_eq!(
            run(Transform::CollapseSpaces, text),
            "e\u{301} שָׁלוֹם привет\n👨\u{200d}👩\u{200d}👧 हिन्दी"
        );
        assert_eq!(run(Transform::JoinWrapped, text), text.replace('\n', " "));
    }

    #[test]
    fn wrapped_lines_join_and_paragraphs_stay() {
        assert_eq!(
            run(
                Transform::JoinWrapped,
                "The first paragraph \nwas wrapped\n  twice.\n\nThe second\none too.\n"
            ),
            "The first paragraph was wrapped twice.\n\nThe second one too.\n"
        );
        assert_eq!(
            run(Transform::JoinWrapped, "\n\na\nb\n \n\nc"),
            "\n\na b\n \n\nc"
        );
    }

    #[test]
    fn list_items_keep_their_lines() {
        let list = "To buy:\n- milk\n* eggs\n  • bread\n1. tea\n12) salt\nb) rice\n– oil";
        assert_eq!(run(Transform::JoinWrapped, list), list);
        assert_eq!(
            run(
                Transform::JoinWrapped,
                "- one item\n  over two lines\n- another"
            ),
            "- one item over two lines\n- another"
        );
    }

    #[test]
    fn text_that_only_resembles_a_list_is_joined() {
        assert_eq!(
            run(
                Transform::JoinWrapped,
                "minus\n-5 degrees in\n1984. Then\n3.5 more"
            ),
            "minus -5 degrees in 1984. Then 3.5 more"
        );
    }

    #[test]
    fn joined_lines_keep_the_breaks_that_are_left() {
        assert_eq!(
            run(Transform::JoinWrapped, "a\r\nb\r\n\r\nc\nd\r\n"),
            "a b\r\n\r\nc d\r\n"
        );
    }

    #[test]
    fn japanese_and_chinese_lines_join_without_a_space() {
        assert_eq!(
            run(
                Transform::JoinWrapped,
                "これは長い、\n文章です。\n终于\n好了"
            ),
            "これは長い、文章です。终于好了"
        );
        assert_eq!(run(Transform::JoinWrapped, "日本\nabc\n語"), "日本 abc 語");
        assert_eq!(run(Transform::JoinWrapped, "한국\n사람"), "한국 사람");
    }

    #[test]
    fn a_hyphenated_word_joins_without_a_space() {
        assert_eq!(
            run(Transform::JoinWrapped, "a well-\nknown"),
            "a well-known"
        );
        assert_eq!(
            run(Transform::JoinWrapped, "this -\nor that"),
            "this - or that"
        );
    }

    #[test]
    fn headings_and_tables_keep_their_lines() {
        let text = "# Title\nsome\n| a | b |\n| - | - |\n## Next\n#tag";
        assert_eq!(run(Transform::JoinWrapped, text), text);
    }

    #[test]
    fn a_suspended_hyphen_keeps_its_space() {
        let cases = [
            ("in-\nand out", "in- and out"),
            ("pre-\nor post-war", "pre- or post-war"),
            ("Haupt-\nund Nebensache", "Haupt- und Nebensache"),
            ("Ein-\nund/oder Ausgang", "Ein- und/oder Ausgang"),
            ("drag-\nand-drop", "drag-and-drop"),
            ("an-\ndroid", "an-droid"),
        ];
        for (input, expected) in cases {
            assert_eq!(run(Transform::JoinWrapped, input), expected, "{input:?}");
        }
    }

    #[test]
    fn a_lone_return_and_a_line_separator_end_a_line() {
        assert_eq!(run(Transform::SortLines, "c\rb\ra\r"), "a\rb\rc\r");
        assert_eq!(run(Transform::SortLines, "2%\r1%\nend\n"), "1%\n2%\nend\n");
        assert_eq!(
            run(Transform::OneBreakBetween, "a\u{2028}b\r\nc"),
            "a\r\nb\r\nc"
        );
        assert_eq!(run(Transform::UniqueLines, "a\u{2028}a"), "a");
        assert_eq!(run(Transform::UniqueLines, "a\n\n"), "a\n\n");
        assert_eq!(
            run(Transform::TrimLines, " a \r b \u{2028} c "),
            "a\rb\u{2028}c"
        );
        assert_eq!(run(Transform::JoinLines, "a\u{2028}b"), "a b");
        assert_eq!(run(Transform::OneBreakBetween, "a\r\rb\r"), "a\rb\r");
        assert_eq!(
            crate::transform::split_lines("a\rb\u{2028}c").unwrap(),
            ["a", "b", "c"]
        );
    }
}
