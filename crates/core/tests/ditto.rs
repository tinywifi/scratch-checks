use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(feature = "store")]
use std::time::Instant;
use std::time::{Duration, SystemTime};

#[cfg(feature = "store")]
use hoardling_core::Store;
use hoardling_core::ditto::{self, DittoError};
use hoardling_core::{Format, Incoming, Skipped};
use rusqlite::{Connection, params};
use tempfile::TempDir;

// The tables and indexes the reader meets, as Ditto 3.25.113 creates them.
const SCHEMA: &str = "
    PRAGMA encoding = 'UTF-16le';
    CREATE TABLE Main(lID INTEGER PRIMARY KEY AUTOINCREMENT, lDate INTEGER, mText TEXT,
        lShortCut INTEGER, lDontAutoDelete INTEGER, CRC INTEGER, bIsGroup INTEGER,
        lParentID INTEGER, QuickPasteText TEXT, clipOrder REAL, clipGroupOrder REAL,
        globalShortCut INTEGER, lastPasteDate INTEGER, stickyClipOrder REAL,
        stickyClipGroupOrder REAL, MoveToGroupShortCut INTEGER,
        GlobalMoveToGroupShortCut INTEGER);
    CREATE TABLE Data(lID INTEGER PRIMARY KEY AUTOINCREMENT, lParentID INTEGER,
        strClipBoardFormat TEXT, ooData BLOB);
    CREATE TABLE Types(lID INTEGER PRIMARY KEY AUTOINCREMENT, TypeText TEXT);
    CREATE INDEX Data_ParentId_Format ON Data(lParentID COLLATE BINARY ASC,
        strClipBoardFormat COLLATE NOCASE ASC);
    CREATE INDEX Main_ParentId ON Main(lParentID DESC);";

struct Sample {
    // Closed before its folder is removed, which Windows insists on.
    db: Connection,
    folder: TempDir,
}

impl Sample {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let db = Connection::open(folder.path().join("Ditto.db")).unwrap();
        db.execute_batch(SCHEMA).unwrap();
        Self { db, folder }
    }

    fn path(&self) -> PathBuf {
        self.folder.path().join("Ditto.db")
    }

    fn clip(&self, label: &str, formats: &[(&str, &[u8])]) -> i64 {
        add_clip(&self.db, label, formats)
    }

    fn text(&self, text: &str) -> i64 {
        self.clip(text, &[("CF_UNICODETEXT", &utf16(text))])
    }

    fn group(&self, name: &str, parent: i64) -> i64 {
        self.db
            .execute(
                "INSERT INTO Main(lDate, mText, lDontAutoDelete, bIsGroup, lParentID)
                 VALUES (1700000000, ?1, 1700000000, 1, ?2)",
                params![name, parent],
            )
            .unwrap();
        self.db.last_insert_rowid()
    }

    fn set(&self, id: i64, column: &str, value: impl rusqlite::ToSql) {
        let sql = format!("UPDATE Main SET {column} = ?1 WHERE lID = ?2");
        self.db.execute(&sql, params![value, id]).unwrap();
    }

    fn read(&self) -> (Vec<Incoming>, Vec<Skipped>) {
        read(&self.path())
    }

    fn only(&self) -> Incoming {
        let (mut clips, skipped) = self.read();
        assert_eq!(skipped, []);
        assert_eq!(clips.len(), 1);
        clips.remove(0)
    }
}

fn add_clip(db: &Connection, label: &str, formats: &[(&str, &[u8])]) -> i64 {
    db.execute(
        "INSERT INTO Main(lDate, mText, lShortCut, lDontAutoDelete, CRC, bIsGroup, lParentID,
             QuickPasteText, clipOrder, clipGroupOrder)
         VALUES (1700000000, ?1, 0, 0, 0, 0, -1, '', 1.0, 0.0)",
        [label],
    )
    .unwrap();
    let id = db.last_insert_rowid();
    for (name, data) in formats {
        db.execute(
            "INSERT INTO Data(lParentID, strClipBoardFormat, ooData) VALUES (?1, ?2, ?3)",
            params![id, name, data],
        )
        .unwrap();
    }
    id
}

fn read(path: &Path) -> (Vec<Incoming>, Vec<Skipped>) {
    let mut db = ditto::open(path).unwrap();
    let mut clips = Vec::new();
    let mut skipped = Vec::new();
    db.clips(|next| {
        match next {
            Ok(clip) => clips.push(clip),
            Err(skip) => skipped.push(skip),
        }
        true
    })
    .unwrap();
    (clips, skipped)
}

fn refusal(bytes: &[u8]) -> DittoError {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("Ditto.db");
    fs::write(&path, bytes).unwrap();
    ditto::open(&path).unwrap_err()
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16()
        .chain(Some(0))
        .flat_map(u16::to_le_bytes)
        .collect()
}

fn format(name: &str, data: &[u8]) -> Format {
    Format {
        name: name.to_string(),
        data: data.to_vec(),
    }
}

// One row of 24-bit pixels, given as red, green, blue.
fn dib(pixels: &[[u8; 3]]) -> Vec<u8> {
    let mut d = Vec::new();
    d.extend(40u32.to_le_bytes());
    d.extend((pixels.len() as i32).to_le_bytes());
    d.extend(1i32.to_le_bytes());
    d.extend(1u16.to_le_bytes());
    d.extend(24u16.to_le_bytes());
    d.extend([0; 24]);
    for [r, g, b] in pixels {
        d.extend([b, g, r]);
    }
    d.resize(40 + (pixels.len() * 3).next_multiple_of(4), 0);
    d
}

fn pixels(png: &[u8]) -> Vec<u8> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut out = vec![0; reader.output_buffer_size().unwrap()];
    let frame = reader.next_frame(&mut out).unwrap();
    out.truncate(frame.buffer_size());
    out
}

fn html(fragment: &str) -> Vec<u8> {
    let before = "<html><body><!--StartFragment-->";
    let after = "<!--EndFragment--></body></html>";
    let start = 105 + before.len();
    let end = start + fragment.len();
    format!(
        "Version:0.9\r\nStartHTML:0000000105\r\nEndHTML:{:010}\r\nStartFragment:{start:010}\r\n\
         EndFragment:{end:010}\r\n{before}{fragment}{after}\0",
        end + after.len(),
    )
    .into_bytes()
}

fn file_drop(paths: &[&str]) -> Vec<u8> {
    let mut d = Vec::new();
    d.extend(20u32.to_le_bytes());
    d.extend([0; 12]);
    d.extend(u32::MAX.to_le_bytes());
    paths.iter().for_each(|p| d.extend(utf16(p)));
    d.extend([0, 0]);
    d
}

fn listing(folder: &Path) -> Vec<(String, Vec<u8>, SystemTime)> {
    let mut files: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let changed = entry.metadata().unwrap().modified().unwrap();
            let name = entry.file_name().into_string().unwrap();
            // SQLite keeps this one locked on Windows, and nothing reads it here.
            let data = if name.ends_with("-shm") {
                Vec::new()
            } else {
                fs::read(entry.path()).unwrap()
            };
            (name, data, changed)
        })
        .collect();
    files.sort();
    files
}

#[test]
fn reads_a_database_written_by_ditto() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ditto-3.25.113.sqlite");
    assert_eq!(ditto::open(&path).unwrap().len(), 9);
    let (clips, skipped) = read(&path);
    assert_eq!(skipped, []);
    assert_eq!(clips.len(), 9);

    let text = |i: usize| clips[i].capture.text().unwrap();
    assert_eq!(text(0), "Probe one: café naïve ö – 日本 😀 end");
    assert_eq!(clips[0].capture.at, 1_798_141_699_000);
    assert_eq!(
        text(1),
        "line A\r\nline B with tab\there\r\n\r\nline D after blank"
    );
    assert_eq!(
        clips[2].capture.formats,
        [format(
            "text/html",
            b"<p>probe <b>bold</b> <i>italic</i> <a href=\"http://example.invalid/\">link</a></p>"
        )]
    );
    assert_eq!(clips[3].capture.formats[0].name, "text/rtf");
    assert!(clips[3].capture.formats[0].data.starts_with(b"{\\rtf1"));
    assert!(clips[3].capture.formats[0].data.ends_with(b"}"));
    assert_eq!(clips[4].capture.preview(), "Image 16x16");
    assert_eq!(
        clips[5].capture.formats,
        [format(
            "text/uri-list",
            b"file:///C:/probe/files/alpha.txt\r\nfile:///C:/probe/files/beta.txt"
        )]
    );
    let names: Vec<_> = clips[6].capture.formats.iter().map(|f| &f.name).collect();
    assert_eq!(names, ["text/html", "text/plain", "text/rtf"]);
    assert_eq!(text(7), "registered formats marker");
    assert_eq!(clips[7].capture.formats[0].name, "image/png");
    assert_eq!(text(8).chars().count(), 106_890);

    let kept: Vec<_> = clips.iter().map(|c| c.keep).collect();
    assert_eq!(kept.iter().filter(|k| **k).count(), 1);
    assert!(kept[0]);
    for (i, clip) in clips.iter().enumerate() {
        let group: &[&str] = if i == 7 { &["ProbeGroupA"] } else { &[] };
        assert_eq!(clip.group, group);
        assert_eq!(clip.title, None);
        assert_eq!(clip.capture.source_app, None);
    }
}

#[test]
fn converts_every_format() {
    let s = Sample::new();
    s.clip(
        "both",
        &[
            ("CF_UNICODETEXT", &utf16("naïve 😀")),
            ("CF_TEXT", b"na\xEFve ??\0"),
            ("HTML Format", &html("<b>é</b>")),
            ("Rich Text Format", b"{\\rtf1 x}\0"),
            ("CF_DIB", &dib(&[[255, 0, 0], [1, 2, 3]])),
            (
                "CF_HDROP",
                &file_drop(&["C:\\a b\\é.txt", "\\\\srv\\share\\x"]),
            ),
            ("Biff12", b"\x01\x00\x02\x00"),
        ],
    );
    let mut formats = s.only().capture.formats;
    let png = formats.iter().position(|f| f.name == "image/png").unwrap();
    assert_eq!(pixels(&formats.remove(png).data), [255, 0, 0, 1, 2, 3]);
    formats.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(
        formats,
        [
            format("text/html", "<b>é</b>".as_bytes()),
            format("text/plain", "naïve 😀".as_bytes()),
            format("text/rtf", b"{\\rtf1 x}"),
            format(
                "text/uri-list",
                b"file:///C:/a%20b/%C3%A9.txt\r\nfile://srv/share/x"
            ),
            format("win:Biff12", b"\x01\x00\x02\x00"),
        ]
    );
}

#[test]
fn old_text_is_used_only_without_unicode_text() {
    let s = Sample::new();
    s.clip("a", &[("CF_TEXT", b"plain\0")]);
    s.clip("b", &[("CF_TEXT", b"5 \x80 \x96 caf\xE9\0")]);
    s.clip("c", &[("CF_TEXT", "日本\0".as_bytes())]);
    s.clip(
        "d",
        &[("CF_TEXT", b"wrong\0"), ("CF_UNICODETEXT", &utf16("d"))],
    );
    let (clips, skipped) = s.read();
    assert_eq!(skipped, []);
    let texts: Vec<_> = clips.iter().map(|c| c.capture.text().unwrap()).collect();
    assert_eq!(texts, ["plain", "5 € – café", "日本", "d"]);
    assert!(clips.iter().all(|c| c.capture.formats.len() == 1));
}

#[test]
fn a_damaged_picture_falls_back_to_the_other_one() {
    let s = Sample::new();
    s.clip(
        "two",
        &[("CF_DIB", &dib(&[[7, 8, 9]])), ("PNG", b"not one")],
    );
    let (clips, skipped) = s.read();
    assert_eq!(clips[0].capture.formats.len(), 1);
    assert_eq!(pixels(&clips[0].capture.formats[0].data), [7, 8, 9]);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].what, "PNG in \"two\"");
}

#[test]
fn groups_nest_and_broken_ones_lose_nothing() {
    let s = Sample::new();
    let work = s.group("Work", -1);
    let mail = s.group("Mail", work);
    let orphan = s.group("Orphan", 9999);
    let own_parent = s.group("Self", 0);
    s.set(own_parent, "lParentID", own_parent);
    let left = s.group("Left", 0);
    let right = s.group("Right", left);
    s.set(left, "lParentID", right);
    let not_a_group = s.text("top");
    for parent in [mail, orphan, own_parent, left, 9999, not_a_group] {
        let id = s.text("in a group");
        s.set(id, "lParentID", parent);
    }
    let (clips, skipped) = s.read();
    assert_eq!(skipped, []);
    let groups: Vec<_> = clips.iter().map(|c| c.group.join("/")).collect();
    assert_eq!(
        groups,
        ["", "Work/Mail", "Orphan", "Self", "Right/Left", "", ""]
    );
    assert_eq!(ditto::open(&s.path()).unwrap().len(), 7);
}

#[test]
fn a_clip_in_too_many_groups_is_not_put_into_another_one() {
    let s = Sample::new();
    let mut parent = -1;
    for level in 1..=65 {
        parent = s.group(&format!("level {level}"), parent);
        if level >= 64 {
            let id = s.text(&format!("in level {level}"));
            s.set(id, "lParentID", parent);
        }
    }
    let (clips, skipped) = s.read();
    assert_eq!(clips.len(), 1);
    assert_eq!(
        (clips[0].group.len(), clips[0].group[0].as_str()),
        (64, "level 1")
    );
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].why, "it is in too many groups inside each other");
}

#[test]
fn keeps_dates_and_never_delete_marks() {
    let s = Sample::new();
    let dated = s.text("dated");
    s.set(dated, "lDate", 1_234_567_890);
    let kept = s.text("kept");
    s.set(kept, "lDontAutoDelete", 1_798_141_745);
    let unmarked = s.text("unmarked");
    s.set(unmarked, "lDontAutoDelete", None::<i64>);
    let (clips, _) = s.read();
    assert_eq!(clips[0].capture.at, 1_234_567_890_000);
    let kept: Vec<_> = clips.iter().map(|c| c.keep).collect();
    assert_eq!(kept, [false, true, false]);
}

#[test]
fn a_clip_without_a_usable_date_gets_the_date_of_the_file() {
    let s = Sample::new();
    for date in [None, Some(0), Some(-5), Some(i64::MAX)] {
        let id = s.text("undated");
        s.set(id, "lDate", date);
    }
    let changed = fs::metadata(s.path()).unwrap().modified().unwrap();
    let changed = changed.duration_since(SystemTime::UNIX_EPOCH).unwrap();
    let clips = s.read().0;
    assert_eq!(clips.len(), 4);
    for clip in clips {
        assert_eq!(clip.capture.at, changed.as_millis() as i64);
    }
}

#[test]
fn only_a_title_somebody_typed_is_a_title() {
    let long = "word ".repeat(300);
    let first: String = long.chars().take(500).collect();
    let drop = file_drop(&["C:\\a.txt"]);
    let s = Sample::new();
    s.clip(&first, &[("CF_UNICODETEXT", &utf16(&long))]);
    s.clip("CF_DIB", &[("CF_DIB", &dib(&[[1, 1, 1]]))]);
    s.clip("Copied File - C:\\a.txt", &[("CF_HDROP", &drop)]);
    s.clip("Router login", &[("CF_UNICODETEXT", &utf16("hunter2"))]);
    s.clip("Floor plan", &[("CF_DIB", &dib(&[[1, 1, 1]]))]);
    let tagged = s.text("192.0.2.1");
    s.set(tagged, "QuickPasteText", "office printer");
    let titles: Vec<_> = s.read().0.into_iter().map(|c| c.title).collect();
    let titles: Vec<_> = titles.iter().map(Option::as_deref).collect();
    assert_eq!(
        titles,
        [
            None,
            None,
            None,
            Some("Router login"),
            Some("Floor plan"),
            Some("office printer")
        ]
    );
}

// Ditto cuts its label after 500 UTF-16 units, which can split an emoji.
#[test]
fn a_label_cut_inside_a_character_is_read() {
    let text = format!("{}😀 and more", "x".repeat(499));
    let s = Sample::new();
    s.text(&text);
    let mut cut = utf16(&text);
    cut.truncate(1000);
    s.db.execute("UPDATE Main SET mText = CAST(?1 AS TEXT)", [&cut])
        .unwrap();
    let clip = s.only();
    assert_eq!(clip.capture.text(), Some(text.as_str()));
    assert_eq!(clip.title, None);
}

#[test]
fn a_clip_with_nothing_usable_is_skipped_with_a_reason() {
    let s = Sample::new();
    s.clip("no formats", &[]);
    s.clip("empty\r\n text", &[("CF_UNICODETEXT", &[0, 0])]);
    s.clip("bad picture", &[("CF_DIB", &[1, 2, 3])]);
    s.clip("bad files", &[("CF_HDROP", &[0; 20])]);
    s.clip(&"long ".repeat(100), &[("HTML Format", b"Version:0.9")]);
    let null = s.clip("null", &[("Custom", b"x")]);
    s.db.execute("UPDATE Data SET ooData = NULL WHERE lParentID = ?1", [null])
        .unwrap();
    s.text("fine");
    let (clips, skipped) = s.read();
    assert_eq!(clips.len(), 1);
    let what: Vec<_> = skipped.iter().map(|s| s.what.as_str()).collect();
    assert_eq!(
        what[..4],
        ["no formats", "empty text", "bad picture", "bad files"]
    );
    assert!(what[4].starts_with("long long") && what[4].chars().count() <= 61);
    assert_eq!(what[5], "null");
    assert_eq!(what.len(), 6);
    assert!(
        skipped
            .iter()
            .all(|s| !s.why.is_empty() && s.why.len() < 60)
    );
}

#[test]
fn a_huge_format_is_skipped_and_the_rest_of_the_clip_stays() {
    let s = Sample::new();
    let id = s.text("big");
    s.db.execute(
        "INSERT INTO Data(lParentID, strClipBoardFormat, ooData) VALUES (?1, 'Huge', zeroblob(?2))",
        params![id, (64 << 20) + 1],
    )
    .unwrap();
    let (clips, skipped) = s.read();
    assert_eq!(clips[0].capture.formats, [format("text/plain", b"big")]);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].what, "Huge in \"big\"");
    assert_eq!(skipped[0].why, "it is too large");
}

// The largest clip the store takes is 64 MB, and text matters most.
#[test]
fn a_clip_is_filled_up_to_what_the_store_takes() {
    let s = Sample::new();
    let id = s.clip("full", &[]);
    for name in ["A", "B", "C"] {
        s.db.execute(
            "INSERT INTO Data(lParentID, strClipBoardFormat, ooData)
             VALUES (?1, ?2, zeroblob(30 << 20))",
            params![id, name],
        )
        .unwrap();
    }
    s.db.execute(
        "INSERT INTO Data(lParentID, strClipBoardFormat, ooData)
         VALUES (?1, 'CF_UNICODETEXT', ?2)",
        params![id, utf16("full")],
    )
    .unwrap();
    let (clips, skipped) = s.read();
    let names: Vec<_> = clips[0].capture.formats.iter().map(|f| &f.name).collect();
    assert_eq!(names, ["text/plain", "win:A", "win:B"]);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].what, "C in \"full\"");
}

#[test]
fn a_clip_has_a_limited_number_of_formats() {
    let s = Sample::new();
    let names: Vec<String> = (0..300).map(|n| format!("Format {n}")).collect();
    let formats: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"x"[..])).collect();
    s.clip("many", &formats);
    let (clips, skipped) = s.read();
    assert_eq!(clips[0].capture.formats.len(), 256);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].what, "other formats in \"many\"");
}

#[test]
fn a_format_name_longer_than_windows_allows_is_skipped() {
    let s = Sample::new();
    let longest = "n".repeat(255);
    let formats: [(&str, &[u8]); 3] = [(&longest, b"x"), (&"n".repeat(256), b"x"), ("", b"x")];
    s.clip("names", &formats);
    let (clips, skipped) = s.read();
    assert_eq!(
        clips[0].capture.formats,
        [format(&format!("win:{longest}"), b"x")]
    );
    let what: Vec<_> = skipped.iter().map(|s| s.what.as_str()).collect();
    assert_eq!(what, ["a format in \"names\"", "a format in \"names\""]);
}

// Columns with these names hide SQLite's own row number.
#[test]
fn columns_named_after_the_row_number_change_nothing() {
    let s = Sample::new();
    s.db.execute_batch(
        "DROP TABLE Data;
         CREATE TABLE Data(lID INTEGER PRIMARY KEY, lParentID INTEGER,
             strClipBoardFormat TEXT, ooData BLOB, rowid INTEGER DEFAULT 2,
             _rowid_ INTEGER DEFAULT 2, oid INTEGER DEFAULT 2);",
    )
    .unwrap();
    s.clip("right", &[("Custom", b"right")]);
    s.db.execute_batch(
        "INSERT INTO Data(lParentID, strClipBoardFormat, ooData)
         VALUES (99, 'Huge', zeroblob((128 << 20) + 1));",
    )
    .unwrap();
    assert_eq!(s.only().capture.formats, [format("win:Custom", b"right")]);
}

// Here the id itself lies, and points at a row that is far too large.
#[test]
fn the_size_limit_holds_for_the_data_that_is_loaded() {
    let s = Sample::new();
    s.db.execute_batch(
        "DROP TABLE Data;
         CREATE TABLE Data(lID INTEGER, lParentID INTEGER, strClipBoardFormat TEXT, ooData BLOB);",
    )
    .unwrap();
    s.clip("lie", &[("Custom", b"small")]);
    s.db.execute_batch(
        "UPDATE Data SET lID = 2;
         INSERT INTO Data(lParentID, strClipBoardFormat, ooData)
         VALUES (99, 'Huge', zeroblob((64 << 20) + 1));",
    )
    .unwrap();
    let (clips, skipped) = s.read();
    assert_eq!(clips, []);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].why, "it is too large");
}

#[test]
fn data_left_behind_by_a_deleted_clip_is_ignored() {
    let s = Sample::new();
    let gone = s.text("gone");
    s.text("here");
    s.db.execute("DELETE FROM Main WHERE lID = ?1", [gone])
        .unwrap();
    assert_eq!(s.only().capture.text(), Some("here"));
}

#[test]
fn stops_when_told_to() {
    let s = Sample::new();
    s.clip("nothing", &[]);
    s.text("one");
    s.text("two");
    let mut db = ditto::open(&s.path()).unwrap();
    for stop_after in 1..=2 {
        let mut calls = 0;
        db.clips(|_| {
            calls += 1;
            calls < stop_after
        })
        .unwrap();
        assert_eq!(calls, stop_after);
    }
}

// The store takes the clips this way when it imports.
fn import(
    feed: impl FnOnce(&mut dyn FnMut(Result<Incoming, Skipped>) -> bool) -> Result<(), DittoError>,
    store: &mut dyn FnMut(&Incoming) -> Result<(), &'static str>,
) -> (usize, Option<&'static str>, Result<(), DittoError>) {
    let mut calls = 0;
    let mut failed = None;
    let fed = feed(&mut |next| {
        calls += 1;
        failed = next.ok().and_then(|clip| store(&clip).err());
        failed.is_none()
    });
    (calls, failed, fed)
}

#[test]
fn a_read_error_half_way_reaches_the_caller() {
    let s = Sample::new();
    // Without a primary key an id can point at a row that doesn't exist.
    s.db.execute_batch(
        "DROP TABLE Data;
         CREATE TABLE Data(lID INTEGER, lParentID INTEGER, strClipBoardFormat TEXT, ooData BLOB);",
    )
    .unwrap();
    for text in ["one", "two", "three", "four"] {
        s.text(text);
    }
    s.db.execute_batch("UPDATE Data SET lID = rowid; UPDATE Data SET lID = 99 WHERE lID = 3;")
        .unwrap();
    let mut db = ditto::open(&s.path()).unwrap();
    let (calls, failed, fed) = import(|each| db.clips(each), &mut |_| Ok(()));
    assert_eq!((calls, failed), (2, None));
    assert!(matches!(fed, Err(DittoError::Damaged(_))), "{fed:?}");
}

#[test]
fn stops_when_the_store_fails() {
    let s = Sample::new();
    for text in ["one", "two", "three"] {
        s.text(text);
    }
    let mut db = ditto::open(&s.path()).unwrap();
    let mut full = |clip: &Incoming| match clip.capture.text() {
        Some("two") => Err("disk full"),
        _ => Ok(()),
    };
    let (calls, failed, fed) = import(|each| db.clips(each), &mut full);
    assert_eq!((calls, failed), (2, Some("disk full")));
    assert!(fed.is_ok());
}

#[test]
fn refuses_what_is_not_a_ditto_database() {
    assert!(matches!(refusal(b""), DittoError::NotDitto));
    assert!(matches!(refusal(b"SQLite for"), DittoError::NotDitto));
    let page = "<p>Just a long text file.</p>\n".repeat(1024);
    assert!(matches!(refusal(page.as_bytes()), DittoError::NotDitto));

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("other.db");
    let other = Connection::open(&path).unwrap();
    other
        .execute_batch("CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT);")
        .unwrap();
    assert!(matches!(ditto::open(&path), Err(DittoError::NotDitto)));
    // A view of that name is somebody else's design, not a table to read.
    other
        .execute_batch(
            "CREATE VIEW Main AS SELECT id AS lID FROM notes; CREATE TABLE Data(lID INTEGER);",
        )
        .unwrap();
    assert!(matches!(ditto::open(&path), Err(DittoError::NotDitto)));

    let s = Sample::new();
    s.text("x");
    s.db.execute_batch(
        "ALTER TABLE Data RENAME TO Hidden; CREATE VIEW Data AS SELECT * FROM Hidden",
    )
    .unwrap();
    assert!(matches!(ditto::open(&s.path()), Err(DittoError::NotDitto)));
}

#[test]
fn refuses_an_encrypted_database() {
    // Whole pages of noise, which is what an encrypted SQLite file looks like.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut noise = Vec::new();
    while noise.len() < 8192 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        noise.extend(state.to_le_bytes());
    }
    assert!(matches!(refusal(&noise), DittoError::Encrypted));
    assert!(matches!(refusal(&noise[..5000]), DittoError::NotDitto));
}

#[test]
fn refuses_tables_it_does_not_know() {
    for (table, column) in [("Main", "lDontAutoDelete"), ("Data", "ooData")] {
        let s = Sample::new();
        s.text("x");
        s.db.execute_batch(&format!(
            "ALTER TABLE {table} RENAME COLUMN {column} TO somethingElse"
        ))
        .unwrap();
        assert!(matches!(
            ditto::open(&s.path()),
            Err(DittoError::UnknownVersion)
        ));
    }
}

// A formula in a table can be made to take hours, so none is worked out. These
// end with an error instead.
#[test]
fn formulas_in_the_tables_are_not_worked_out() {
    for more in [
        "CREATE TABLE More(a INTEGER CHECK (a > 0)); INSERT INTO More VALUES (0);",
        "CREATE TABLE More(a INTEGER, b INTEGER AS (a));
         INSERT INTO More(a) VALUES (-9223372036854775808);
         PRAGMA writable_schema = ON;
         UPDATE sqlite_schema SET sql = replace(sql, 'AS (a)', 'AS (abs(a))');",
        // The kind of a table is not always written in small letters.
        "CREATE TABLE More(a INTEGER, b INTEGER AS (a));
         INSERT INTO More(a) VALUES (-9223372036854775808);
         PRAGMA writable_schema = ON;
         UPDATE sqlite_schema SET sql = replace(sql, 'AS (a)', 'AS (abs(a))');
         UPDATE sqlite_schema SET type = 'TABLE' WHERE name = 'More';",
        // Whoever asks for the columns of this one has the view worked out.
        "CREATE VIRTUAL TABLE More USING rtree(id, low, high);
         DROP TABLE More_node;
         CREATE VIEW More_node AS SELECT abs(-9223372036854775808) AS nodeno, 1 AS data;",
    ] {
        let s = Sample::new();
        s.text("x");
        s.db.execute_batch(&format!("PRAGMA ignore_check_constraints = ON; {more}"))
            .unwrap();
        assert_eq!(s.read().0.len(), 1, "{more}");
    }
    for table in ["Main", "Data"] {
        let s = Sample::new();
        s.text("x");
        s.db.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN more INTEGER AS (abs(lID))"
        ))
        .unwrap();
        let refused = ditto::open(&s.path());
        assert!(matches!(refused, Err(DittoError::UnknownVersion)));
    }
}

#[test]
fn a_database_without_quick_paste_text_still_opens() {
    let s = Sample::new();
    s.text("x");
    s.db.execute_batch("ALTER TABLE Main DROP COLUMN QuickPasteText")
        .unwrap();
    assert_eq!(s.only().title, None);
}

#[test]
fn a_cut_off_or_scrambled_file_is_damaged() {
    let s = Sample::new();
    for n in 0..200 {
        s.text(&format!("clip {n} {}", "text ".repeat(50)));
    }
    let whole = fs::read(s.path()).unwrap();
    for len in [50, 4096, whole.len() / 2, whole.len() - 1000] {
        let error = refusal(&whole[..len]);
        assert!(matches!(error, DittoError::Damaged(_)), "{len}: {error:?}");
    }
    let mut scrambled = whole;
    let middle = scrambled.len() / 2 / 4096 * 4096;
    scrambled[middle..middle + 4096].fill(0xFF);
    assert!(matches!(refusal(&scrambled), DittoError::Damaged(_)));
}

#[test]
fn a_missing_file_is_an_io_error() {
    let folder = tempfile::tempdir().unwrap();
    let error = ditto::open(&folder.path().join("Ditto.db")).unwrap_err();
    assert!(matches!(error, DittoError::Io(e) if e.kind() == ErrorKind::NotFound));
    assert!(ditto::open(folder.path()).is_err());
}

#[test]
fn leaves_the_original_alone() {
    let s = Sample::new();
    s.text("one");
    let before = listing(s.folder.path());
    assert_eq!(before.len(), 1);
    assert_eq!(s.read().0.len(), 1);
    assert!(listing(s.folder.path()) == before);
}

#[test]
fn reads_clips_that_are_still_in_the_write_ahead_log() {
    let s = Sample::new();
    s.db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;")
        .unwrap();
    s.text("only in the log");
    let before = listing(s.folder.path());
    assert!(before.iter().any(|f| f.0 == "Ditto.db-wal"));
    assert_eq!(s.only().capture.text(), Some("only in the log"));
    assert!(listing(s.folder.path()) == before);
}

// What is on disk when Ditto is stopped half way through saving.
#[test]
fn undoes_an_unfinished_save_in_the_copy_only() {
    let s = Sample::new();
    for n in 0..50 {
        s.text(&format!("saved {n}"));
    }
    s.db.execute_batch("PRAGMA cache_size = 1; BEGIN").unwrap();
    s.db.execute("UPDATE Main SET mText = 'half', lDate = 1", [])
        .unwrap();
    s.db.execute("UPDATE Data SET ooData = zeroblob(9000)", [])
        .unwrap();
    let crashed = tempfile::tempdir().unwrap();
    for name in ["Ditto.db", "Ditto.db-journal"] {
        let data = fs::read(s.folder.path().join(name)).unwrap();
        fs::write(crashed.path().join(name), data).unwrap();
    }
    let before = listing(crashed.path());
    let (clips, skipped) = read(&crashed.path().join("Ditto.db"));
    assert_eq!(skipped, []);
    assert_eq!(clips.len(), 50);
    assert_eq!(clips[49].capture.text(), Some("saved 49"));
    assert_eq!(clips[49].capture.at, 1_700_000_000_000);
    assert!(listing(crashed.path()) == before);
}

// Each save rewrites every clip, so a copy that mixes two saves shows.
#[test]
fn a_copy_taken_while_ditto_saves_is_whole_or_refused() {
    const CLIPS: usize = 200;
    let text = |round: u32| utf16(&format!("{round:08} ").repeat(1000));
    for mode in ["DELETE", "WAL"] {
        let s = Sample::new();
        s.db.pragma_update(None, "journal_mode", mode).unwrap();
        for _ in 0..CLIPS {
            s.clip("", &[("CF_UNICODETEXT", &text(0))]);
        }
        let path = s.path();
        let done = AtomicBool::new(false);
        let read_some = || {
            let mut copies = 0;
            for _ in 0..20 {
                if copies == 3 {
                    break;
                }
                let mut db = match ditto::open(&path) {
                    Ok(db) => db,
                    Err(DittoError::Io(e)) if e.kind() == ErrorKind::ResourceBusy => continue,
                    Err(e) => return Err(format!("{mode}: {e:?}")),
                };
                let mut rounds = Vec::new();
                db.clips(|next| {
                    rounds.push(next.map(|c| c.capture.text().unwrap()[..8].to_string()));
                    true
                })
                .unwrap();
                if rounds.len() != CLIPS || rounds.iter().any(|r| r.is_err() || *r != rounds[0]) {
                    return Err(format!("{mode}: a mix of saves"));
                }
                copies += 1;
            }
            Ok(copies)
        };
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                let db = Connection::open(&path).unwrap();
                db.busy_timeout(Duration::from_secs(10)).unwrap();
                for round in 1.. {
                    if done.load(Ordering::Relaxed) {
                        break;
                    }
                    db.execute("UPDATE Data SET ooData = ?1", [text(round)])
                        .unwrap();
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
            let result = read_some();
            done.store(true, Ordering::Relaxed);
            result
        });
        assert!(
            result.as_ref().is_ok_and(|copies| *copies > 0),
            "{result:?}"
        );
        assert_eq!(s.read().0.len(), CLIPS);
    }
}

// Runs again in its own process, so that the temporary folder belongs to this
// test alone.
#[test]
fn the_private_copy_is_closed_to_others_and_always_removed() {
    const NAME: &str = "the_private_copy_is_closed_to_others_and_always_removed";
    const FOLDER: &str = "HOARDLING_TEST_TEMP";
    let Some(temp) = std::env::var_os(FOLDER).map(PathBuf::from) else {
        let base = tempfile::tempdir().unwrap();
        let temp = base.path().join("Temp");
        fs::create_dir(&temp).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env("TMPDIR", &temp)
            .env("LOCALAPPDATA", base.path())
            .env(FOLDER, &temp)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        return;
    };

    let work = tempfile::tempdir_in(temp.parent().unwrap()).unwrap();
    let path = work.path().join("Ditto.db");
    let held = || fs::read_dir(&temp).unwrap().count();
    let s = Connection::open(&path).unwrap();
    s.execute_batch(SCHEMA).unwrap();
    for n in 0..100 {
        add_clip(&s, "x", &[("CF_UNICODETEXT", &utf16(&format!("clip {n}")))]);
    }

    let mut db = ditto::open(&path).unwrap();
    assert_eq!(held(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let folder = fs::read_dir(&temp).unwrap().next().unwrap().unwrap();
        assert_eq!(
            folder.metadata().unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    db.clips(|_| false).unwrap();
    drop(db);
    assert_eq!(held(), 0, "after an early stop");

    let panicked = std::panic::catch_unwind(|| {
        ditto::open(&path)
            .unwrap()
            .clips(|_| panic!("on purpose"))
            .unwrap();
    });
    assert!(panicked.is_err());
    assert_eq!(held(), 0, "after a panic");

    let whole = fs::read(&path).unwrap();
    let mut file = fs::File::create(&path).unwrap();
    file.write_all(&whole[..whole.len() / 2]).unwrap();
    drop(file);
    assert!(matches!(ditto::open(&path), Err(DittoError::Damaged(_))));
    assert_eq!(held(), 0, "after a damaged file");

    // Not %TEMP%, which may be open to others.
    #[cfg(windows)]
    {
        fs::write(&path, &whole).unwrap();
        fs::remove_dir(&temp).unwrap();
        let _db = ditto::open(&path).unwrap();
        let profile = fs::read_dir(temp.parent().unwrap()).unwrap();
        let mut names = profile.map(|f| f.unwrap().file_name().into_string().unwrap());
        assert!(names.any(|name| name.starts_with("hoardling-copy-")));
    }
}

#[test]
#[cfg(not(windows))]
fn there_are_no_usual_places_off_windows() {
    assert_eq!(ditto::usual_places(), Vec::<PathBuf>::new());
}

#[test]
fn errors_say_what_is_wrong() {
    let errors = [
        DittoError::NotDitto,
        DittoError::Encrypted,
        DittoError::UnknownVersion,
        DittoError::Damaged("page 3".into()),
    ];
    for error in errors {
        assert!(!error.to_string().is_empty());
    }
}

#[cfg(feature = "store")]
#[test]
fn a_store_imports_a_database_and_the_second_time_nothing_of_it() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ditto-3.25.113.sqlite");
    let mut store = Store::in_memory().unwrap();
    let mut import = || {
        let mut db = ditto::open(&path).unwrap();
        let outcome = store.import(|each| db.clips(each), |_| true).unwrap();
        (outcome.added, outcome.merged, outcome.skipped.len())
    };
    assert_eq!(import(), (9, 0, 0));
    assert_eq!(import(), (0, 9, 0));
}

#[cfg(feature = "store")]
#[test]
#[ignore]
fn import_speed() {
    let s = Sample::new();
    s.db.execute_batch("BEGIN").unwrap();
    for i in 0..20_000 {
        let text = format!("clip {i} {}", "some words ".repeat(4 + i % 28));
        let page = html(&format!("<b>{text}</b>"));
        let id = s.clip(
            &text[..40],
            &[("CF_UNICODETEXT", &utf16(&text)), ("HTML Format", &page)],
        );
        s.set(id, "lDate", 1_700_000_000 + i as i64);
    }
    s.db.execute_batch("COMMIT").unwrap();
    let mut store = Store::open(&s.folder.path().join("clips.db"))
        .unwrap()
        .store;
    let started = Instant::now();
    let mut db = ditto::open(&s.path()).unwrap();
    println!("open {:?}", started.elapsed());
    let mut asked = Instant::now();
    let mut longest = Duration::ZERO;
    let started = Instant::now();
    let outcome = store.import(
        |each| db.clips(each),
        |_| {
            longest = longest.max(asked.elapsed());
            asked = Instant::now();
            true
        },
    );
    println!(
        "import {:?}, {} new, longest between two questions {longest:?}, after the last one {:?}",
        started.elapsed(),
        outcome.unwrap().added,
        asked.elapsed()
    );
}
