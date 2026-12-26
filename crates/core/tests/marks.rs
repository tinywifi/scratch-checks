// Many texts here have one match.
#![allow(clippy::single_range_in_vec_init)]

use hoardling_core::{
    Added, Capture, ClipId, Format, Marker, Marks, Match, Origin, Query, Store, file_path,
};
use std::collections::BTreeSet;
use std::ops::Range;
use std::time::{Duration, Instant};
use unicode_normalization::is_nfc;

const NOW: i64 = 1_800_000_000_000;
const KIB: usize = 1024;

fn marker(input: &str) -> Marker {
    Marker::new(&Query::parse(input, NOW, 0).unwrap()).unwrap()
}

// These are about what is marked, not how fast an unoptimised build is.
fn later() -> Instant {
    Instant::now() + Duration::from_secs(600)
}

fn all(input: &str, text: &str) -> Vec<Range<usize>> {
    let marks = marker(input).marks(text, usize::MAX, later());
    assert!(!marks.cut_short, "{input}");
    marks.ranges
}

fn marked<'t>(input: &str, text: &'t str) -> Vec<&'t str> {
    all(input, text).into_iter().map(|r| &text[r]).collect()
}

fn store_with<'t>(texts: impl IntoIterator<Item = &'t str>) -> (Store, Vec<ClipId>) {
    let mut store = Store::in_memory().unwrap();
    store.set_search_budget(Duration::from_secs(600));
    let add = |text: &str| {
        let clip = Capture {
            formats: vec![Format {
                name: "text/plain".into(),
                data: text.as_bytes().to_vec(),
            }],
            source_app: None,
            at: NOW,
            origin: Origin::default(),
        };
        match store.add(&clip).unwrap() {
            Added::New(id) | Added::Moved(id) | Added::Restored(id) => id,
            Added::TooLarge => panic!("too large"),
        }
    };
    let ids = texts.into_iter().map(add).collect();
    (store, ids)
}

fn found(store: &Store, q: &Query) -> BTreeSet<ClipId> {
    let found = store.search_report(q, 100_000).unwrap();
    assert!(!found.cut_short);
    found.rows.into_iter().map(|row| row.id).collect()
}

#[test]
fn every_place_of_the_text_is_marked() {
    assert_eq!(all("le", "eleven people"), [1..3, 11..13]);
    assert_eq!(
        marked("hello world", "HELLO WORLD, Hello World"),
        ["HELLO WORLD", "Hello World"]
    );
    assert_eq!(marked("  hello   world ", "hello world"), ["hello world"]);
    let gaps = "hello\nworld, hello  world";
    assert_eq!(all("hello world", gaps), [0..11, 13..25]);
    assert_eq!(all("wor*, hello w", gaps), [6..21]);
    assert!(all("world hello", "hello world").is_empty());
    assert_eq!(marked("\"hi\"", "hi \"hi\""), ["\"hi\""]);
    assert_eq!(marked("100%", "100 or 100%"), ["100%"]);
    assert!(all("abc", "").is_empty());
}

#[test]
fn filters_leave_no_mark() {
    let text = "draft kind:text app:code since:3d";
    assert_eq!(marked("kind:text draft app:code since:3d", text), ["draft"]);
    assert!(all("kind:text app:code", text).is_empty());
    assert!(all("", text).is_empty());
}

#[test]
fn wildcards_mark_no_more_than_they_need() {
    assert_eq!(marked("repor?.txt", "a report.txt"), ["report.txt"]);
    assert_eq!(marked("a*b", "xaxxbxxbxab"), ["axxb", "ab"]);
    assert_eq!(marked("one*two", "one\ntwo two"), ["one\ntwo"]);
    // A star at either end stands for nothing that would have to be there.
    assert_eq!(marked("*.txt", "my notes.txt here"), [".txt"]);
    assert_eq!(marked("inv*", "my invoice"), ["inv"]);
    assert_eq!(marked("*", "2*3"), ["*"]);
    assert_eq!(marked(r"a\*b", "axb a*b"), ["a*b"]);
    assert_eq!(marked(r"a\*b*c", "a*bxc axbc"), ["a*bxc"]);
    assert_eq!(marked(r"x?\*", "xy* xyz"), ["xy*"]);
}

#[test]
fn patterns_mark_what_they_match() {
    assert_eq!(
        marked(r"/order \d{4}/", "ORDER 1234, order 12, order 56789"),
        ["ORDER 1234", "order 5678"]
    );
    assert_eq!(all("/^a|a$/", "a a a"), [0..1, 4..5]);
    assert_eq!(all(r"/\bcat\b/", "concat cat"), [7..10]);
    assert_eq!(marked("/(?-i)NASA/", "nasa NASA"), ["NASA"]);
    assert_eq!(marked("/a.*b/", "xaxbxb\nab"), ["axbxb", "ab"]);
    // A match of nothing has no place to show.
    assert_eq!(all("/x*/", "aéxxa"), [3..5]);
    assert!(all("/^/", "abc").is_empty());
}

#[test]
fn letters_count_as_the_same_as_in_the_index() {
    // The small and the large form can differ in length.
    assert_eq!(marked("straße", "STRAẞE, STRASSE"), ["STRAẞE"]);
    assert_eq!(all("STRAẞE!", "\u{212a}straße!"), [3..11]);
    assert_eq!(marked("kelvin", "\u{212a}ELVIN"), ["\u{212a}ELVIN"]);
    assert_eq!(marked("café", "cafe CAFÉ café"), ["CAFÉ", "café"]);
    assert_eq!(marked("cafe", "café cafe"), ["cafe"]);
    assert_eq!(marked("привет", "ПРИВЕТ"), ["ПРИВЕТ"]);
    assert_eq!(marked("οδυσσευς", "ΟΔΥΣΣΕΥΣ"), ["ΟΔΥΣΣΕΥΣ"]);
    assert_eq!(marked("日本語", "これは日本語です"), ["日本語"]);
    assert_eq!(marked("です", "これは日本語です"), ["です"]);
    assert_eq!(marked("مرحبا", "قل مرحبا"), ["مرحبا"]);
    assert_eq!(marked("👩‍💻", "a 👩‍💻"), ["👩‍💻"]);
}

#[test]
fn touching_places_are_one() {
    assert_eq!(all("ab", "abababxab"), [0..6, 7..9]);
    assert_eq!(all("a", "aaaa"), [0..4]);
}

#[test]
fn it_stops_at_the_highest_number_and_says_so() {
    let find = |text, most| marker("abc").marks(text, most, later());
    let cut = |ranges: &[Range<usize>]| Marks {
        ranges: ranges.to_vec(),
        cut_short: true,
    };
    assert_eq!(find("abc abc abc", 2), cut(&[0..3, 4..7]));
    assert_eq!(find("abc abc abc", 0), cut(&[]));
    assert!(!find("abc abc abc", 3).cut_short);
    assert!(!marker("kind:text").marks("abc", 0, later()).cut_short);
}

#[test]
fn it_stops_when_the_time_is_up_and_says_so() {
    let marks = marker("abc").marks("abc", 10, Instant::now());
    assert!(marks.cut_short);
    assert!(marks.ranges.is_empty());
    assert!(!marker("").marks("abc", 10, Instant::now()).cut_short);
}

#[test]
fn a_slow_pattern_does_not_run_over_its_time() {
    let text = noise(10 * KIB * KIB);
    for pattern in ["/[a-f]*a[a-f]{200}z/", r"/(\w+\s*)+$b/", r"/\w+\d+b/"] {
        let marker = marker(pattern);
        let started = Instant::now();
        let marks = marker.marks(&text, 1000, started + Duration::from_millis(100));
        assert!(marks.ranges.is_empty(), "{pattern}");
        let took = started.elapsed();
        assert!(took.as_millis() < 1500, "{pattern} took {took:?}");
        // The others may be done in time on a fast computer.
        assert!(marks.cut_short || !pattern.contains("{200}"));
    }
}

#[test]
fn the_first_match_does_not_need_the_whole_text() {
    let text = format!("abz{}", noise(10 * KIB * KIB));
    let marker = marker("/^abz|[a-f]*a[a-f]{9}z/");
    let time = |most| {
        let started = Instant::now();
        let marks = marker.marks(&text, most, later());
        assert_eq!(marks.ranges, [0..3]);
        started.elapsed()
    };
    let (every, first) = (time(1000), time(1));
    assert!(first * 5 < every, "{first:?} of {every:?}");
}

#[test]
fn matches_are_found_wherever_a_look_ends() {
    let around = |edge: usize| (edge - 8..=edge + 2).step_by(5);
    let edges = [4 * KIB, 32 * KIB, 64 * KIB, 256 * KIB, 260 * KIB];
    let mut text = "x".repeat(300 * KIB);
    let mut places = Vec::new();
    for at in edges.into_iter().flat_map(around) {
        text.replace_range(at..at + 3, "foo");
        places.push(at..at + 3);
    }
    for input in [
        "foo",
        "f*oo",
        "f?o",
        "/foo/",
        "/fo+/",
        "/fo{2}/",
        r"/\Bfoo\B/",
    ] {
        assert_eq!(all(input, &text), places, "{input}");
    }
    for input in [r"/\bfoo/", "/foo$/", "/^foo/", r"/foo\b/"] {
        assert!(all(input, &text).is_empty(), "{input}");
    }
    for (input, pattern) in [("/x+/", "x+"), ("/fx.*o|x/", "fx.*o|x")] {
        assert_eq!(all(input, &text), every_match(pattern, &text), "{input}");
    }
}

#[test]
fn a_match_is_not_cut_where_a_look_ends() {
    for edge in [4 * KIB, 32 * KIB, 256 * KIB] {
        // What the look sees of it is a match too, but a shorter or a later one.
        let middle = format!("a{}c{}d", "b".repeat(40), "x".repeat(40));
        let blank = " ".repeat(edge - 40);
        let text = format!("{blank}{middle}{blank}{middle}");
        for pattern in ["ab+", "ab+c.*d", "ab+c.*d|b", "a.{60}|c"] {
            let input = format!("/{pattern}/");
            let marks = marker(&input).marks(&text, usize::MAX, later());
            assert_eq!(marks.ranges, every_match(pattern, &text), "{input}");
        }
    }
}

#[test]
fn a_match_can_be_as_long_as_the_text() {
    let text = format!("é foo{}bar é", "y".repeat(300 * KIB));
    let whole = [3..text.len() - 3];
    for input in ["foo*bar", "/foo.*bar/", "/foo[^é]*r/", "/fo+y+bar/"] {
        assert_eq!(all(input, &text), whole, "{input}");
    }
}

#[test]
fn a_nul_inside_a_word_is_passed_over_like_in_the_index() {
    let text = "ab\0cd a\0b";
    let (store, ids) = store_with([text]);
    for (input, place) in [
        ("abcd", Some(0..5)),
        ("bcd", Some(1..5)),
        ("cd", Some(3..5)),
        ("cb", None),
    ] {
        let q = Query::parse(input, NOW, 0).unwrap();
        assert_eq!(found(&store, &q).contains(&ids[0]), place.is_some());
        assert_eq!(all(input, text), Vec::from_iter(place), "{input}");
    }
    assert_eq!(all("ab", text), [0..2, 6..9]);
    assert_eq!(all(r"/a\w+$|^ab/", text), [0..2, 6..9]);
    // The first NUL comes long after the first look.
    let late = format!("{}ab\0cd", "x".repeat(100 * KIB));
    assert_eq!(all("abcd", &late), [100 * KIB..100 * KIB + 5]);
}

#[test]
fn an_accent_of_its_own_is_marked_with_its_letter() {
    let text = "cafe\u{301} café cafe";
    assert_eq!(all("café", text), [0..6, 7..12]);
    assert_eq!(all("cafe\u{301}", text), [0..6, 7..12]);
    assert_eq!(all("é", text), [3..6, 10..12]);
    assert_eq!(all("cafe", text), [13..17]);
    assert_eq!(all("caf? c", text), [0..8]);
    assert_eq!(all("/f.\\b/", text), [2..6, 9..12, 15..17]);
}

#[test]
fn a_match_that_the_index_does_not_know_hides_none_after_it() {
    assert_eq!(all("ააა", "\u{1c90}ააა"), [3..12]);
}

#[test]
fn files_are_marked_in_the_names_they_are_shown_with() {
    let mut store = Store::in_memory().unwrap();
    let files = Capture {
        formats: vec![Format {
            name: "text/uri-list".into(),
            data: b"file:///home/me/budget-2026.xlsx\r\nfile:///home/me/plan.txt\r\n".to_vec(),
        }],
        source_app: None,
        at: NOW,
        origin: Origin::default(),
    };
    store.add(&files).unwrap();
    for (input, name, place) in [
        ("budget", "budget-2026.xlsx", 0..6),
        ("*.xlsx", "budget-2026.xlsx", 11..16),
        ("plan", "plan.txt", 0..4),
        ("me/plan", &file_path("file:///home/me/plan.txt"), 6..13),
    ] {
        let q = Query::parse(input, NOW, 0).unwrap();
        assert_eq!(store.search(&q, 10).unwrap().len(), 1, "{input}");
        assert_eq!(all(input, name), [place], "{input}");
    }
}

#[test]
fn a_long_text_is_marked_as_far_as_it_is_searched_for() {
    let text = "ӁİΆÉ".repeat(750);
    assert_eq!(all(&text, &text), [0..text.len()]);
    let end = text.char_indices().nth(1000).unwrap().0;
    assert_eq!(all(&text, &text[..end + 6]), [0..end]);
}

// Every letter that has another form, and those that the index cannot tell apart.
fn letters_with_forms() -> Vec<char> {
    let has_forms = |c: &char| !c.to_lowercase().eq([*c]) || !c.to_uppercase().eq([*c]);
    let rest = '\u{fffd}'..='\u{ffff}';
    ('\0'..=char::MAX).filter(has_forms).chain(rest).collect()
}

#[test]
fn every_letter_is_marked_where_the_index_finds_it() {
    let letters = letters_with_forms();
    let texts: Vec<String> = letters.iter().map(|c| format!("qq{c}")).collect();
    let (store, ids) = store_with(texts.iter().map(String::as_str));
    let joined = texts.join("\n");
    let starts: Vec<usize> = texts
        .iter()
        .scan(0, |at, text| {
            let start = *at;
            *at += text.len() + 1;
            Some(start)
        })
        .collect();
    for text in &texts {
        let q = Query::parse(text, NOW, 0).unwrap();
        let marks = Marker::new(&q).unwrap();
        let marks = marks.marks(&joined, usize::MAX, later()).ranges;
        let marked: BTreeSet<ClipId> = marks
            .iter()
            .map(|mark| ids[starts.binary_search(&mark.start).unwrap()])
            .collect();
        assert_eq!(marked, found(&store, &q), "{}", text.escape_unicode());
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % n
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())]
    }

    fn text(&mut self, signs: &[char], longest: usize) -> String {
        let n = 1 + self.below(longest);
        (0..n).map(|_| self.pick(signs)).collect()
    }
}

// Enough to fail if marks and search differ in how they treat any of the signs.
// Many more ran when this was written.
const ROUNDS: usize = 12;

// Few signs, so that they meet often, but the awkward ones of every sort.
const SIGNS: [&str; 6] = [
    "aAbB aAbB  \n\t",
    "kK\u{212a}sSſßẞ kK\u{212a}sSſßẞ\0",
    "éÉeE\u{301}ςσΣ éÉeE\u{301}ςσΣ\u{a0}",
    "iIİı вВ\u{1c80} iIİı ვᲕ ꭰᎠ 𞤀𞤢",
    "日本語、 日本語。\u{3000}\u{fffd}\u{ffff}",
    "a*?\\\".%_-:/ a*?\\\".%_-:/",
];

// Something that is likely to be in one of the texts, in another form.
fn random_input(random: &mut Random, signs: &[char], texts: &[String]) -> String {
    let from: Vec<char> = random.pick(&Vec::from_iter(texts)).chars().collect();
    let start = random.below(from.len());
    let len = 1 + random.below(5);
    let mut input: Vec<char> = from[start..].iter().copied().take(len).collect();
    for c in &mut input {
        *c = match random.below(12) {
            0 => '*',
            1 => '?',
            2 => random.pick(signs),
            3 | 4 => c.to_uppercase().next().unwrap(),
            5 | 6 => c.to_lowercase().next().unwrap(),
            _ => *c,
        };
    }
    let input: String = input.into_iter().filter(|c| *c != '\0').collect();
    match random.below(8) {
        _ if input.is_empty() => input,
        0 => format!("/{}/", regex::escape(&input)),
        1 => format!("/{}+/", regex::escape(&input)),
        2 => format!("/{}.*/", regex::escape(&input)),
        3 => format!("/\\b{}|^{0}$/", regex::escape(&input)),
        _ => input,
    }
}

// What a loop over the whole text finds, without its empty matches.
fn every_match(pattern: &str, text: &str) -> Vec<Range<usize>> {
    let re = regex::RegexBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .unwrap();
    let mut places: Vec<Range<usize>> = Vec::new();
    for m in re.find_iter(text).filter(|m| !m.is_empty()) {
        match places.last_mut() {
            Some(last) if last.end == m.start() => last.end = m.end(),
            _ => places.push(m.range()),
        }
    }
    places
}

#[test]
fn marks_agree_with_the_search_on_random_texts() {
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    let mut hits = [0; 3];
    for round in 0..ROUNDS {
        let signs: Vec<char> = SIGNS[round % SIGNS.len()].chars().collect();
        let texts: Vec<String> = (0..40).map(|_| random.text(&signs, 24)).collect();
        let (store, ids) = store_with(texts.iter().map(String::as_str));
        for _ in 0..40 {
            let input = random_input(&mut random, &signs, &texts);
            // Two slashes among the signs can hold a pattern that is refused.
            let Ok(q) = Query::parse(&input, NOW, 0) else {
                continue;
            };
            if matches!(q.matching, Match::All) {
                continue;
            }
            let marker = Marker::new(&q).unwrap();
            let found = found(&store, &q);
            let mut pieces = Vec::new();
            let mut rests = Vec::new();
            for (text, id) in texts.iter().zip(&ids) {
                let marks = marker.marks(text, usize::MAX, later()).ranges;
                let what = format!("{input:?} in {text:?}: {marks:?}");
                assert!(marks.windows(2).all(|two| two[0].end < two[1].start));
                let in_text = |r: &Range<usize>| !r.is_empty() && text.get(r.clone()).is_some();
                assert!(marks.iter().all(in_text), "{what}");
                assert_eq!(!marks.is_empty(), found.contains(id), "{what}");
                if let Match::Regex(re) = &q.matching {
                    // The search and the marks see the other texts in another form.
                    if is_nfc(text) && !text.contains(['\0', '\u{ffff}']) {
                        assert_eq!(marks, every_match(re.as_str(), text), "{what}");
                    }
                    hits[2] += marks.len();
                    continue;
                }
                pieces.extend(marks.iter().map(|mark| text[mark.clone()].to_string()));
                if matches!(q.matching, Match::Plain(_)) {
                    let mut rest = text.clone();
                    for mark in marks.iter().rev() {
                        rest.replace_range(mark.clone(), "█");
                    }
                    rests.push(rest);
                    hits[0] += marks.len();
                } else {
                    hits[1] += marks.len();
                }
            }
            // Each mark is a match by itself, and without the marks nothing is found.
            let (store, ids) = store_with(pieces.iter().chain(&rests).map(String::as_str));
            let found = self::found(&store, &q);
            let (of_pieces, of_rests) = ids.split_at(pieces.len());
            for (piece, id) in pieces.iter().zip(of_pieces) {
                assert!(found.contains(id), "{input:?} marks {piece:?}");
            }
            for (rest, id) in rests.iter().zip(of_rests) {
                assert!(!found.contains(id), "{input:?} leaves {rest:?}");
            }
        }
    }
    assert!(
        hits.iter().all(|n| *n > 20 * ROUNDS),
        "too few matches: {hits:?}"
    );
}

// Text that keeps the regex engine's lazy automaton from settling.
fn noise(len: usize) -> String {
    let mut seed = 1u64;
    let mut letter = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (b'a' + (seed >> 60) as u8 % 6) as char
    };
    (0..len).map(|_| letter()).collect()
}

// 10 MB of made-up words without v, c or digits, and `word` spread over them. A
// single one goes to the very end.
fn long_text(word: &str, count: usize) -> String {
    const LEN: usize = 10 * KIB * KIB;
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    let letters: Vec<char> = "aeinorstlu".chars().collect();
    let mut text = String::with_capacity(LEN + 32);
    let mut placed = 0;
    while text.len() < LEN {
        text.push_str(&random.text(&letters, 9));
        text.push(if random.below(12) == 0 { '\n' } else { ' ' });
        if count > 1 && placed < count && text.len() / (LEN / count) > placed {
            text.push_str(word);
            text.push(' ');
            placed += 1;
        }
    }
    if count > 0 {
        text.extend(vec![word; count - placed]);
    }
    text
}

#[test]
#[ignore]
fn marks_speed() {
    let median = |run: &mut dyn FnMut() -> (usize, bool)| {
        let mut last = (0, false);
        let mut times: Vec<Duration> = (0..21)
            .map(|_| {
                let started = Instant::now();
                last = run();
                started.elapsed()
            })
            .collect();
        times.sort();
        let (found, cut_short) = last;
        let (middle, longest) = (times[10], times[20]);
        format!("{middle:>10.1?}, longest {longest:>10.1?}, {found} marks, cut short: {cut_short}")
    };

    let rows: Vec<String> = long_text("invoice 1043", 100_000)
        .split_inclusive('\n')
        .collect::<Vec<_>>()
        .chunks(5)
        .map(|lines| lines.concat().replace('\n', " "))
        .filter(|row| row.len() >= 200)
        .map(|row| row[..200].to_string())
        .take(50)
        .collect();
    assert_eq!(rows.len(), 50);
    println!("50 rows of 200 letters, with building the marker");
    for input in ["invoice", "e", "zzz", "inv*43", r"/\w+ \d{4}\b/"] {
        let time = median(&mut || {
            let marker = marker(input);
            let until = Instant::now() + Duration::from_millis(100);
            let marks = rows.iter().map(|row| marker.marks(row, 100, until));
            marks.fold((0, false), |(n, cut), m| {
                (n + m.ranges.len(), cut | m.cut_short)
            })
        });
        println!("{input:>24} {time}");
    }

    for (word, count) in [
        ("invoice 1043", 0),
        ("invoice 1043", 1),
        ("invoice 1043", 100_000),
        ("счёт 1043", 100_000),
    ] {
        let text = long_text(word, count);
        println!("{} bytes with {word:?} {count} times", text.len());
        let plain = word.split(' ').next().unwrap();
        for input in [
            plain,
            "in",
            "i*43",
            r"/\w+ \d{4}/",
            r"/\b\w+ \d{4}\b/",
            "/[a-z]+\\d/",
        ] {
            for most in [1, 1000, usize::MAX] {
                let marker = marker(input);
                let time = median(&mut || {
                    let until = Instant::now() + Duration::from_secs(60);
                    let marks = marker.marks(&text, most, until);
                    (marks.ranges.len(), marks.cut_short)
                });
                let most = if most == usize::MAX {
                    "all".to_string()
                } else {
                    most.to_string()
                };
                println!("{input:>24} {most:>5} {time}");
            }
        }
    }

    let text = noise(10 * KIB * KIB);
    println!("{} bytes of noise with 50 ms", text.len());
    for input in [
        "/[a-f]*a[a-f]{20}z/",
        "/[a-f]*a[a-f]{200}z/",
        r"/(\w+\s*)+$b/",
        "/x*/",
    ] {
        let marker = marker(input);
        let time = median(&mut || {
            let until = Instant::now() + Duration::from_millis(50);
            let marks = marker.marks(&text, 1000, until);
            (marks.ranges.len(), marks.cut_short)
        });
        println!("{input:>24} {time}");
    }
}
