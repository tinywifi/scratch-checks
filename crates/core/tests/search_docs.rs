//! Runs every example in docs/search.md. The page may show an example only in
//! a table whose header is known here, so that none goes untested.

use hoardling_core::{
    Added, Capture, ClipId, Format, Found, Origin, Pin, Query, QueryError, Store,
};
use std::collections::{BTreeMap, BTreeSet};

const PAGE: &str = include_str!("../../../docs/search.md");

const SEARCH: &[&str] = &["you type", "finds", "does not find"];
const MEANING: &[&str] = &["this means", "you type", "finds", "does not find"];
const FILTER: &[&str] = &["filter", "you type", "finds", "does not find"];
const CLIPS: &[&str] = &[
    "clip",
    "what was copied",
    "title",
    "app",
    "group",
    "marked",
    "window title",
    "page address",
    "last used",
];
const FILES: &[&str] = &["you type", "finds the file", "not the file"];
const MESSAGE: &[&str] = &["you type", "gets a message about"];
const TEXT_LIMIT: &[&str] = &["KB of text before the word", "found"];
const SIZE_LIMIT: &[&str] = &["size of the copy in MB", "kept in the history"];

// The only code a sentence may hold. Each must also be part of an example.
const SIGNS: &[&str] = &["*", "?", "\\", "\\*", "\\?", "\\\\", "/", "^", "$"];

struct Table<'a> {
    line: usize,
    header: Vec<&'a str>,
    rows: Vec<(usize, Vec<String>)>,
}

fn cells(line: &str, number: usize) -> Vec<String> {
    let inner = line
        .strip_prefix('|')
        .and_then(|l| l.strip_suffix('|'))
        .unwrap_or_else(|| panic!("line {number}: a table line starts and ends with |"));
    inner
        .replace("\\|", "\0")
        .split('|')
        .map(|c| c.trim().replace('\0', "|"))
        .collect()
}

// Splits the page into its tables and the lines around them.
fn read_page() -> (Vec<Table<'static>>, Vec<(usize, String)>) {
    let mut tables: Vec<Table> = Vec::new();
    let mut prose = Vec::new();
    let mut lines = PAGE.lines().enumerate().map(|(i, l)| (i + 1, l)).peekable();
    while let Some((number, line)) = lines.next() {
        if !line.starts_with('|') {
            prose.push((number, line.to_string()));
            continue;
        }
        let header = line.trim_matches('|').split('|').map(str::trim).collect();
        let dashes = lines.next().map(|(_, l)| l).unwrap_or_default();
        assert!(
            dashes.contains("---") && dashes.chars().all(|c| "|-: ".contains(c)),
            "line {number}: a table needs a line of dashes under its header"
        );
        let mut rows = Vec::new();
        while let Some((n, row)) = lines.next_if(|(_, l)| l.starts_with('|')) {
            rows.push((n, cells(row, n)));
        }
        assert!(!rows.is_empty(), "line {number}: empty table");
        tables.push(Table {
            line: number,
            header,
            rows,
        });
    }
    (tables, prose)
}

// The code spans of a cell, which may hold nothing but them and commas.
fn spans(cell: &str, line: usize) -> Vec<String> {
    let parts: Vec<&str> = cell.split('`').collect();
    assert!(parts.len() % 2 == 1, "line {line}: unclosed ` in {cell}");
    let mut found = Vec::new();
    for (i, part) in parts.iter().enumerate() {
        if i % 2 == 1 {
            found.push(part.replace('⏎', "\n"));
        } else {
            let between = i > 0 && i + 1 < parts.len();
            let ok = part.trim() == if between { "," } else { "" };
            assert!(ok, "line {line}: cannot read the cell {cell}");
        }
    }
    found
}

fn one_span(cell: &str, line: usize) -> String {
    let mut found = spans(cell, line);
    assert_eq!(found.len(), 1, "line {line}: one example in {cell}");
    found.remove(0)
}

// Returns the signs a sentence holds.
fn check_prose(text: &str, line: usize) -> Vec<String> {
    assert!(
        !text.starts_with("    ") && !text.starts_with('\t') && !text.contains("```"),
        "line {line}: code blocks are not tested"
    );
    assert!(
        !text.contains(['"', '“', '”', '|', '<', '~']),
        "line {line}: an example outside a table is not tested"
    );
    let parts: Vec<&str> = text.split('`').collect();
    assert!(parts.len() % 2 == 1, "line {line}: unclosed `");
    parts
        .iter()
        .skip(1)
        .step_by(2)
        .map(|sign| {
            assert!(
                SIGNS.contains(sign),
                "line {line}: `{sign}` belongs in a table"
            );
            sign.to_string()
        })
        .collect()
}

// Reads a moment the way the search does, in UTC.
fn moment(text: &str) -> i64 {
    let q = Query::parse(&format!("since:{}", text.replace(' ', "T")), 0, 0);
    q.ok()
        .and_then(|q| q.after)
        .unwrap_or_else(|| panic!("not a time: {text}"))
}

fn now() -> i64 {
    assert!(
        PAGE.contains("25 December 2026 at 15:00"),
        "the page must say when its examples are searched"
    );
    moment("2026-12-25 15:00")
}

fn copy(format: &str, data: Vec<u8>, at: i64) -> Capture {
    Capture {
        formats: vec![Format {
            name: format.into(),
            data,
        }],
        source_app: None,
        at,
        origin: Origin::default(),
    }
}

fn add(store: &mut Store, capture: &Capture) -> ClipId {
    match store.add(capture).unwrap() {
        Added::New(id) => id,
        other => panic!("{other:?}"),
    }
}

// Clips are told apart by id: two texts can look the same in the list.
fn found(store: &Store, input: &str, line: usize) -> Vec<ClipId> {
    let report = report(store, input, line);
    assert!(!report.cut_short, "line {line}: {input:?} may miss a match");
    report.rows.into_iter().map(|r| r.id).collect()
}

fn report(store: &Store, input: &str, line: usize) -> Found {
    let q = Query::parse(input, now(), 0).unwrap_or_else(|e| panic!("line {line}: {input:?}: {e}"));
    store.search_report(&q, 100).unwrap()
}

// The address under which a system copies a file.
fn address(path: &str) -> Vec<u8> {
    let encode = |b: u8| match b {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'.' | b'/' | b':' => char::from(b).to_string(),
        b'\\' => "/".to_string(),
        b => format!("%{b:02X}"),
    };
    let start = match path.as_bytes() {
        [b'\\', b'\\', ..] => "file:",
        [b'/', ..] => "file://",
        _ => "file:///",
    };
    format!(
        "{start}{}\r\n",
        path.bytes().map(encode).collect::<String>()
    )
    .into_bytes()
}

fn run_search(row: &[String], line: usize, is_files: bool) {
    let input = one_span(&row[0], line);
    let finds = spans(&row[1], line);
    let misses = spans(&row[2], line);
    assert!(!finds.is_empty() || !misses.is_empty(), "line {line}");
    let mut store = Store::in_memory().unwrap();
    store.set_search_budget(std::time::Duration::from_secs(60));
    let mut want = BTreeSet::new();
    for (i, text) in finds.iter().chain(&misses).enumerate() {
        let copied = if is_files {
            copy("text/uri-list", address(text), i as i64)
        } else {
            copy("text/plain", text.clone().into_bytes(), i as i64)
        };
        let id = add(&mut store, &copied);
        if i < finds.len() {
            want.insert(id.0);
        }
    }
    let got: BTreeSet<_> = found(&store, &input, line).iter().map(|id| id.0).collect();
    assert_eq!(got, want, "line {line}: {input:?}");
}

// The store of the example clips, and the name behind each id.
fn example_clips(table: &Table) -> (Store, BTreeMap<i64, String>) {
    let mut store = Store::in_memory().unwrap();
    store.set_search_budget(std::time::Duration::from_secs(60));
    let mut names = BTreeMap::new();
    for (line, row) in &table.rows {
        let [name, text, title, app, group, marked, window, page, used] = &row[..] else {
            panic!("line {line}: wrong number of cells");
        };
        let at = moment(used);
        let mut capture = match text.as_str() {
            "(a picture)" => copy("image/png", b"not really a png".to_vec(), at),
            "(a file)" => copy("text/uri-list", b"file:///C:/papers/list.xlsx".to_vec(), at),
            "(a drawing)" => copy("application/x-drawing", b"shapes".to_vec(), at),
            _ => copy("text/plain", text.clone().into_bytes(), at),
        };
        let given = |s: &String| (!s.is_empty()).then(|| s.clone());
        let mac = app.strip_suffix(')').and_then(|app| app.split_once(" ("));
        capture.source_app = Some(match mac {
            Some((id, name)) => {
                store.set_app_name(id, name).unwrap();
                id.to_string()
            }
            None => app.clone(),
        });
        capture.origin = Origin {
            window_title: given(window),
            page_address: given(page),
        };
        let id = add(&mut store, &capture);
        store.set_title(id, given(title).as_deref()).unwrap();
        if !group.is_empty() {
            let path: Vec<String> = group.split('/').map(str::to_string).collect();
            let group = store.group_at(&path).unwrap();
            store.set_group(&[id], group).unwrap();
        }
        match marked.as_str() {
            "" => {}
            "kept" => store.set_keep(&[id], true).unwrap(),
            "pinned" => store.set_pin(&[id], Some(Pin::Top)).unwrap(),
            other => panic!("line {line}: unknown mark {other}"),
        }
        names.insert(id.0, name.clone());
    }
    (store, names)
}

fn run_message(row: &[String], line: usize) {
    let input = one_span(&row[0], line);
    match (Query::parse(&input, now(), 0), row[1].as_str()) {
        (Err(QueryError::Regex(_)), "the pattern") => {}
        (Err(QueryError::Filter { name, .. }), about) if about == name => {}
        (other, about) => panic!("line {line}: {input:?} should be about {about}: {other:?}"),
    }
}

fn yes(cell: &str, line: usize) -> bool {
    match cell {
        "yes" => true,
        "no" => false,
        _ => panic!("line {line}: yes or no, not {cell}"),
    }
}

fn run_text_limit(row: &[String], line: usize) {
    let kb: usize = row[0].parse().unwrap();
    let mut store = Store::in_memory().unwrap();
    store.set_search_budget(std::time::Duration::from_secs(60));
    let text = format!("{} needle", "x".repeat(kb * 1024));
    add(&mut store, &copy("text/plain", text.into_bytes(), 0));
    // Long words, short words and patterns take different ways through the search.
    for input in ["needle", "ne", "need*e", "/needle/", "/^x.*needle$/"] {
        let report = report(&store, input, line);
        let found = yes(&row[1], line);
        assert_eq!(!report.rows.is_empty(), found, "line {line}: {input}");
        // The search does not keep it to itself that there is more text than it looked at.
        assert_eq!(report.cut_short, !found, "line {line}: {input}");
    }
}

fn run_size_limit(row: &[String], line: usize) {
    let mb: usize = row[0].parse().unwrap();
    let mut store = Store::in_memory().unwrap();
    let added = store
        .add(&copy("text/plain", vec![b'x'; mb * 1024 * 1024], 0))
        .unwrap();
    let kept = !matches!(added, Added::TooLarge);
    assert_eq!(kept, yes(&row[1], line), "line {line}: {added:?}");
}

#[test]
fn documented_examples_match() {
    let (tables, prose) = read_page();
    let mut signs = Vec::new();
    let mut examples = String::new();
    let mut filters = BTreeSet::new();
    let mut clips = None;
    for (line, text) in &prose {
        signs.extend(check_prose(text, *line));
    }
    for table in &tables {
        let header = table.header.as_slice();
        if header == CLIPS {
            assert!(clips.is_none(), "line {}: one table of clips", table.line);
            clips = Some(example_clips(table));
            continue;
        }
        for (line, row) in &table.rows {
            let line = *line;
            assert_eq!(
                row.len(),
                header.len(),
                "line {line}: wrong number of cells"
            );
            examples.extend(row.iter().map(String::as_str));
            if header == SEARCH {
                run_search(row, line, false);
            } else if header == FILES {
                run_search(row, line, true);
            } else if header == MEANING {
                signs.extend(check_prose(&row[0], line));
                run_search(&row[1..], line, false);
            } else if header == FILTER {
                signs.extend(check_prose(&row[0], line));
                let (store, names) = clips.as_ref().expect("the clips come first");
                let input = one_span(&row[1], line);
                let got: BTreeSet<String> = found(store, &input, line)
                    .iter()
                    .map(|id| names[&id.0].clone())
                    .collect();
                let listed = |cell| -> BTreeSet<String> {
                    let listed: BTreeSet<String> = spans(cell, line).into_iter().collect();
                    for name in &listed {
                        assert!(names.values().any(|n| n == name), "line {line}: {name}");
                    }
                    listed
                };
                assert_eq!(got, listed(&row[2]), "line {line}: {input:?}");
                assert!(got.is_disjoint(&listed(&row[3])), "line {line}: {input:?}");
                filters.extend(
                    input
                        .split_whitespace()
                        .filter_map(|word| word.split_once(':'))
                        .map(|(name, _)| name.to_lowercase()),
                );
            } else if header == MESSAGE {
                run_message(row, line);
            } else if header == TEXT_LIMIT {
                run_text_limit(row, line);
            } else if header == SIZE_LIMIT {
                run_size_limit(row, line);
            } else {
                panic!("line {}: unknown table {header:?}", table.line);
            }
        }
    }
    for sign in signs {
        assert!(examples.contains(&sign), "`{sign}` has no example");
    }
    let all = [
        "app", "in", "is", "kind", "page", "since", "until", "window",
    ];
    assert_eq!(filters, BTreeSet::from(all.map(str::to_string)));
}
