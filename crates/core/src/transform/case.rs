use super::TransformError;
use super::lines::segments;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;

fn is_mark(c: char) -> bool {
    canonical_combining_class(c) != 0
        || matches!(c, '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}' | '\u{20d0}'..='\u{20ff}' | '\u{fe20}'..='\u{fe2f}')
}

fn is_apostrophe(c: char) -> bool {
    c == '\'' || c == '\u{2019}'
}

fn capitalise(word: &str) -> String {
    let mut chars = word.chars();
    let mut out = String::with_capacity(word.len());
    match chars.next() {
        Some('ß') => out.push_str("Ss"),
        Some(first) => out.extend(first.to_uppercase()),
        None => {}
    }
    out.push_str(&chars.as_str().to_lowercase());
    out
}

pub(super) fn title_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut word = String::new();
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        let joins_word = c.is_alphanumeric()
            || (is_mark(c) && !word.is_empty())
            || (is_apostrophe(c)
                && !word.is_empty()
                && chars.peek().is_some_and(|n| n.is_alphanumeric()));
        if joins_word {
            word.push(c);
        } else {
            out.push_str(&capitalise(&word));
            word.clear();
            out.push(c);
        }
    }
    out.push_str(&capitalise(&word));
    out
}

fn is_word_end(prev_letter: bool, chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    prev_letter
        && !chars
            .peek()
            .is_some_and(|&n| n.is_alphabetic() || is_mark(n))
}

fn push_lower(out: &mut String, c: char, word_end: bool) {
    if c == 'Σ' && word_end {
        out.push('ς');
    } else {
        out.extend(c.to_lowercase());
    }
}

pub(super) fn sentence_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut capital_next = true;
    let mut after_stop = false;
    for c in input.chars() {
        if c.is_alphanumeric() {
            if capital_next {
                out.extend(c.to_uppercase());
            } else {
                out.push(c);
            }
            capital_next = false;
            after_stop = false;
            continue;
        }
        out.push(c);
        match c {
            '.' | '!' | '?' => after_stop = true,
            '\n' | '\r' | '\u{2028}' => capital_next = true,
            // A stop inside a number or an address does not end a sentence.
            _ => capital_next |= after_stop && c.is_whitespace(),
        }
    }
    out
}

pub(super) fn invert_case(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_letter = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_lowercase() {
            out.extend(c.to_uppercase());
        } else if c.is_uppercase() {
            let word_end = is_word_end(prev_letter, &mut chars);
            push_lower(&mut out, c, word_end);
        } else {
            out.push(c);
        }
        if c.is_alphabetic() {
            prev_letter = true;
        } else if !is_mark(c) {
            prev_letter = false;
        }
    }
    out
}

fn words(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();
    let mut prev: Option<char> = None;
    for (i, &c) in chars.iter().enumerate() {
        if is_mark(c) {
            if !current.is_empty() {
                current.push(c);
            }
            continue;
        }
        if !c.is_alphanumeric() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            prev = None;
            continue;
        }
        if let Some(p) = prev {
            let next = chars[i + 1..].iter().find(|&&n| !is_mark(n));
            let after_lower = p.is_lowercase() && c.is_uppercase();
            let acronym_end =
                p.is_uppercase() && c.is_uppercase() && next.is_some_and(|n| n.is_lowercase());
            if after_lower || acronym_end {
                words.push(std::mem::take(&mut current));
            }
        }
        current.push(c);
        prev = Some(c);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

pub(super) fn join_words(line: &str, separator: char) -> String {
    let lowered: Vec<String> = words(line).iter().map(|w| w.to_lowercase()).collect();
    lowered.join(&separator.to_string())
}

pub(super) fn camel_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    for (i, word) in words(line).iter().enumerate() {
        if i == 0 {
            out.push_str(&word.to_lowercase());
        } else {
            out.push_str(&capitalise(word));
        }
    }
    out
}

pub(super) fn slug_line(line: &str) -> String {
    let folded: Vec<String> = words(&line.replace(is_apostrophe, ""))
        .iter()
        .map(|word| without_latin_accents(word).to_lowercase())
        .collect();
    folded.join("-")
}

// A letter that plain ASCII cannot write stays, with its marks.
fn without_latin_accents(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut latin = false;
    for c in word.nfc() {
        if c.is_ascii() {
            out.push(c);
            latin = true;
        } else if is_mark(c) {
            if !latin {
                out.push(c);
            }
        } else {
            let plain = to_ascii(c.encode_utf8(&mut [0; 4]));
            latin = !plain.is_empty();
            if latin {
                out.push_str(&plain);
            } else {
                out.push(c);
            }
        }
    }
    out
}

// Letters with no canonical decomposition, plus punctuation that has a plain twin.
const FOLDS: &[(&str, &str)] = &[
    ("Æ", "AE"),
    ("æ", "ae"),
    ("Œ", "OE"),
    ("œ", "oe"),
    ("Ĳ", "IJ"),
    ("ĳ", "ij"),
    ("Ø", "O"),
    ("ø", "o"),
    ("ĐÐ", "D"),
    ("đð", "d"),
    ("Ħ", "H"),
    ("ħ", "h"),
    ("ŁĿ", "L"),
    ("łŀ", "l"),
    ("Ŧ", "T"),
    ("ŧ", "t"),
    ("Ŋ", "N"),
    ("ŋ", "n"),
    ("ı", "i"),
    ("ĸ", "k"),
    ("ſ", "s"),
    ("Þ", "Th"),
    ("þ", "th"),
    ("ß", "ss"),
    ("‘’‚′", "'"),
    ("“”„″", "\""),
    ("‐‑‒–—―−", "-"),
    ("…", "..."),
];

pub(super) fn to_ascii(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.nfd() {
        if c.is_ascii() {
            out.push(c);
        } else if c.is_whitespace() {
            out.push(' ');
        } else if let Some((_, plain)) = FOLDS.iter().find(|(from, _)| from.contains(c)) {
            out.push_str(plain);
        }
    }
    out
}

// A line in another alphabet would come back empty or as its digits alone, and be pasted over.
pub(super) fn keep_letters(input: &str) -> Result<(), TransformError> {
    let letters = |line: &str| line.chars().any(char::is_alphabetic);
    match segments(input).position(|(line, _)| letters(line) && !letters(&to_ascii(line))) {
        Some(at) => Err(TransformError::NoAscii { line: at + 1 }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::Transform;
    use super::super::tests::run;

    #[test]
    fn upper_expands_sharp_s() {
        assert_eq!(run(Transform::Upper, "straße ok"), "STRASSE OK");
    }

    #[test]
    fn lower_keeps_every_character() {
        assert_eq!(run(Transform::Lower, "HELLO World"), "hello world");
        assert_eq!(run(Transform::Lower, "İstanbul"), "i\u{307}stanbul");
    }

    #[test]
    fn title_capitalises_each_word() {
        assert_eq!(
            run(Transform::Title, "the qUICK brown-fox don't STOP"),
            "The Quick Brown-Fox Don't Stop"
        );
    }

    #[test]
    fn sentence_only_raises_the_target_letter() {
        assert_eq!(
            run(
                Transform::Sentence,
                "hello NASA. i'm on iPhone? ok!\nhttps://x/Y"
            ),
            "Hello NASA. I'm on iPhone? Ok!\nHttps://x/Y"
        );
        assert_eq!(run(Transform::Sentence, "a\u{2028}b"), "A\u{2028}B");
    }

    #[test]
    fn a_stop_inside_a_word_or_number_ends_no_sentence() {
        assert_eq!(
            run(
                Transform::Sentence,
                "3.14 today at example.com. \"go!\" yes\n1. milk"
            ),
            "3.14 today at example.com. \"Go!\" Yes\n1. Milk"
        );
    }

    #[test]
    fn camel_splits_words_and_case_changes() {
        assert_eq!(
            run(Transform::Camel, "hello world_foo-bar HTTPServer"),
            "helloWorldFooBarHttpServer"
        );
        assert_eq!(
            run(Transform::Camel, "first line\nsecond one"),
            "firstLine\nsecondOne"
        );
        assert_eq!(run(Transform::Camel, "H2O 4K"), "h2o4k");
        assert_eq!(run(Transform::Snake, "H2O 4K fooBar"), "h2o_4k_foo_bar");
    }

    #[test]
    fn words_keep_marks_from_every_script() {
        assert_eq!(run(Transform::Snake, "हिन्दी Test"), "हिन्दी_test");
        assert_eq!(run(Transform::Camel, "हिन्दी test"), "हिन्दीTest");
        assert_eq!(run(Transform::Kebab, "हिन्दी Test"), "हिन्दी-test");
    }

    #[test]
    fn snake_and_kebab() {
        assert_eq!(
            run(Transform::Snake, "Hello World-fooBar"),
            "hello_world_foo_bar"
        );
        assert_eq!(
            run(Transform::Kebab, "Hello World-fooBar"),
            "hello-world-foo-bar"
        );
        assert_eq!(run(Transform::Snake, "a b\n\nc d"), "a_b\n\nc_d");
    }

    #[test]
    fn invert_swaps_case() {
        assert_eq!(run(Transform::Invert, "aBc 12 Dé"), "AbC 12 dÉ");
    }

    #[test]
    fn slug_folds_accents_and_drops_punctuation() {
        assert_eq!(
            run(Transform::Slug, "  Crème Brûlée — 100% Great!\nSecond Line"),
            "creme-brulee-100-great\nsecond-line"
        );
        assert_eq!(run(Transform::Slug, "Việt Nam"), "viet-nam");
        assert_eq!(run(Transform::Slug, "Œuvre"), "oeuvre");
        assert_eq!(run(Transform::Slug, "Æsop"), "aesop");
        assert_eq!(run(Transform::Slug, "\u{132}sselmeer"), "ijsselmeer");
        assert_eq!(run(Transform::Slug, "Don't stop"), "dont-stop");
    }

    #[test]
    fn slug_keeps_the_letters_of_every_script() {
        for (text, slug) in [
            ("Привет, Мир!", "привет-мир"),
            ("Йод и ёлка 2024", "йод-и-ёлка-2024"),
            ("ΟΔΟΣ Αθηνάς", "οδος-αθηνάς"),
            ("中文 標題", "中文-標題"),
            ("がぎ テスト", "がぎ-テスト"),
            ("한국 사람", "한국-사람"),
            // Typed with separate marks: they stay, except on a Latin letter.
            ("и\u{306} q\u{301}", "й-q"),
            ("हिन्दी Crème", "हिन्दी-creme"),
        ] {
            assert_eq!(run(Transform::Slug, text), slug, "{text}");
        }
    }

    #[test]
    fn ascii_folds_quotes_dashes_and_accents() {
        assert_eq!(
            run(Transform::Ascii, "Café “quoted” – naïve😀 ß…"),
            "Cafe \"quoted\" - naive ss..."
        );
        assert_eq!(run(Transform::Ascii, "Việt Nam"), "Viet Nam");
        assert_eq!(
            run(Transform::Ascii, "a\u{2005}b\u{2007}c\u{205f}d"),
            "a b c d"
        );
        assert_eq!(run(Transform::Ascii, "Øre Đà łódź þ"), "Ore Da lodz th");
    }

    #[test]
    fn combining_marks_stay_with_their_letter() {
        assert_eq!(run(Transform::Title, "e\u{301}cole"), "E\u{301}cole");
        assert_eq!(
            run(Transform::Snake, "cafe\u{301} noir"),
            "cafe\u{301}_noir"
        );
        assert_eq!(run(Transform::Slug, "cafe\u{301} noir"), "cafe-noir");
    }

    #[test]
    fn a_line_that_would_lose_every_letter_is_refused() {
        for text in [
            "Привет",
            "Γειά σου 2024",
            "ok\n中文\n",
            "ok\rПривет",
            "ok\u{2028}Привет",
        ] {
            assert!(Transform::Ascii.apply(text).is_err(), "{text:?}");
        }
        for text in ["", "—", "😀", "Привет, world"] {
            assert!(Transform::Ascii.apply(text).is_ok(), "{text}");
        }
        assert_eq!(
            Transform::Ascii.apply("a\nЖ").unwrap_err().to_string(),
            "line 2 has no letters that plain ASCII can write, so nothing was changed"
        );
    }

    #[test]
    fn every_fold_can_be_reached() {
        use unicode_normalization::UnicodeNormalization;
        for c in super::FOLDS.iter().flat_map(|(from, _)| from.chars()) {
            assert!(
                c.nfd().eq([c]),
                "{c} is taken apart before the table is read"
            );
        }
    }
}
