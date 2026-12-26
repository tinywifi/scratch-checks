use hoardling_core::{
    Added, Capture, ClipId, Format, FormatSize, Kind, Limits, Origin, Pin, Store,
};
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

fn clip(name: &str, data: &[u8], at: i64) -> Capture {
    Capture {
        formats: vec![Format {
            name: name.into(),
            data: data.to_vec(),
        }],
        source_app: None,
        at,
        origin: Origin::default(),
    }
}

fn add(store: &mut Store, clip: &Capture) -> ClipId {
    match store.add(clip).unwrap() {
        Added::New(id) => id,
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn usage_counts_the_list_and_names_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let none = Limits::default();
    assert_eq!(store.usage(&none, 0).unwrap().by_kind, []);

    add(&mut store, &clip("text/plain", b"four", 1));
    let kept = add(&mut store, &clip("text/plain", b"twelve bytes", 2));
    store.set_keep(&[kept], true).unwrap();
    let pinned = add(&mut store, &clip("image/png", &[7; 1000], 3));
    store.set_pin(&[pinned], Some(Pin::Top)).unwrap();
    add(&mut store, &clip("image/png", &[8; 200], 4));
    let deleted = add(&mut store, &clip("text/plain", b"deleted", 5));
    store.delete(&[deleted]).unwrap();

    let limits = Limits {
        max_total_bytes: Some(203),
        ..Limits::default()
    };
    let usage = store.usage(&limits, 10).unwrap();
    let named = usage.path.unwrap().canonicalize().unwrap();
    assert_eq!(named, path.canonicalize().unwrap());
    assert_eq!(usage.clips, 4);
    assert_eq!(usage.by_kind, [(Kind::Text, 2, 16), (Kind::Image, 2, 1200)]);
    assert_eq!((usage.limited_bytes, usage.over_limit), (204, 1));
    let on_disk: u64 = ["clips.db", "clips.db-wal"]
        .map(|name| fs::metadata(dir.path().join(name)).unwrap().len())
        .iter()
        .sum();
    assert_eq!(usage.file_bytes, on_disk);
}

#[test]
fn a_history_in_memory_has_no_file() {
    let usage = Store::in_memory().unwrap().usage(&Limits::default(), 0);
    let usage = usage.unwrap();
    assert_eq!((usage.path, usage.file_bytes, usage.clips), (None, 0, 0));
}

#[test]
fn the_largest_clips_come_first() {
    let mut store = Store::in_memory().unwrap();
    let mut ids = Vec::new();
    for bytes in [30, 500, 20, 400, 600] {
        ids.push(add(&mut store, &clip("image/png", &vec![1; bytes], 1)));
    }
    store.set_keep(&[ids[1]], true).unwrap();
    store.delete(&[ids[4]]).unwrap();
    let largest = store.largest(3).unwrap();
    let sizes: Vec<u64> = largest.iter().map(|r| r.size).collect();
    assert_eq!(sizes, [500, 400, 30]);
}

#[test]
fn each_format_has_its_size_also_those_from_before_the_cleaning() {
    let mut store = Store::in_memory().unwrap();
    let mut copied = clip("text/html", b"<b>a  b</b>", 1);
    copied.formats.push(Format {
        name: "text/plain".into(),
        data: b"a  b".to_vec(),
    });
    let Added::New(id) = store.add_cleaned(&copied, "a b").unwrap() else {
        panic!("not new")
    };
    let size = |name: &str, bytes, original| FormatSize {
        name: name.into(),
        bytes,
        original,
    };
    let sizes = store.format_sizes(id).unwrap();
    assert_eq!(
        sizes,
        [
            size("text/plain", 3, false),
            size("text/html", 11, true),
            size("text/plain", 4, true)
        ]
    );
    let all: u64 = sizes.iter().map(|s| s.bytes).sum();
    assert_eq!(store.row(id).unwrap().unwrap().size, all);
    store.delete(&[id]).unwrap();
    assert_eq!(store.format_sizes(id).unwrap(), []);
}

// Overwrites every page that holds only the data of a large format.
fn wipe_data(path: &Path) {
    let side = rusqlite::Connection::open(path).unwrap();
    let sql = "SELECT pageno FROM dbstat WHERE name = 'formats' AND pagetype = 'overflow'";
    let pages: Vec<i64> = side
        .prepare(sql)
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    drop(side);
    assert!(pages.len() > 200);
    let mut file = OpenOptions::new().write(true).open(path).unwrap();
    for page in pages {
        file.seek(SeekFrom::Start((page as u64 - 1) * 4096))
            .unwrap();
        file.write_all(&[0; 4096]).unwrap();
    }
}

#[test]
fn format_sizes_do_not_read_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let id = add(&mut store, &clip("image/png", &[7; 1 << 20], 1));
    drop(store);
    wipe_data(&path);
    let store = Store::open(&path).unwrap().store;
    assert!(store.formats(id).is_err());
    assert_eq!(store.format_sizes(id).unwrap()[0].bytes, 1 << 20);
}
