use hoardling_core::{
    Added, Capture, CleanUp, Format, Kind, Limits, Match, Origin, Pin, Query, QueryError, Row,
    Store,
};

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const DAY: i64 = 86_400_000;
const NOW: i64 = 1_800_000_000_000;

fn clip(text: &str, app: Option<&str>, at: i64) -> Capture {
    Capture {
        formats: vec![Format {
            name: "text/plain".into(),
            data: text.as_bytes().to_vec(),
        }],
        source_app: app.map(str::to_string),
        at,
        origin: Origin::default(),
    }
}

fn store_with(texts: &[&str]) -> Store {
    let mut store = Store::in_memory().unwrap();
    // How long a search takes is up to the machine, and most tests are not about that.
    store.set_search_budget(Duration::from_secs(600));
    for (i, t) in texts.iter().enumerate() {
        store.add(&clip(t, None, NOW - 1000 + i as i64)).unwrap();
    }
    store
}

fn find(store: &Store, input: &str) -> Vec<String> {
    let q = Query::parse(input, NOW, 0).unwrap();
    let rows = store.search(&q, 100).unwrap();
    rows.into_iter().map(|r| r.preview).collect()
}

#[test]
fn plain_ignores_case() {
    let store = store_with(&["Hello World", "goodbye"]);
    assert_eq!(find(&store, "hello world"), ["Hello World"]);
    assert_eq!(find(&store, "WORLD"), ["Hello World"]);
    assert_eq!(find(&store, "  hello   world "), ["Hello World"]);
    assert!(find(&store, "world hello").is_empty());
}

#[test]
fn finds_text_past_the_preview() {
    let long = format!("{} needle in the tail", "x".repeat(500));
    let store = store_with(&[&long, "other"]);
    assert_eq!(find(&store, "needle").len(), 1);
    assert_eq!(find(&store, "ne").len(), 1);
    assert_eq!(find(&store, "/needle/").len(), 1);
}

#[test]
fn results_are_newest_first_and_limited() {
    let store = store_with(&["item 1", "item 2", "item 3"]);
    assert_eq!(find(&store, "item"), ["item 3", "item 2", "item 1"]);
    let q = Query::parse("item", NOW, 0).unwrap();
    assert_eq!(store.search(&q, 2).unwrap().len(), 2);
    assert!(store.search(&q, 0).unwrap().is_empty());
}

#[test]
fn empty_query_lists_everything() {
    let store = store_with(&["a", "b"]);
    assert_eq!(find(&store, "   "), ["b", "a"]);
}

#[test]
fn regex_matches() {
    let store = store_with(&["order 1234", "order abcd", "ORDER 77"]);
    assert_eq!(find(&store, r"/order \d{4}/"), ["order 1234"]);
    assert_eq!(find(&store, r"/^order\s+\d+$/"), ["ORDER 77", "order 1234"]);
}

#[test]
fn wildcard_matches() {
    let store = store_with(&["report.txt", "report.pdf", "notes.txt", "a\nb"]);
    assert_eq!(find(&store, "*.txt"), ["notes.txt", "report.txt"]);
    assert_eq!(find(&store, "repor?.pdf"), ["report.pdf"]);
    assert_eq!(find(&store, "a*b"), ["a b"]);
}

#[test]
fn bad_regex_is_reported() {
    assert!(matches!(
        Query::parse("/(/", NOW, 0),
        Err(QueryError::Regex(_))
    ));
}

#[test]
fn special_characters_are_literal() {
    let store = store_with(&[
        "rate 100% done",
        "rate 100 done",
        "snake_case",
        "snakecase",
        r#"a"b"#,
        "a b",
    ]);
    assert_eq!(find(&store, "%"), ["rate 100% done"]);
    assert_eq!(find(&store, "_"), ["snake_case"]);
    assert_eq!(find(&store, "\""), [r#"a"b"#]);
    assert_eq!(find(&store, "100%"), ["rate 100% done"]);
    assert_eq!(find(&store, "a\"b"), [r#"a"b"#]);
    assert_eq!(find(&store, "e_c"), ["snake_case"]);
    assert_eq!(find(&store, "100% d"), ["rate 100% done"]);
}

#[test]
fn wildcard_characters_alone_are_literal() {
    let store = store_with(&["2*3", "2x3", "what?", "what"]);
    assert_eq!(find(&store, "*"), ["2*3"]);
    assert_eq!(find(&store, "?"), ["what?"]);
    assert!(find(&store, "**").is_empty());
}

#[test]
fn escaped_star_is_literal() {
    let store = store_with(&["a*b", "axb"]);
    assert_eq!(find(&store, r"a\*b"), ["a*b"]);
    assert_eq!(find(&store, "a*b"), ["axb", "a*b"]);
}

#[test]
fn short_queries_work() {
    let store = store_with(&["café", "cafe", "xyz", "É"]);
    assert_eq!(find(&store, "é"), ["É", "café"]);
    assert_eq!(find(&store, "z"), ["xyz"]);
    assert_eq!(find(&store, "yz"), ["xyz"]);
    assert_eq!(find(&store, "fé"), ["café"]);
    assert!(find(&store, "qq").is_empty());
}

#[test]
fn filters_combine() {
    let mut store = Store::in_memory().unwrap();
    store
        .add(&clip("draft one", Some("Firefox.exe"), NOW - DAY))
        .unwrap();
    store
        .add(&clip("draft two", Some("code.exe"), NOW - DAY))
        .unwrap();
    store
        .add(&clip("draft three", Some("firefox.exe"), NOW - 10 * DAY))
        .unwrap();
    let png = Capture {
        formats: vec![Format {
            name: "image/png".into(),
            data: b"not really a png".to_vec(),
        }],
        source_app: Some("firefox.exe".into()),
        at: NOW - DAY,
        origin: Origin::default(),
    };
    assert!(matches!(store.add(&png).unwrap(), Added::New(_)));

    assert_eq!(
        find(&store, "draft app:firefox"),
        ["draft three", "draft one"]
    );
    assert_eq!(find(&store, "draft app:firefox since:3d"), ["draft one"]);
    assert_eq!(find(&store, "app:firefox kind:image").len(), 1);
    assert_eq!(find(&store, "kind:text since:3d until:1h").len(), 2);
    assert_eq!(
        find(&store, "kind:text draft since:3d app:code"),
        ["draft two"]
    );
    assert!(find(&store, "kind:files").is_empty());
}

#[test]
fn filters_parse_to_fields() {
    let q = Query::parse("kind:image app:x since:2d until:2026-12-01 hi", NOW, 0).unwrap();
    assert_eq!(q.kind, Some(Kind::Image));
    assert_eq!(q.app.as_deref(), Some("x"));
    assert_eq!(q.after, Some(NOW - 2 * DAY));
    assert_eq!(q.before, Some(1_796_169_600_000));
    assert!(matches!(q.matching, Match::Plain(ref s) if s == "hi"));
    assert!(matches!(
        Query::parse("kind:nope", NOW, 0),
        Err(QueryError::Filter { .. })
    ));
    assert!(matches!(
        Query::parse("since:2026-02-30", NOW, 0),
        Err(QueryError::Filter { .. })
    ));
}

#[test]
fn filters_work_with_a_regex() {
    let store = store_with(&["abc 1", "abc 22"]);
    assert_eq!(find(&store, r"kind:text /abc\s\d\d/ since:1d"), ["abc 22"]);
}

#[test]
fn unknown_filter_is_text() {
    let store = store_with(&["see http://x now", "foo:bar", "other"]);
    assert_eq!(find(&store, "http://x"), ["see http://x now"]);
    assert_eq!(find(&store, "foo:bar"), ["foo:bar"]);
    assert_eq!(find(&store, "kind:"), Vec::<String>::new());
}

#[test]
fn deleted_and_expired_clips_are_not_found() {
    let mut store = Store::in_memory().unwrap();
    let a = match store.add(&clip("alpha unique", None, 1)).unwrap() {
        Added::New(id) => id,
        other => panic!("{other:?}"),
    };
    store.add(&clip("beta unique", None, 2)).unwrap();
    store.add(&clip("gamma unique", None, NOW)).unwrap();
    assert_eq!(find(&store, "unique").len(), 3);

    store.delete(&[a]).unwrap();
    assert_eq!(find(&store, "unique").len(), 2);
    assert!(find(&store, "alpha").is_empty());
    assert!(find(&store, "al").is_empty());

    let rule = Limits {
        max_clips: None,
        max_age_days: Some(1),
        ..Limits::default()
    };
    assert!(!store.expire(&rule, NOW).unwrap());
    assert_eq!(find(&store, "unique"), ["gamma unique"]);
    assert!(find(&store, "beta").is_empty());
    assert!(find(&store, "/beta/").is_empty());
}

#[test]
fn copying_again_keeps_one_hit() {
    let mut store = store_with(&["same text"]);
    store.add(&clip("same text", None, NOW)).unwrap();
    assert_eq!(find(&store, "same").len(), 1);
}

#[test]
fn a_changing_history_is_searched_like_its_list() {
    const WORDS: [&str; 4] = ["apple", "pear", "green pear", "fig"];
    const FILTERS: [&str; 5] = ["", "app:mail ", "is:kept ", "since:5h ", "until:5h "];
    let mut store = Store::in_memory().unwrap();
    store.set_search_budget(Duration::from_secs(600));
    let mut seed = 7u64;
    let mut below = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) as usize % n
    };
    for step in 0..600 {
        let list = store.recent(1000, None).unwrap();
        // The clock goes back now and then, so the times do not follow the list.
        let at = NOW - (below(10) * 3_600_000) as i64 - step as i64;
        match below(12) {
            0..=5 => {
                let text = format!("{} and {} {step}", WORDS[below(4)], WORDS[below(4)]);
                let app = ["mail", "browser"][below(2)];
                store.add(&clip(&text, Some(app), at)).unwrap();
            }
            _ if list.is_empty() => {}
            6 | 7 => {
                let again = &list[below(list.len())].preview;
                store.add(&clip(again, Some("mail"), at)).unwrap();
            }
            8 => store.touch(list[below(list.len())].id, at).unwrap(),
            9 => store.set_keep(&[list[below(list.len())].id], true).unwrap(),
            10 => {
                store.delete(&[list[below(list.len())].id]).unwrap();
            }
            _ => {
                store.delete_now(&[list[below(list.len())].id]).unwrap();
                while below(3) > 0 && store.compact(10).unwrap() != CleanUp::Done {}
            }
        }
        if step % 7 > 0 {
            continue;
        }
        let list = store.recent(1000, None).unwrap();
        for word in WORDS.into_iter().chain(["ea", "", "p*ar"]) {
            for filter in FILTERS {
                let q = Query::parse(&format!("{filter}{word}"), NOW, 0).unwrap();
                let fits = |r: &&Row| {
                    let kept = !filter.starts_with("is") || r.keep;
                    let of_app = !filter.starts_with("app")
                        || r.source_app.as_ref().unwrap().contains("mail");
                    let in_time = q.after.is_none_or(|after| r.used_at >= after)
                        && q.before.is_none_or(|before| r.used_at < before);
                    let has_word = match word {
                        "p*ar" => r.preview.contains("pear"),
                        word => r.preview.contains(word),
                    };
                    kept && of_app && in_time && has_word
                };
                // From a list that a few hits fill to one that takes all of them.
                for limit in [1, 3, 20, 1000] {
                    let expected: Vec<Row> =
                        list.iter().filter(fits).take(limit).cloned().collect();
                    let found = store.search_report(&q, limit as u32).unwrap();
                    assert!(!found.cut_short);
                    let what = format!("step {step}, {filter}{word}, {limit} rows");
                    assert_eq!(found.rows, expected, "{what}");
                }
            }
        }
    }
}

#[test]
fn a_common_word_with_a_rare_filter_keeps_to_the_time_budget() {
    let mut store = Store::in_memory().unwrap();
    for i in 0..3000 {
        store
            .add(&clip(&format!("word {i}"), Some("mail"), NOW + i))
            .unwrap();
    }
    let q = Query::parse("word app:none", NOW, 0).unwrap();
    store.set_search_budget(Duration::from_secs(600));
    let all = store.search_report(&q, 10).unwrap();
    assert!(all.rows.is_empty() && !all.cut_short);
    store.set_search_budget(Duration::ZERO);
    assert!(store.search_report(&q, 10).unwrap().cut_short);
    // What was found by then is shown.
    let q = Query::parse("word", NOW, 0).unwrap();
    let some = store.search_report(&q, 500).unwrap();
    assert!(some.cut_short && some.rows.len() < 500);
    assert!(
        some.rows
            .iter()
            .zip(store.recent(500, None).unwrap())
            .all(|(a, b)| *a == b)
    );
    // The limit is only for that search.
    assert_eq!(store.recent(3000, None).unwrap().len(), 3000);
}

fn files(uris: &str) -> Capture {
    let mut files = clip(uris, None, NOW);
    files.formats[0].name = "text/uri-list".into();
    files
}

// By the index, and by reading each clip.
fn finds(store: &Store, input: &str) -> bool {
    let q = |input: &str| {
        let q = Query::parse(input, NOW, 0).unwrap();
        !store.search(&q, 10).unwrap().is_empty()
    };
    let by_index = q(input);
    assert_eq!(q(&format!("{input} is:kept")), by_index, "{input}");
    by_index
}

fn kept(clip: &Capture) -> Store {
    let mut store = Store::in_memory().unwrap();
    store.set_search_budget(Duration::from_secs(60));
    let Added::New(id) = store.add(clip).unwrap() else {
        panic!("not new")
    };
    store.set_keep(&[id], true).unwrap();
    store
}

#[test]
fn copied_files_are_found_by_the_path_that_is_shown() {
    let store = kept(&files(
        "# made by an app\r\nfile:///C:/Users/Anna/My%20Gr%C3%B6%C3%9Fe.txt\r\n\
         file://server/share/Plan%20B.pdf\r\nfile:///Users/ben/re%CC%81sume%CC%81.doc\r\n",
    ));
    for input in [
        "my größe",
        r"C:\Users\Anna\My",
        r"users\anna",
        r"C:\Users\*",
        r"\\server\share\*.pdf",
        "/Users/ben",
        "résumé.doc",
        "/^C:.*txt$/",
        r"/^\\\\server/",
        "/doc$/",
        "c:",
    ] {
        assert!(finds(&store, input), "{input}");
    }
    // Not what only the address has, and nothing that lies in two files.
    for input in [
        "file", "%20", "C:/Users", "made by", "txt*plan", r"/txt\s/", "/^plan/",
    ] {
        assert!(!finds(&store, input), "{input}");
    }
}

#[test]
fn a_path_at_the_cut_is_left_out() {
    let line = |n: usize| format!("file:///a/{}\n", "x".repeat(n));
    let list = format!(
        "{}{}file:///a/cut.txt\n",
        line(1000),
        line(CUT - 1011 - 10 - 15)
    );
    let store = kept(&files(&list));
    assert!(!finds(&store, "/a/cu") && !finds(&store, "cu"));
    assert!(finds(&store, "/a/xxx"));
}

#[test]
fn a_space_stands_for_any_white_space() {
    for text in [
        "blue\ncar",
        "a blue \t\r\n car",
        "blue\u{a0}car",
        "\"blue\ncar\"",
    ] {
        let store = kept(&clip(text, None, NOW));
        for input in [
            "blue car",
            "blue\ncar",
            "e c",
            "BLUE  c",
            "b*e car",
            "blue c?r",
        ] {
            assert!(finds(&store, input), "{input:?} in {text:?}");
        }
        assert_eq!(finds(&store, "\"blue car\""), text.starts_with('"'));
        assert!(!finds(&store, "bluecar"));
        assert_eq!(finds(&store, "/blue car/"), text.is_empty());
    }
}

#[test]
fn it_does_not_matter_how_an_accent_is_stored() {
    for text in ["un café noir", "un cafe\u{301} noir"] {
        let mut store = kept(&clip_from(text, text, text));
        let id = store.recent(1, None).unwrap()[0].id;
        let group = store.group_at(&[text.to_string()]).unwrap();
        store.set_group(&[id], group).unwrap();
        for input in [
            "café",
            "cafe\u{301}",
            "CAFÉ n",
            "é",
            "é?n",
            "caf? noir",
            "/caf. noir$/",
            "/cafe\u{301} /",
            "window:café",
            "page:cafe\u{301}",
            "in:\"un cafe\u{301} noir\"",
            "in:\"un café noir\"",
        ] {
            assert!(finds(&store, input), "{input} in {text}");
        }
        assert!(!finds(&store, "cafe") && !finds(&store, "fe"));
    }
}

#[test]
fn a_nul_is_not_there_for_a_search() {
    let store = kept(&clip("ab\0cd\0", None, NOW));
    for input in ["abcd", "ab\0cd", "\0bc", "bc", "a*cd", "/^abcd$/"] {
        assert!(finds(&store, input), "{input:?}");
    }
}

#[test]
fn a_backslash_before_a_wildcard() {
    let store = store_with(&[r"C:\temp\a.txt", r"temp\b", "temp*", "a*b", "a\\b"]);
    for (input, found) in [
        // In a path it is a backslash.
        (r"C:\temp\*", vec![r"C:\temp\a.txt"]),
        (r"c:\*", vec![r"C:\temp\a.txt"]),
        (r"\a*", vec![r"C:\temp\a.txt"]),
        (r"\temp\?.txt", vec![r"C:\temp\a.txt"]),
        // Elsewhere it makes a letter of the wildcard,
        (r"temp\*", vec!["temp*"]),
        (r"a\*b", vec!["a*b"]),
        // and of a backslash.
        (r"temp\\*", vec![r"temp\b", r"C:\temp\a.txt"]),
        (r"a\\?", vec![r"a\b"]),
        (r"a\\\*", vec![]),
    ] {
        assert_eq!(find(&store, input), found, "{input}");
    }
}

#[test]
fn a_filter_waits_for_its_second_quote() {
    let mut store = store_with(&["one", "two"]);
    let two = store.recent(1, None).unwrap()[0].id;
    let group = store.group_at(&["tax papers 2026".to_string()]).unwrap();
    store.set_group(&[two], group).unwrap();
    for input in [
        "in:\"tax papers 2026",
        "in:\"tax papers 2026 ",
        "IN:\"Tax  papers\n2026\"",
        "two in:\"tax papers 2026",
        "in:\"tax papers 2026\" two",
    ] {
        assert_eq!(find(&store, input), ["two"], "{input:?}");
    }
    assert!(find(&store, "in:\"tax pap").is_empty());
    // Nothing is asked for yet.
    assert_eq!(find(&store, "in:\"").len(), 2);
    assert_eq!(find(&store, "one in:\"\""), ["one"]);
    // This is no filter.
    let store = store_with(&["say:\"hi there"]);
    assert_eq!(find(&store, "say:\"hi there").len(), 1);
}

#[test]
fn filters_ignore_capital_letters() {
    for (input, same) in [
        ("SINCE:3D", "since:3d"),
        ("until:2H", "until:2h"),
        ("since:1W", "since:1w"),
        ("since:Today", "since:today"),
    ] {
        let parse = |input| Query::parse(input, NOW, 0).unwrap();
        let (a, b) = (parse(input), parse(same));
        assert_eq!((a.after, a.before), (b.after, b.before), "{input}");
        assert!(a.after.or(a.before).is_some());
    }
}

#[test]
fn a_pasted_page_is_searched_by_its_beginning() {
    let page: String = (0..400).map(|i| format!("line {i} of it\n")).collect();
    let start: String = page.chars().take(600).collect();
    let mut other = start.clone();
    other.replace_range(500..501, "#");
    let store = kept(&clip(&format!("before {page} after"), None, NOW));
    assert!(finds(&store, &start) && !finds(&store, &other));
    assert!(finds(&store, &page));
    assert!(finds(&store, &format!("{page} and more")));
    assert!(finds(&store, &format!("before*{page}")));
    // As much as is looked at, of the letters with the largest pattern.
    let store = kept(&clip(&"ӁİΆ".repeat(500), None, NOW));
    assert!(finds(&store, &"ӂıά".repeat(500)));
}

#[test]
fn a_long_text_is_found_wherever_its_beginning_is() {
    let start = "the first forty letters are the same: ";
    let mut store = Store::in_memory().unwrap();
    for i in 0..700 {
        store
            .add(&clip(&format!("{start}{:04}", i % 350), Some("a"), NOW + i))
            .unwrap();
    }
    let q = |input: &str| Query::parse(input, NOW, 0).unwrap();
    store.set_search_budget(Duration::from_secs(60));
    assert_eq!(
        find(&store, &format!("{start}0007")),
        [format!("{start}0007")]
    );
    assert!(find(&store, &format!("{start}0351")).is_empty());
    let found = store.search_report(&q(&format!("{start}00")), 30).unwrap();
    let list: Vec<Row> = store.recent(1000, None).unwrap();
    let fits = |r: &&Row| r.preview.contains(": 00");
    let expected: Vec<Row> = list.iter().filter(fits).take(30).cloned().collect();
    assert_eq!(found.rows, expected);
    assert!(!found.cut_short);

    store.set_search_budget(Duration::ZERO);
    assert!(
        store
            .search_report(&q(&format!("{start}0")), 30)
            .unwrap()
            .cut_short
    );
}

// Links to one site and files in one folder begin with the same letters, and the
// one that a person pastes into the search is the one that they look for.
#[test]
fn a_link_is_found_among_very_many_that_begin_like_it() {
    let start = "https://github.com/some-company/some-product/issues/";
    let mut store = Store::in_memory().unwrap();
    for i in 0..12_000 {
        store
            .add(&clip(&format!("{start}{}", 100_000 + i), None, NOW + i))
            .unwrap();
    }
    for i in [3, 6_000, 11_990] {
        let link = format!("{start}{}", 100_000 + i);
        let q = Query::parse(&link, NOW, 0).unwrap();
        let found = store.search_report(&q, 100).unwrap();
        let rows: Vec<&str> = found.rows.iter().map(|r| r.preview.as_str()).collect();
        assert_eq!((rows, found.cut_short), (vec![link.as_str()], false));
    }
}

// The app reads with one connection and writes with another. A clip goes to the top
// when it is pasted, and it is in the history all the time.
#[test]
fn a_clip_that_moves_during_a_search_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    store.set_search_budget(Duration::from_secs(600));
    let mut ids = Vec::new();
    for i in 0..1000 {
        let word = if i % 50 == 0 { "needle" } else { "hay" };
        let added = store
            .add(&clip(&format!("{word} {i}"), None, NOW - 1000))
            .unwrap();
        if let (Added::New(id), "needle") = (added, word) {
            ids.push(id);
        }
    }
    let done = AtomicBool::new(false);
    let missed = std::thread::scope(|s| {
        s.spawn(|| {
            let mut writer = Store::open(&path).unwrap().store;
            while !done.load(Ordering::Relaxed) {
                for id in &ids {
                    writer.touch(*id, NOW).unwrap();
                }
            }
        });
        let mut missed = Vec::new();
        for (input, all) in [
            ("needle", ids.len()),
            ("needle until:today", ids.len()),
            ("/needle/ until:today", ids.len()),
            ("until:today", 1000),
        ] {
            let q = Query::parse(input, NOW, 0).unwrap();
            let short = (0..200)
                .filter(|_| store.search(&q, 2000).unwrap().len() != all)
                .count();
            missed.push((input, short));
        }
        done.store(true, Ordering::Relaxed);
        missed
    });
    assert!(missed.iter().all(|(_, n)| *n == 0), "{missed:?}");
}

#[test]
fn an_app_is_found_by_the_name_that_people_know() {
    let mut store = Store::in_memory().unwrap();
    store
        .add(&clip("one", Some("com.apple.mail"), NOW))
        .unwrap();
    store
        .add(&clip("two", Some("com.google.Chrome"), NOW))
        .unwrap();
    assert!(find(&store, "app:chrome") == ["two"] && find(&store, "app:Aperçu").is_empty());
    store.set_app_name("com.apple.mail", "Aperçu Mail").unwrap();
    store
        .set_app_name("com.google.Chrome", "Google Chrome")
        .unwrap();
    // The clips from before are found as well.
    assert_eq!(find(&store, "app:APERÇU"), ["one"]);
    assert_eq!(find(&store, "one app:\"aperçu m\""), ["one"]);
    assert_eq!(find(&store, "app:apple.mail"), ["one"]);
    assert_eq!(find(&store, "app:com."), ["two", "one"]);
    // The name is another one when the language of the system is.
    store.set_app_name("com.apple.mail", "Vorschau").unwrap();
    assert_eq!(find(&store, "app:vorschau"), ["one"]);
    assert!(find(&store, "app:aperçu").is_empty());

    let one = store.recent(2, None).unwrap()[1].id;
    store.delete_now(&[one]).unwrap();
    while store.compact(100).unwrap() != CleanUp::Done {}
    store
        .add(&clip("three", Some("com.apple.mail"), NOW))
        .unwrap();
    assert!(
        find(&store, "app:vorschau").is_empty(),
        "the name is still there"
    );
    assert_eq!(find(&store, "app:google"), ["two"]);
}

#[test]
fn the_clean_up_keeps_the_names_of_apps_that_have_clips() {
    let mut store = Store::in_memory().unwrap();
    for (text, id, name) in [("one", "org.a", "Letters"), ("two", "org.b", "Pictures")] {
        store.add(&clip(text, Some(id), NOW)).unwrap();
        store.set_app_name(id, name).unwrap();
    }
    let last = store.recent(1, None).unwrap()[0].id;
    store.delete_now(&[last]).unwrap();
    while store.compact(100).unwrap() != CleanUp::Done {}
    assert_eq!(find(&store, "app:letters"), ["one"]);
}

#[test]
#[ignore]
fn search_speed() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(&dir.path().join("speed.db")).unwrap().store;
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let words: Vec<String> = (0..5000)
        .map(|i| format!("w{:x}", i * 2654435761u64 % 99991))
        .collect();
    for i in 0..1000 {
        let n = if i % 20 == 0 { 100 * 1024 } else { 400 };
        let mut text = String::with_capacity(n + 16);
        while text.len() < n {
            text.push_str(&words[(next() % 5000) as usize]);
            text.push(' ');
        }
        store.add(&clip(&text, Some("bench"), NOW + i)).unwrap();
    }

    let median = |input: &str| {
        let q = Query::parse(input, NOW, 0).unwrap();
        let mut runs: Vec<u128> = (0..20)
            .map(|_| {
                let t = Instant::now();
                let _ = store.search(&q, 100).unwrap();
                t.elapsed().as_micros()
            })
            .collect();
        runs.sort();
        (runs[9] + runs[10]) / 2
    };
    println!("plain    {:>8} us", median("w1a2f"));
    println!("short    {:>8} us", median("w1"));
    println!("wildcard {:>8} us", median("w1a2*f"));
    println!("regex    {:>8} us", median("/w1a2\\w/"));
    println!("miss     {:>8} us", median("zzzzzz"));
}

#[test]
fn dates_start_at_the_users_midnight() {
    let q = Query::parse("since:2026-12-25 until:2026-12-25", NOW, 420).unwrap();
    assert_eq!(q.after, Some(1_798_131_600_000));
    assert_eq!(q.before, Some(1_798_218_000_000));
    let q = Query::parse("since:today", NOW, 420).unwrap();
    assert_eq!(q.after, Some(1_799_946_000_000));
    let q = Query::parse("since:today", NOW, -600).unwrap();
    assert_eq!(q.after, Some(1_799_920_800_000));
    let q = Query::parse("since:yesterday until:yesterday", NOW, 420).unwrap();
    assert_eq!(q.after, Some(1_799_946_000_000 - DAY));
    assert_eq!(q.before, Some(1_799_946_000_000));
}

#[test]
fn absurd_years_are_query_errors() {
    for input in [
        "since:99999999999-01-01",
        "until:10000-01-01",
        "since:0-01-01",
        "since:9223372036854775807-12-31",
        "until:9999999999999999999-1-1",
    ] {
        assert!(
            matches!(Query::parse(input, NOW, 0), Err(QueryError::Filter { .. })),
            "{input}"
        );
    }
    assert!(Query::parse("until:9999-12-31", NOW, 0).is_ok());
}

#[test]
fn short_and_long_queries_see_the_same_text() {
    let past = format!("{} zqk", "x".repeat(300_000));
    let near = format!("{} wvj", "x".repeat(1000));
    let store = store_with(&[&past, &near]);
    for q in ["zqk", "zq", "k", "/zqk/", "z*k"] {
        assert!(find(&store, q).is_empty(), "{q} reached past the prefix");
    }
    for q in ["wvj", "wv", "j", "/wvj/", "w*j"] {
        assert_eq!(find(&store, q).len(), 1, "{q}");
    }
}

fn hostile_store(clips: usize) -> Store {
    let mut store = Store::in_memory().unwrap();
    for i in 0..clips {
        let body = format!("{}{i}", "a".repeat(200_000));
        store.add(&clip(&body, None, NOW + i as i64)).unwrap();
    }
    store
}

#[test]
fn hostile_patterns_are_bounded() {
    let mut store = hostile_store(40);
    store.set_search_budget(Duration::from_millis(100));
    for pattern in [
        "/(a|aa|aaa|aaaa){1,1000}b/",
        "/(a|aa|aaa|aaaa){1,40}b/",
        "/(\\w+\\s*)+$b/",
    ] {
        let started = Instant::now();
        match Query::parse(pattern, NOW, 0) {
            Err(QueryError::Regex(_)) => {}
            Err(e) => panic!("{e}"),
            Ok(q) => {
                let found = store.search_report(&q, 10).unwrap();
                assert!(found.rows.is_empty());
            }
        }
        let took = started.elapsed();
        assert!(took.as_millis() < 1500, "{pattern} took {took:?}");
    }
}

#[test]
fn a_spent_budget_returns_what_was_found_and_says_so() {
    let mut store = store_with(&["abc 1", "abc 2", "abc 3"]);
    let q = Query::parse("/abc/", NOW, 0).unwrap();
    let all = store.search_report(&q, 10).unwrap();
    assert_eq!(all.rows.len(), 3);
    assert!(!all.cut_short);

    store.set_search_budget(Duration::ZERO);
    let cut = store.search_report(&q, 10).unwrap();
    assert!(cut.cut_short);
    assert!(cut.rows.len() < 3);
    // Indexed searches never scan, so time cannot cut them short.
    let plain = Query::parse("abc", NOW, 0).unwrap();
    assert!(!store.search_report(&plain, 10).unwrap().cut_short);
}

#[test]
fn scans_walk_the_seq_index_without_a_sorter() {
    let store = store_with(&["a"]);
    for input in ["/a/", "a*b", "ab", "kind:text since:1d app:x /a/"] {
        let q = Query::parse(input, NOW, 0).unwrap();
        let plan = store.explain_scan(&q).unwrap().join("\n");
        assert!(!plan.contains("TEMP B-TREE"), "{input}\n{plan}");
        assert!(plan.contains("clips_seq"), "{input}\n{plan}");
    }
}

// Text that keeps the regex engine's lazy automaton from settling, so that
// patterns that count letters are slow on every byte.
fn noise(len: usize) -> String {
    let mut seed = 1u64;
    let mut letter = || {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (b'a' + (seed >> 60) as u8 % 6) as char
    };
    (0..len).map(|_| letter()).collect()
}

#[test]
#[ignore]
fn hostile_timing() {
    let store = hostile_store(40);
    for pattern in [
        "/(a|aa|aaa|aaaa){1,40}b/",
        "/(a|aa|aaa|aaaa){1,200}b/",
        "/(\\w+\\s*)+$b/",
        "/\\w+\\d+b/",
        "/[a-f]*a[a-f]{200}z/",
        "/[a-f]*a[a-f]{3000}z/",
    ] {
        let Ok(q) = Query::parse(pattern, NOW, 0) else {
            println!("{pattern}: refused at parse");
            continue;
        };
        let t = Instant::now();
        let found = store.search_report(&q, 10).unwrap();
        println!("{pattern}: {:?} cut_short={}", t.elapsed(), found.cut_short);
    }

    let store = store_with(&[&noise(256 * KIB)]);
    for pattern in [
        "/[a-f]*a[a-f]{20}z/",
        "/[a-f]*a[a-f]{200}z/",
        "/[a-f]*a[a-f]{3000}z/",
    ] {
        let q = Query::parse(pattern, NOW, 0).unwrap();
        let t = Instant::now();
        let found = store.search_report(&q, 10).unwrap();
        println!(
            "noise {pattern}: {:?} cut_short={}",
            t.elapsed(),
            found.cut_short
        );
    }
}

const KIB: usize = 1024;
const CUT: usize = 256 * KIB;
// Places inside the text where a search in parts could start or end one.
const EDGES: [usize; 6] = [4 * KIB, 32 * KIB, 60 * KIB, 64 * KIB, 120 * KIB, 128 * KIB];

fn found(text: &str, pattern: &str) -> hoardling_core::Found {
    let mut store = store_with(&[text]);
    // These are about what matches, not how fast an unoptimised build is.
    store.set_search_budget(Duration::from_secs(60));
    let q = Query::parse(pattern, NOW, 0).unwrap();
    store.search_report(&q, 10).unwrap()
}

fn hit(text: &str, pattern: &str) -> bool {
    !found(text, pattern).rows.is_empty()
}

fn padded(before: usize, word: &str, after: usize) -> String {
    format!("{}{word}{}", "x".repeat(before), "x".repeat(after))
}

#[test]
fn start_anchors_and_boundaries_hold_anywhere_in_the_text() {
    for edge in EDGES {
        // The word is in the middle of a run of x, not at a start of anything.
        let text = padded(edge, "foo", 5000);
        for pattern in ["/^foo/", "/(?m)^foo/", r"/\Afoo/", r"/\bfoo/"] {
            assert!(!hit(&text, pattern), "{pattern} at {edge}");
        }
        assert!(hit(&text, r"/\Bfoo/"), "at {edge}");

        let text = format!("{}\nfoo{}", "x".repeat(edge - 1), "x".repeat(5000));
        for pattern in ["/(?m)^foo/", r"/\bfoo/"] {
            assert!(hit(&text, pattern), "{pattern} at {edge}");
        }
        for pattern in ["/^foo/", r"/\Afoo/", r"/\Bfoo/"] {
            assert!(!hit(&text, pattern), "{pattern} at {edge}");
        }
    }
}

#[test]
fn end_anchors_and_boundaries_hold_anywhere_in_the_text() {
    for edge in EDGES.into_iter().chain([CUT]) {
        let text = padded(edge - 3, "foo", 5000);
        for pattern in ["/foo$/", "/(?m)foo$/", r"/foo\z/", r"/foo\b/"] {
            assert!(!hit(&text, pattern), "{pattern} at {edge}");
        }
        assert!(hit(&text, r"/foo\B/"), "at {edge}");

        let text = format!("{}foo\n{}", "x".repeat(edge - 3), "x".repeat(5000));
        for pattern in ["/(?m)foo$/", r"/foo\b/"] {
            assert!(hit(&text, pattern), "{pattern} at {edge}");
        }
        for pattern in ["/foo$/", r"/foo\z/", r"/foo\B/"] {
            assert!(!hit(&text, pattern), "{pattern} at {edge}");
        }
    }
}

#[test]
fn text_that_really_ends_at_the_cut_has_an_end_there() {
    let exact = padded(CUT - 3, "foo", 0);
    for pattern in ["/foo$/", r"/foo\z/", r"/foo\b/"] {
        assert!(hit(&exact, pattern), "{pattern}");
    }
    assert!(!hit(&exact, r"/foo\B/"));
}

#[test]
fn a_character_split_by_the_cut_is_still_seen() {
    for tail in ["é", "語", "𝒳"] {
        for before in 1..tail.len() {
            let text = format!("{}fo{tail}", "x".repeat(CUT - 2 - before));
            assert!(!hit(&text, r"/fo\b/"), "{tail} split after {before}");
            assert!(hit(&text, r"/fo\B/"), "{tail} split after {before}");
        }
    }
}

#[test]
fn a_match_can_be_as_long_as_the_text() {
    let text = format!("{}foo{}bar", "x".repeat(1000), "y".repeat(200 * KIB));
    for pattern in ["/foo.*bar/", "/^x+foo.*bar$/", "foo*bar"] {
        assert!(hit(&text, pattern), "{pattern}");
    }
    assert!(!hit(&text, "/foo.*baz/"));
}

#[test]
fn a_slow_clip_does_not_hide_the_ones_after_it() {
    let mut store = store_with(&["abz", &noise(128 * KIB)]);
    let q = Query::parse("/[a-f]*a[a-f]{20}z|^abz$/", NOW, 0).unwrap();
    // Which times are too short for the long clip depends on the computer and on what
    // else it does. So this goes from too short to more than enough, several times.
    let times = (0..20).flat_map(|_| (0..14).map(|n| Duration::from_micros(500 << n)));
    let is_left_behind = |time| {
        store.set_search_budget(time);
        let report = store.search_report(&q, 10).unwrap();
        report.cut_short && report.rows.len() == 1 && report.rows[0].preview == "abz"
    };
    assert!(times.into_iter().any(is_left_behind));
}

#[test]
fn text_past_the_cut_that_was_not_searched_is_reported() {
    let long = padded(CUT + 10, "needle", 0);
    for query in ["/needle/", "need*e", "dl", "needle"] {
        let report = found(&long, query);
        assert!(report.rows.is_empty(), "{query}");
        assert!(report.cut_short, "{query}");

        let report = found("hello", query);
        assert!(!report.cut_short, "{query} in a short clip");

        // Found in the part that is searched, so nothing was lost.
        let report = found(&padded(10, "needle", CUT), query);
        assert_eq!(report.rows.len(), 1, "{query}");
        assert!(!report.cut_short, "{query} before the cut");
    }
    assert!(!found(&long, "").cut_short);
}

#[test]
fn only_clips_the_search_asked_about_count_as_cut() {
    let mut store = Store::in_memory().unwrap();
    let long = padded(CUT + 10, "needle", 0);
    store.add(&clip(&long, Some("old"), NOW - 5 * DAY)).unwrap();
    store.add(&clip("needle one", Some("new"), NOW)).unwrap();
    store.add(&clip("needle two", Some("new"), NOW)).unwrap();
    let mut picture = clip("", Some("new"), NOW);
    picture.formats[0].name = "image/png".into();
    picture.formats[0].data = vec![1; 2 * CUT];
    store.add(&picture).unwrap();
    store.set_search_budget(Duration::from_secs(60));

    for word in ["needle", "/needle/"] {
        let cut = |filters: &str, limit| {
            let q = Query::parse(&format!("{word} {filters}"), NOW, 0).unwrap();
            store.search_report(&q, limit).unwrap().cut_short
        };
        assert!(cut("", 10), "{word}");
        assert!(cut("app:old", 10), "{word}");
        assert!(cut("until:4d kind:text", 10), "{word}");
        assert!(!cut("app:new", 10), "{word}");
        assert!(!cut("since:1d", 10), "{word}");
        // Two newer clips fill the list before the long one is reached.
        assert!(!cut("", 2), "{word}");
    }
}

fn clip_from(text: &str, window: &str, page: &str) -> Capture {
    Capture {
        origin: Origin {
            window_title: Some(window.into()),
            page_address: Some(page.into()),
        },
        ..clip(text, Some("Проводник.exe"), NOW)
    }
}

#[test]
fn is_kept_filters() {
    let mut store = store_with(&["one", "two", "three", "is:odd"]);
    let ids: Vec<_> = store.recent(10, None).unwrap();
    let id = |name: &str| ids.iter().find(|r| r.preview == name).unwrap().id;
    store.set_keep(&[id("one")], true).unwrap();
    store.set_pin(&[id("three")], Some(Pin::Bottom)).unwrap();
    assert_eq!(find(&store, "is:kept"), ["three", "one"]);
    assert_eq!(find(&store, "IS:Kept thr"), ["three"]);
    assert_eq!(find(&store, "is:kept /o/"), ["one"]);
    // Anything else after "is:" is ordinary text.
    assert_eq!(find(&store, "is:odd"), ["is:odd"]);
    assert!(find(&store, "is:pinned").is_empty());
}

#[test]
fn window_filter_ignores_case_in_cyrillic() {
    let mut store = Store::in_memory().unwrap();
    store
        .add(&clip_from(
            "one",
            "Входящие — Почта",
            "https://a.example/Путь",
        ))
        .unwrap();
    store
        .add(&clip_from("two", "ΟΔΥΣΣΕΑΣ 100%", "https://b.example/x_y"))
        .unwrap();
    store
        .add(&clip_from("three", "DİYARBAKIR", "https://c.example/xzy"))
        .unwrap();
    for (query, expected) in [
        ("window:ПОЧТА", "one"),
        ("window:\"входящие — п\"", "one"),
        ("window:οδυσσεας", "two"),
        ("window:Οδυσσεασ", "two"),
        ("window:100%", "two"),
        ("window:diyarbakır", "three"),
        ("window:diyarbakir", "three"),
        ("page:ПУТЬ", "one"),
        ("page:B.EXAMPLE", "two"),
        ("page:x_y", "two"),
        ("window:почта page:a.ex o", "one"),
    ] {
        assert_eq!(find(&store, query), [expected], "{query}");
    }
    assert_eq!(find(&store, "app:ПРОВОД").len(), 3);
    for query in ["window:0_", "page:почта", "window:%%"] {
        assert!(find(&store, query).is_empty(), "{query}");
    }
    store.add(&clip("no origin", None, NOW)).unwrap();
    assert!(find(&store, "window:o page:o app:o").is_empty());
}

#[test]
fn since_accepts_a_time() {
    let q = Query::parse("since:2026-12-25T14:30 until:2026-12-25T15:00", NOW, 420).unwrap();
    let midnight = 1_798_131_600_000;
    let hour = 3_600_000;
    assert_eq!(q.after, Some(midnight + 14 * hour + hour / 2));
    assert_eq!(q.before, Some(midnight + 15 * hour));
    let q = Query::parse("since:2026-12-25t00:00", NOW, 420).unwrap();
    assert_eq!(q.after, Some(midnight));
    for bad in [
        "since:2026-12-25T24:00",
        "since:2026-12-25T14:60",
        "since:2026-12-25T14",
        "since:2026-12-25T",
        "since:2026-12-25T-1:00",
        "since:2026-13-25T14:30",
        "since:T14:30",
        "until:2026-12-25T1:2:3",
    ] {
        assert!(
            matches!(Query::parse(bad, NOW, 0), Err(QueryError::Filter { .. })),
            "{bad}"
        );
    }
}

#[test]
fn letters_match_in_every_case() {
    let store = store_with(&["Входящие", "ΟΔΥΣΣΕΑΣ", "İstanbul", "ISPARTA", "ılık çay"]);
    for (word, queries) in [
        ("Входящие", ["ВХОДЯЩИЕ", "вх", "вход*ИЕ", "/ВХОД/"]),
        ("ΟΔΥΣΣΕΑΣ", ["οδυσσεας", "ας", "οδ*ας", "/εας/"]),
        ("İstanbul", ["istanbul", "ıSTANBUL", "ist*UL", "İSTANBUL"]),
        ("ISPARTA", ["ısparta", "isparta", "İSP*ta", "ıSPA"]),
        ("ılık çay", ["ILIK", "ilik", "İL", "ıl*ÇAY"]),
    ] {
        for query in queries {
            assert_eq!(find(&store, query), [word], "{query}");
        }
    }
}

#[test]
fn an_empty_filter_does_not_panic() {
    let mut store = store_with(&["one"]);
    store.add(&clip("two", Some("app"), NOW)).unwrap();
    let mut q = Query::parse("", NOW, 0).unwrap();
    q.app = Some(String::new());
    assert_eq!(store.search(&q, 10).unwrap().len(), 1);
}

#[test]
fn filters_inside_a_pattern_belong_to_it() {
    let store = store_with(&["/x in:y z", "see in:y/ app:q", "other"]);
    assert_eq!(find(&store, "/x in:y/"), ["/x in:y z"]);
    assert_eq!(find(&store, "  /in:y. app:q/ "), ["see in:y/ app:q"]);
    let q = Query::parse("/x in:y window:z/", NOW, 0).unwrap();
    assert_eq!((q.group, q.window), (None, None));
    // Outside the slashes they are filters as before.
    assert_eq!(find(&store, "/x/ kind:text"), ["/x in:y z"]);
    assert!(find(&store, "kind:image /x/").is_empty());
}

#[test]
fn a_filter_alone_keeps_to_the_time_budget() {
    let mut store = Store::in_memory().unwrap();
    for i in 0..2000 {
        store
            .add(&clip_from(&format!("clip {i}"), "a", "b"))
            .unwrap();
    }
    let filters = ["app:none", "window:none", "page:none", "window:none /x/"];
    store.set_search_budget(std::time::Duration::from_secs(60));
    for input in filters {
        let q = Query::parse(input, NOW, 0).unwrap();
        let found = store.search_report(&q, 10).unwrap();
        assert!(found.rows.is_empty() && !found.cut_short, "{input}");
    }
    assert_eq!(find(&store, "window:A page:B").len(), 100);

    store.set_search_budget(std::time::Duration::ZERO);
    for input in filters {
        let q = Query::parse(input, NOW, 0).unwrap();
        assert!(store.search_report(&q, 10).unwrap().cut_short, "{input}");
    }
    // The limit is only for that search. What follows has all the time it needs.
    assert_eq!(store.recent(2000, None).unwrap().len(), 2000);
    assert_eq!(find(&store, "clip 1999").len(), 1);
}

#[test]
fn kept_clips_are_found_through_their_own_index() {
    let store = store_with(&["a"]);
    let q = Query::parse("is:kept", NOW, 0).unwrap();
    let plan = store.explain_scan(&q).unwrap().join("\n");
    assert!(plan.contains("clips_kept"), "{plan}");
    assert!(!plan.contains("TEMP B-TREE"), "{plan}");
}

#[test]
fn debug_output_hides_where_a_clip_came_from() {
    let mut store = Store::in_memory().unwrap();
    let copied = clip_from("one", "Inbox", "https://a.example/");
    let Added::New(id) = store.add(&copied).unwrap() else {
        panic!("not new")
    };
    let details = store.details(id).unwrap().unwrap();
    assert_eq!(details.origin, copied.origin);
    for shown in [format!("{details:?}"), format!("{copied:?}")] {
        assert!(shown.contains("Origin"), "{shown}");
        assert!(!shown.contains("Inbox"), "{shown}");
        assert!(!shown.contains("a.example"), "{shown}");
    }
}
