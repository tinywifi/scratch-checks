use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::archive::Entry;
use crate::transform::timestamp;

const MAX_NAME_BYTES: usize = 120;

pub enum TextFormat {
    /// The exact text of each clip. The separator stands between clips, not
    /// after the last one.
    Lines { separator: String },
    /// Made safe for spreadsheets, so it is not always the exact text: an
    /// apostrophe is put before anything a spreadsheet could run as a formula.
    ///
    /// `utc_offset` gives the minutes from UTC at a time in unix milliseconds,
    /// which differ between the two sides of a clock change.
    Csv { utc_offset: fn(i64) -> i32 },
}

pub struct TextExport<W: Write> {
    w: W,
    format: TextFormat,
    empty: bool,
}

impl<W: Write> TextExport<W> {
    pub fn new(mut w: W, format: TextFormat) -> io::Result<Self> {
        if matches!(format, TextFormat::Csv { .. }) {
            // Excel takes a file for UTF-8 only if it starts with this mark.
            w.write_all("\u{feff}time,app,group,title,text\r\n".as_bytes())?;
        }
        Ok(Self {
            w,
            format,
            empty: true,
        })
    }

    /// Returns false if the clip has no text, or only blank text, and was left out.
    pub fn add(&mut self, e: &Entry) -> io::Result<bool> {
        let text = data(e, "text/plain").and_then(|d| std::str::from_utf8(d).ok());
        let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
            return Ok(false);
        };
        match &self.format {
            TextFormat::Lines { separator } => {
                if !self.empty {
                    self.w.write_all(separator.as_bytes())?;
                }
                self.w.write_all(text.as_bytes())?;
            }
            TextFormat::Csv { utc_offset } => {
                let time = time_with_offset(e.used_at, utc_offset(e.used_at));
                let app = e.source_app.as_deref().unwrap_or_default();
                let title = e.title.as_deref().unwrap_or_default();
                for value in [&time, app, &e.group.join("/"), title] {
                    write_cell(&mut self.w, value)?;
                    self.w.write_all(b",")?;
                }
                write_cell(&mut self.w, text)?;
                self.w.write_all(b"\r\n")?;
            }
        }
        self.empty = false;
        Ok(true)
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.w.flush()?;
        Ok(self.w)
    }
}

// Copied text can come from anywhere, and a spreadsheet would run it as a
// formula. One that splits cells at semicolons or tabs also ignores our quotes,
// so a formula can start after each of those and after a line break.
fn write_cell(w: &mut impl Write, text: &str) -> io::Result<()> {
    w.write_all(b"\"")?;
    for piece in text.split_inclusive([';', '\t', '\r', '\n']) {
        let guard = if is_formula(piece) { "'" } else { "" };
        write!(w, "{guard}{}", piece.replace('"', "\"\""))?;
    }
    w.write_all(b"\"")
}

fn is_formula(piece: &str) -> bool {
    let start = piece.trim_start_matches(|c: char| c.is_whitespace() || c == '"');
    let number = start.trim_end_matches(|c: char| c.is_whitespace() || c == ';');
    start.starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠'])
        && number.parse::<f64>().is_err()
}

/// Writes the stored PNG into a folder per group and returns its path, or
/// `None` if the clip has no image. Existing files are never replaced. A group
/// folder that is a link is refused, but `folder` itself may be one.
///
/// Deeply nested groups can exceed the path length of the system. That is an
/// error for this clip only, so count it and go on with the next one. Pass the
/// offset of the day of this copy, or the name is an hour off.
pub fn save_image(
    folder: &Path,
    e: &Entry,
    utc_offset_minutes: i32,
) -> io::Result<Option<PathBuf>> {
    let Some(png) = data(e, "image/png") else {
        return Ok(None);
    };
    fs::create_dir_all(folder)?;
    let mut dir = folder.to_path_buf();
    for level in &e.group {
        dir.push(safe_name(level));
        match fs::symlink_metadata(&dir) {
            Ok(found) if found.is_dir() => {}
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "the folder of a group is a link or a file",
                ));
            }
            Err(_) => fs::create_dir(&dir)?,
        }
    }

    let time = time_with_seconds(e.used_at, utc_offset_minutes).replace(':', ".");
    let mut path = dir.join(format!("{time}.png"));
    let mut number = 1;
    let file = loop {
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                number += 1;
                path.set_file_name(format!("{time} ({number}).png"));
            }
            opened => break opened?,
        }
    };
    fill(file, &path, png)?;
    Ok(Some(path))
}

fn fill(mut file: File, path: &Path, png: &[u8]) -> io::Result<()> {
    // A network share may report a failed write only when the file is synced.
    let written = file.write_all(png).and_then(|()| match file.sync_all() {
        // macOS says this for drives that cannot sync, though the write worked.
        Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(()),
        synced => synced,
    });
    if written.is_err() {
        // Half an image would look like a finished export.
        drop(file);
        let _ = fs::remove_file(path);
    }
    written
}

/// Turns any text into one file or folder name that Windows and macOS accept
/// and show.
pub fn safe_name(text: &str) -> String {
    let name = text.replace(|c: char| c.is_control() || r#"<>:"/\|?*"#.contains(c), "_");
    // Windows drops dots and spaces at the end, which would change the name.
    let name = name[..name.floor_char_boundary(MAX_NAME_BYTES)].trim_end_matches(['.', ' ']);
    // macOS hides names that start with a dot.
    if name.is_empty() || name.starts_with('.') || is_reserved(name) {
        format!("_{name}")
    } else {
        name.to_string()
    }
}

/// Whether Windows opens a device for this name, whatever the extension.
pub fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let stem = stem.trim_end().to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let port = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    port.is_some_and(|n| {
        let mut n = n.chars();
        matches!(n.next(), Some('0'..='9' | '¹' | '²' | '³')) && n.next().is_none()
    })
}

fn data<'a>(e: &'a Entry, name: &str) -> Option<&'a [u8]> {
    let format = e.formats.iter().find(|f| f.name == name)?;
    Some(&format.data)
}

fn time_with_seconds(unix_ms: i64, offset_minutes: i32) -> String {
    let seconds = unix_ms.div_euclid(1000).rem_euclid(60);
    format!("{}:{seconds:02}", timestamp(unix_ms, offset_minutes))
}

fn time_with_offset(unix_ms: i64, offset_minutes: i32) -> String {
    let time = time_with_seconds(unix_ms, offset_minutes);
    let sign = if offset_minutes < 0 { '-' } else { '+' };
    let offset = offset_minutes.unsigned_abs();
    format!("{time} {sign}{:02}:{:02}", offset / 60, offset % 60)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Component;

    use super::*;
    use crate::Format;

    // 2026-12-25 14:30:05 UTC.
    const AT: i64 = 1_798_209_005_250;
    const CSV: TextFormat = TextFormat::Csv { utc_offset: |_| 60 };

    fn entry(formats: &[(&str, &[u8])]) -> Entry {
        Entry {
            formats: formats
                .iter()
                .map(|(name, data)| Format {
                    name: name.to_string(),
                    data: data.to_vec(),
                })
                .collect(),
            source_app: None,
            used_at: AT,
            title: None,
            group: Vec::new(),
            keep: false,
        }
    }

    fn text(text: &str) -> Entry {
        entry(&[("text/plain", text.as_bytes())])
    }

    fn image(data: &[u8], group: &[&str]) -> Entry {
        let mut e = entry(&[("image/png", data)]);
        e.group = group.iter().map(|g| g.to_string()).collect();
        e
    }

    fn export(format: TextFormat, entries: &[Entry]) -> String {
        let mut out = TextExport::new(Vec::new(), format).unwrap();
        for e in entries {
            assert!(out.add(e).unwrap());
        }
        String::from_utf8(out.finish().unwrap()).unwrap()
    }

    // Reads like most programs do: a quote opens a cell only at its start,
    // and after the closing quote every other one is plain text.
    fn read_csv(text: &str, separator: char) -> Vec<Vec<String>> {
        let mut rows = vec![vec![String::new()]];
        let mut quoted = false;
        let mut at_start = true;
        let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
        while let Some(c) = chars.next() {
            let row = rows.last_mut().unwrap();
            let cell = row.last_mut().unwrap();
            let starts_cell = std::mem::take(&mut at_start);
            match c {
                '"' if quoted => {
                    quoted = chars.next_if_eq(&'"').is_some();
                    if quoted {
                        cell.push('"');
                    }
                }
                _ if quoted => cell.push(c),
                '"' if starts_cell => quoted = true,
                '\r' | '\n' => {
                    if c == '\r' {
                        chars.next_if_eq(&'\n');
                    }
                    rows.push(vec![String::new()]);
                    at_start = true;
                }
                _ if c == separator => {
                    row.push(String::new());
                    at_start = true;
                }
                _ => cell.push(c),
            }
        }
        rows.pop_if(|row| *row == [""]);
        rows
    }

    #[test]
    fn csv_has_the_expected_bytes() {
        let mut e = text("say \"hi\"");
        e.source_app = Some("Notes".to_string());
        e.group = vec!["Work".to_string(), "Bills".to_string()];
        assert_eq!(
            export(CSV, &[e]),
            "\u{feff}time,app,group,title,text\r\n\
             \"2026-12-25 15:30:05 +01:00\",\"Notes\",\"Work/Bills\",\"\",\"say \"\"hi\"\"\"\r\n"
        );
    }

    #[test]
    fn csv_time_is_local_and_names_its_offset() {
        type Offset = fn(i64) -> i32;
        let cases: [(Offset, &str); 4] = [
            (|_| 0, "2026-12-25 14:30:05 +00:00"),
            (|_| 330, "2026-12-25 20:00:05 +05:30"),
            (|_| -30, "2026-12-25 14:00:05 -00:30"),
            (|_| -600, "2026-12-25 04:30:05 -10:00"),
        ];
        for (utc_offset, time) in cases {
            let csv = export(TextFormat::Csv { utc_offset }, &[text("a")]);
            assert_eq!(read_csv(&csv, ',')[1][0], time);
        }
    }

    #[test]
    fn csv_takes_the_offset_of_each_clip() {
        let utc_offset = |ms| if ms < AT { 60 } else { 120 };
        let mut before = text("a");
        before.used_at -= 1000;
        let csv = export(TextFormat::Csv { utc_offset }, &[before, text("b")]);
        let rows = read_csv(&csv, ',');
        assert_eq!(rows[1][0], "2026-12-25 15:30:04 +01:00");
        assert_eq!(rows[2][0], "2026-12-25 16:30:05 +02:00");
    }

    #[test]
    fn csv_with_quotes_and_line_breaks_reads_back() {
        let hard = "a,\"b\"\r\nc\nd\r;\t\"\"\" zero\u{200b}width, žluťoučký 日本 🙂\n";
        let mut first = text(hard);
        first.title = Some("one, \"two\"\nthree".to_string());
        let rows = read_csv(&export(CSV, &[first, text("second")]), ',');
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], ["time", "app", "group", "title", "text"]);
        assert_eq!(rows[1][3], "one, \"two\"\nthree");
        assert_eq!(rows[1][4], hard);
        assert_eq!(rows[2][4], "second");
    }

    #[test]
    fn copied_text_does_not_become_a_formula() {
        for (copied, safe) in [
            ("=1+1", "'=1+1"),
            ("+cmd|' /c calc'!A0", "'+cmd|' /c calc'!A0"),
            ("-2+3", "'-2+3"),
            ("  @SUM(A1)", "'  @SUM(A1)"),
            ("＝1+1", "'＝1+1"),
            ("\"=1+1\"", "'\"=1+1\""),
            ("x;=1+1;y", "x;'=1+1;y"),
            ("x\t=1+1", "x\t'=1+1"),
            ("x\r\n=1+1\r=2\n=3", "x\r\n'=1+1\r'=2\n'=3"),
            ("x; \"\" =1+1", "x;' \"\" =1+1"),
            ("-5", "-5"),
            ("1;-5 ;+2.5;\t-1e3\r\n-7\n", "1;-5 ;+2.5;\t-1e3\r\n-7\n"),
            ("a=b, =c; d=e", "a=b, =c; d=e"),
            ("\tindented\n\t'quoted'", "\tindented\n\t'quoted'"),
        ] {
            let mut e = text(copied);
            e.title = Some(copied.to_string());
            let rows = read_csv(&export(CSV, &[e]), ',');
            assert_eq!(rows[1][3..], [safe, safe]);
        }
    }

    #[test]
    fn no_separator_uncovers_a_formula() {
        let copied = [
            "x;=1+1;y\nz;@SUM(A1);",
            "=1+1",
            ";=1+1",
            "x\t=1+1\t+1+1",
            "x;\"=1+1",
            "x;\"\"\";\"\" =1+1",
            "x\n\"\"=1+1\"\"",
            "x\r=1+1\r\n-1-1",
            "x\";\"\n;\t\"@A1",
            "x;",
            "x;\"",
        ];
        let mut entries = Vec::new();
        for title in copied {
            for copied in copied {
                let mut e = text(copied);
                e.title = Some(title.to_string());
                e.source_app = Some(copied.to_string());
                e.group = vec![title.to_string()];
                entries.push(e);
            }
        }
        let csv = export(CSV, &entries);
        assert_eq!(read_csv(&csv, ',').len(), entries.len() + 1);
        for separator in [',', ';', '\t'] {
            for cell in read_csv(&csv, separator).iter().flatten() {
                let start = cell.trim_start().chars().next();
                assert!(
                    !matches!(start, Some('=' | '+' | '-' | '@')),
                    "{separator:?} gives {cell:?}"
                );
            }
        }
    }

    #[test]
    fn separator_stands_between_clips_only() {
        let format = || TextFormat::Lines {
            separator: "\n--\n".to_string(),
        };
        let clips = [text("=a \"b\""), text("c\n"), text("d")];
        assert_eq!(export(format(), &clips), "=a \"b\"\n--\nc\n\n--\nd");
        assert_eq!(export(format(), &[]), "");
    }

    #[test]
    fn clip_without_text_is_counted_as_skipped() {
        for format in [
            CSV,
            TextFormat::Lines {
                separator: "\n".to_string(),
            },
        ] {
            let mut out = TextExport::new(Vec::new(), format).unwrap();
            let before = out.w.len();
            for e in [
                entry(&[("image/png", b"png")]),
                entry(&[("text/plain", b" \n"), ("image/png", b"png")]),
                entry(&[("text/plain", b"\xff\xfe")]),
                entry(&[]),
            ] {
                assert!(!out.add(&e).unwrap());
            }
            assert_eq!(out.w.len(), before);
            assert!(out.add(&text("a")).unwrap());
            assert!(out.w.len() > before);
        }
    }

    #[test]
    fn image_names_do_not_collide() {
        let dir = tempfile::tempdir().unwrap();
        let taken = dir.path().join("2026-12-25 15.30.05.png");
        fs::write(&taken, "mine").unwrap();
        let mut names = Vec::new();
        for data in [b"one", b"two"] {
            let path = save_image(dir.path(), &image(data, &[]), 60)
                .unwrap()
                .unwrap();
            assert_eq!(fs::read(&path).unwrap(), data);
            names.push(path.file_name().unwrap().to_str().unwrap().to_string());
        }
        assert_eq!(
            names,
            ["2026-12-25 15.30.05 (2).png", "2026-12-25 15.30.05 (3).png"]
        );
        assert_eq!(fs::read(&taken).unwrap(), b"mine");
    }

    #[test]
    fn image_goes_into_the_folder_of_its_group() {
        let dir = tempfile::tempdir().unwrap();
        let path = save_image(dir.path(), &image(b"x", &["Work", "a/b"]), 0)
            .unwrap()
            .unwrap();
        let expected = dir.path().join("Work").join("a_b");
        assert_eq!(path, expected.join("2026-12-25 14.30.05.png"));
    }

    #[test]
    fn group_name_cannot_leave_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("out");
        for group in [
            &[".."][..],
            &["..", ".."],
            &["../.."],
            &["..\\.."],
            &["/etc"],
            &["C:\\Windows"],
            &["C:"],
            &["a", ".. ", ". ."],
            &["."],
            &[""],
            &["\0"],
        ] {
            let path = save_image(&folder, &image(b"x", group), 0)
                .unwrap()
                .unwrap();
            let inside = path.strip_prefix(&folder).unwrap();
            assert_eq!(inside.components().count(), group.len() + 1, "{group:?}");
            assert!(
                inside
                    .components()
                    .all(|c| matches!(c, Component::Normal(_))),
                "{group:?}"
            );
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    fn link_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        // A junction, unlike a symbolic link, needs no special right.
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([link, target])
                .status()
                .unwrap()
                .success()
        );
    }

    #[test]
    fn linked_group_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (real, chosen) = (dir.path().join("real"), dir.path().join("chosen"));
        let outside = dir.path().join("outside");
        fs::create_dir_all(real.join("Work")).unwrap();
        fs::create_dir(&outside).unwrap();
        link_folder(&real, &chosen);
        link_folder(&outside, &real.join("Link"));
        link_folder(&outside, &real.join("Work").join("Link"));
        fs::write(real.join("File"), "mine").unwrap();

        for group in [
            &["Link"][..],
            &["Work", "Link"],
            &["Link", "New"],
            &["File"],
        ] {
            let error = save_image(&chosen, &image(b"x", group), 0).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::NotADirectory, "{group:?}");
            assert!(!error.to_string().contains(group[0]));
        }
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
        assert_eq!(fs::read(real.join("File")).unwrap(), b"mine");

        for group in [&[][..], &["Work"], &["Work", "New"]] {
            let path = save_image(&chosen, &image(b"x", group), 0)
                .unwrap()
                .unwrap();
            assert_eq!(fs::read(path).unwrap(), b"x");
        }
    }

    #[test]
    fn reserved_names_are_changed() {
        for (name, safe) in [
            ("CON", "_CON"),
            ("con.txt", "_con.txt"),
            ("nul ", "_nul"),
            ("Aux .tar.gz", "_Aux .tar.gz"),
            ("COM1", "_COM1"),
            ("lpt².log", "_lpt².log"),
            ("CONOUT$", "_CONOUT$"),
            ("Console", "Console"),
            ("COM10", "COM10"),
            ("a.con", "a.con"),
        ] {
            assert_eq!(safe_name(name), safe);
        }
    }

    #[test]
    fn the_system_keeps_safe_names_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let mut names: Vec<String> = [
            "con",
            "nul.txt",
            "Aux .tar.gz",
            "COM¹",
            "CONIN$",
            "a:b",
            "end. .",
            "..",
            "日本 🙂",
        ]
        .map(safe_name)
        .to_vec();
        for name in &names {
            fs::write(dir.path().join(name), name).unwrap();
        }
        let mut found: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        found.sort();
        assert_eq!(found, names);
    }

    #[test]
    fn unsafe_characters_are_replaced() {
        for (name, safe) in [
            ("a/b\\c:d*e?f\"g<h>i|j", "a_b_c_d_e_f_g_h_i_j"),
            ("tab\tline\nend\u{7f}", "tab_line_end_"),
            ("Invoices 2026. . ", "Invoices 2026"),
            ("..", "_"),
            ("", "_"),
            (".config", "_.config"),
            ("...", "_"),
            ("a.b", "a.b"),
            ("Überblick 日本 🙂", "Überblick 日本 🙂"),
        ] {
            assert_eq!(safe_name(name), safe);
        }
    }

    #[test]
    fn long_names_are_cut_between_characters() {
        let name = safe_name(&"日".repeat(1000));
        assert!(name.len() <= 120 && name.chars().all(|c| c == '日'));
        assert_eq!(
            safe_name(&format!("{}. .{}", "a".repeat(117), "b".repeat(9))),
            "a".repeat(117)
        );
    }

    #[test]
    fn image_bytes_are_the_stored_ones() {
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = b"\x89PNG\r\n\x1a\n"
            .iter()
            .copied()
            .chain(0..=255)
            .chain(*b"\r\n\n\0")
            .collect();
        let path = save_image(dir.path(), &image(&data, &[]), 0)
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(path).unwrap(), data);
    }

    // The first device refuses to be written, the second only to be synced.
    #[cfg(target_os = "linux")]
    #[test]
    fn unfinished_image_is_reported_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        for device in ["/dev/full", "/dev/null"] {
            fs::write(&path, "half").unwrap();
            let file = OpenOptions::new().write(true).open(device).unwrap();
            assert!(fill(file, &path, b"png").is_err(), "{device}");
            assert!(!path.exists());
        }
    }

    #[test]
    fn clip_without_an_image_makes_no_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut e = text("a");
        e.group = vec!["Work".to_string()];
        assert!(save_image(dir.path(), &e, 0).unwrap().is_none());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
