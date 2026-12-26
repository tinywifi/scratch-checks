use std::fmt;

const PREVIEW_CHARS: usize = 200;
// Kind and preview only need the start of a clip; a 100 MB paste must not be
// scanned in full just to pick an icon.
const SCAN_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ClipId(pub i64);

/// The numbers are stored in hashes and rows, so they must never change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Text = 0,
    Image = 1,
    Files = 2,
    Other = 3,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Format {
    pub name: String,
    pub data: Vec<u8>,
}

/// Where a copy was made, as far as that is known and recorded. `Debug` leaves
/// out the window title and the page address, so that they never end up in a log.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Origin {
    pub window_title: Option<String>,
    pub page_address: Option<String>,
}

impl fmt::Debug for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Origin").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    pub formats: Vec<Format>,
    pub source_app: Option<String>,
    /// Unix time in milliseconds.
    pub at: i64,
    pub origin: Origin,
}

impl Capture {
    pub fn kind(&self) -> Kind {
        if self.has_uris() {
            return Kind::Files;
        }
        let head = self.text_head();
        if head.is_some_and(|t| !t.trim().is_empty()) {
            return Kind::Text;
        }
        if self.format("image/png").is_some() {
            return Kind::Image;
        }
        if head.is_some() {
            return Kind::Text;
        }
        Kind::Other
    }

    pub fn text(&self) -> Option<&str> {
        std::str::from_utf8(self.format("text/plain")?).ok()
    }

    pub fn preview(&self) -> String {
        match self.kind() {
            Kind::Text => one_line(self.text_head().unwrap_or_default()),
            Kind::Files => self.files_preview(),
            Kind::Image => self.image_preview(),
            Kind::Other => cut_chars(&self.other_names().join(", "), PREVIEW_CHARS),
        }
    }

    pub fn hash(&self) -> [u8; 32] {
        let kind = self.kind();
        let mut h = blake3::Hasher::new();
        h.update(&[kind as u8]);
        match kind {
            Kind::Text => {
                h.update(self.format("text/plain").unwrap_or_default());
            }
            Kind::Image => {
                h.update(self.format("image/png").unwrap_or_default());
            }
            Kind::Files => {
                h.update(self.format("text/uri-list").unwrap_or_default());
            }
            Kind::Other => self.hash_all(&mut h),
        }
        *h.finalize().as_bytes()
    }

    // Valid UTF-8 prefix of the text, or None if the prefix itself is invalid.
    // A character cut off by the end of the prefix is dropped, not an error.
    fn text_head(&self) -> Option<&str> {
        let data = self.format("text/plain")?;
        let head = &data[..data.len().min(SCAN_BYTES)];
        match std::str::from_utf8(head) {
            Ok(s) => Some(s),
            Err(e) if e.error_len().is_none() && head.len() < data.len() => {
                std::str::from_utf8(&head[..e.valid_up_to()]).ok()
            }
            Err(_) => None,
        }
    }

    fn has_uris(&self) -> bool {
        let Some(list) = self.format("text/uri-list") else {
            return false;
        };
        let head = String::from_utf8_lossy(&list[..list.len().min(SCAN_BYTES)]);
        uri_lines(&head).next().is_some()
    }

    fn format(&self, name: &str) -> Option<&[u8]> {
        self.formats
            .iter()
            .find(|f| f.name == name)
            .map(|f| f.data.as_slice())
    }

    fn other_names(&self) -> Vec<&str> {
        // 200 characters of the joined names never needs more than this many.
        self.formats
            .iter()
            .take(PREVIEW_CHARS)
            .map(|f| f.name.as_str())
            .collect()
    }

    fn hash_all(&self, h: &mut blake3::Hasher) {
        let mut sorted: Vec<&Format> = self.formats.iter().collect();
        sorted.sort_by(|a, b| a.name.cmp(&b.name));
        for f in sorted {
            // Lengths keep ("ab", "c") apart from ("a", "bc").
            h.update(&(f.name.len() as u64).to_le_bytes());
            h.update(f.name.as_bytes());
            h.update(&(f.data.len() as u64).to_le_bytes());
            h.update(&f.data);
        }
    }

    fn files_preview(&self) -> String {
        let list = self.format("text/uri-list").unwrap_or_default();
        let truncated = list.len() > SCAN_BYTES;
        let head = String::from_utf8_lossy(&list[..list.len().min(SCAN_BYTES)]);
        let mut lines: Vec<&str> = head.lines().collect();
        if truncated {
            // The last line may be cut in the middle.
            lines.pop();
        }
        let mut uris = lines
            .into_iter()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'));
        let Some(first) = uris.next() else {
            return String::new();
        };
        let name = cut_chars(&file_name(first), PREVIEW_CHARS);
        let more = if truncated { "+" } else { "" };
        match uris.count() {
            0 if !truncated => name,
            n => format!("{name} and {n}{more} more"),
        }
    }

    fn image_preview(&self) -> String {
        match self.format("image/png").and_then(png_size) {
            Some((w, h)) => format!("Image {w}x{h}"),
            None => "Image".to_string(),
        }
    }
}

fn cut_chars(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub(crate) fn uri_lines(list: &str) -> impl Iterator<Item = &str> {
    list.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
}

fn one_line(text: &str) -> String {
    let mut out = String::new();
    let mut chars = 0;
    for word in text.split_whitespace() {
        if !out.is_empty() {
            if chars + 1 >= PREVIEW_CHARS {
                break;
            }
            out.push(' ');
            chars += 1;
        }
        for c in word.chars() {
            if chars == PREVIEW_CHARS {
                return out;
            }
            out.push(c);
            chars += 1;
        }
        if chars == PREVIEW_CHARS {
            break;
        }
    }
    out
}

fn file_name(uri: &str) -> String {
    let path = uri.strip_prefix("file://").unwrap_or(uri);
    let name = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path);
    percent_decode(name)
}

/// The path that a line of a `text/uri-list` stands for, as the system shows it. A
/// search sees the same, so this is the text to give to a [`Marker`](crate::Marker).
/// What is no file stays as it is.
pub fn file_path(uri: &str) -> String {
    let scheme = uri.get(..7).filter(|s| s.eq_ignore_ascii_case("file://"));
    let Some(rest) = scheme.map(|s| &uri[s.len()..]) else {
        return uri.to_string();
    };
    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let path = percent_decode(path);
    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
        return format!("\\\\{}{}", percent_decode(host), path.replace('/', "\\"));
    }
    match path.as_bytes() {
        [b'/', drive, b':', b'/', ..] if drive.is_ascii_alphabetic() => {
            path[1..].replace('/', "\\")
        }
        _ => path,
    }
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .filter(|h| h.iter().all(u8::is_ascii_hexdigit));
        let decoded = hex
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match (bytes[i], decoded) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 3;
            }
            (b, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether the data starts with the PNG signature.
pub fn is_png(data: &[u8]) -> bool {
    data.starts_with(b"\x89PNG\r\n\x1a\n")
}

/// Width and height as the header of a PNG states them, which may be zero.
pub fn png_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 24 || !is_png(data) || &data[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes(data[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(data[20..24].try_into().ok()?);
    Some((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(name: &str, data: &[u8]) -> Format {
        Format {
            name: name.to_string(),
            data: data.to_vec(),
        }
    }

    fn capture(formats: Vec<Format>) -> Capture {
        Capture {
            formats,
            source_app: None,
            at: 0,
            origin: Origin::default(),
        }
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend(w.to_be_bytes());
        b.extend(h.to_be_bytes());
        b
    }

    #[test]
    fn a_file_has_the_path_that_the_system_shows() {
        for (uri, path) in [
            (
                "file:///C:/Users/Anna/My%20Gr%C3%B6%C3%9Fe.txt",
                r"C:\Users\Anna\My Größe.txt",
            ),
            ("FILE://localhost/c:/a", r"c:\a"),
            ("file://server/share/a%20b.txt", r"\\server\share\a b.txt"),
            ("file:///Users/anna/a%5Cb%2525/", r"/Users/anna/a\b%25/"),
            ("file:///a:b/c", "/a:b/c"),
            ("file://", ""),
            ("https://example.com/a%20b", "https://example.com/a%20b"),
            (r"C:\100%25", r"C:\100%25"),
        ] {
            assert_eq!(file_path(uri), path, "{uri}");
        }
    }

    #[test]
    fn files_win_over_text() {
        let c = capture(vec![
            fmt("text/plain", b"a.txt"),
            fmt("text/uri-list", b"file:///tmp/a.txt\r\n"),
        ]);
        assert_eq!(c.kind(), Kind::Files);
    }

    #[test]
    fn text_wins_over_image() {
        let c = capture(vec![fmt("image/png", &png(1, 1)), fmt("text/plain", b"12")]);
        assert_eq!(c.kind(), Kind::Text);
    }

    #[test]
    fn preview_is_one_line() {
        let c = capture(vec![fmt("text/plain", "  a\n\n\tb  ".as_bytes())]);
        assert_eq!(c.preview(), "a b");
    }

    #[test]
    fn preview_cuts_on_char_boundary() {
        let text = "é".repeat(300);
        let c = capture(vec![fmt("text/plain", text.as_bytes())]);
        assert_eq!(c.preview().chars().count(), 200);
    }

    #[test]
    fn same_text_same_hash() {
        let a = capture(vec![
            fmt("text/plain", b"hi"),
            fmt("text/html", b"<b>hi</b>"),
        ]);
        let b = capture(vec![
            fmt("text/plain", b"hi"),
            fmt("text/html", b"<i>hi</i>"),
        ]);
        assert_eq!(a.hash(), b.hash());
    }

    #[test]
    fn different_image_different_hash() {
        let a = capture(vec![fmt("image/png", &png(1, 1))]);
        let b = capture(vec![fmt("image/png", &png(2, 2))]);
        assert_ne!(a.hash(), b.hash());
    }

    #[test]
    fn whitespace_text_with_image_is_image() {
        let c = capture(vec![
            fmt("text/plain", b" \n"),
            fmt("image/png", &png(1, 1)),
        ]);
        assert_eq!(c.kind(), Kind::Image);
    }

    #[test]
    fn whitespace_text_alone_is_text() {
        let c = capture(vec![fmt("text/plain", b"  ")]);
        assert_eq!(c.kind(), Kind::Text);
    }

    #[test]
    fn files_preview_names_first_file() {
        let uris = b"file:///tmp/my%20doc.txt\r\nfile:///tmp/b.txt\r\nfile:///tmp/c.txt\r\n";
        let c = capture(vec![fmt("text/uri-list", uris)]);
        assert_eq!(c.preview(), "my doc.txt and 2 more");
    }

    #[test]
    fn image_preview_reads_png_size() {
        let c = capture(vec![fmt("image/png", &png(640, 480))]);
        assert_eq!(c.preview(), "Image 640x480");
        let bad = capture(vec![fmt("image/png", b"nope")]);
        assert_eq!(bad.preview(), "Image");
    }

    #[test]
    fn png_size_needs_the_whole_header() {
        assert_eq!(png_size(&png(30, 0)), Some((30, 0)));
        assert_eq!(png_size(&png(30, 12)[..23]), None);
        assert!(is_png(&png(30, 12)[..8]) && !is_png(&png(30, 12)[..7]));
    }

    #[test]
    fn other_preview_lists_formats() {
        let c = capture(vec![fmt("win:Foo", b"1"), fmt("mac:bar", b"2")]);
        assert_eq!(c.kind(), Kind::Other);
        assert_eq!(c.preview(), "win:Foo, mac:bar");
    }

    #[test]
    fn other_hash_ignores_format_order() {
        let a = capture(vec![fmt("win:A", b"1"), fmt("win:B", b"2")]);
        let b = capture(vec![fmt("win:B", b"2"), fmt("win:A", b"1")]);
        assert_eq!(a.hash(), b.hash());
    }

    #[test]
    fn other_hash_keeps_field_boundaries() {
        let a = capture(vec![fmt("win:a", b"bc")]);
        let b = capture(vec![fmt("win:ab", b"c")]);
        assert_ne!(a.hash(), b.hash());
        let c = capture(vec![fmt("win:a", b"x"), fmt("win:b", b"y")]);
        let d = capture(vec![fmt("win:a", b"xwin:b"), fmt("", b"y")]);
        assert_ne!(c.hash(), d.hash());
    }

    #[test]
    fn percent_ff_is_a_replacement_char() {
        let c = capture(vec![fmt("text/uri-list", b"file:///tmp/a%FFb")]);
        assert_eq!(c.preview(), "a\u{FFFD}b");
    }

    #[test]
    fn signed_percent_escape_stays_literal() {
        let c = capture(vec![fmt(
            "text/uri-list",
            b"file:///tmp/a%+fb\r\nfile:///tmp/c%zz",
        )]);
        assert_eq!(c.preview(), "a%+fb and 1 more");
        let d = capture(vec![fmt("text/uri-list", b"file:///tmp/c%zz")]);
        assert_eq!(d.preview(), "c%zz");
    }

    #[test]
    fn empty_uri_list_is_not_files() {
        let c = capture(vec![fmt("text/uri-list", b"\r\n# only a comment\r\n")]);
        assert_eq!(c.kind(), Kind::Other);
        let with_text = capture(vec![
            fmt("text/uri-list", b"  \n"),
            fmt("text/plain", b"hello"),
        ]);
        assert_eq!(with_text.kind(), Kind::Text);
    }

    #[test]
    fn no_formats_is_other() {
        let c = capture(Vec::new());
        assert_eq!(c.kind(), Kind::Other);
        assert_eq!(c.preview(), "");
        assert_eq!(c.hash(), capture(Vec::new()).hash());
    }

    #[test]
    fn short_or_mistagged_png_has_no_size() {
        let mut short = png(7, 9);
        short.truncate(23);
        assert_eq!(capture(vec![fmt("image/png", &short)]).preview(), "Image");
        let mut wrong = png(7, 9);
        wrong[12..16].copy_from_slice(b"IDAT");
        assert_eq!(capture(vec![fmt("image/png", &wrong)]).preview(), "Image");
    }

    #[test]
    fn same_bytes_under_different_kinds_hash_apart() {
        let bytes = b"file:///tmp/a";
        let text = capture(vec![fmt("text/plain", bytes)]);
        let image = capture(vec![fmt("image/png", bytes)]);
        let files = capture(vec![fmt("text/uri-list", bytes)]);
        let other = capture(vec![fmt("win:x", bytes)]);
        let hashes = [text.hash(), image.hash(), files.hash(), other.hash()];
        for i in 0..hashes.len() {
            for j in i + 1..hashes.len() {
                assert_ne!(hashes[i], hashes[j]);
            }
        }
    }

    #[test]
    fn kind_numbers_are_fixed() {
        assert_eq!(Kind::Text as u8, 0);
        assert_eq!(Kind::Image as u8, 1);
        assert_eq!(Kind::Files as u8, 2);
        assert_eq!(Kind::Other as u8, 3);
    }

    #[test]
    fn text_scan_is_bounded() {
        let mut data = b"hello".to_vec();
        data.resize(SCAN_BYTES * 2, b'x');
        data.push(0xFF);
        let c = capture(vec![fmt("text/plain", &data)]);
        assert_eq!(c.kind(), Kind::Text);
        assert!(c.text().is_none());
        assert!(c.preview().starts_with("helloxxx"));
    }

    #[test]
    fn character_cut_by_the_prefix_is_fine() {
        let mut data = vec![b'a'; SCAN_BYTES - 1];
        data.extend("é".as_bytes());
        data.extend(b"tail");
        let c = capture(vec![fmt("text/plain", &data)]);
        assert_eq!(c.kind(), Kind::Text);
        assert_eq!(c.preview().chars().count(), PREVIEW_CHARS);
    }

    #[test]
    fn invalid_text_inside_the_prefix_is_not_text() {
        let c = capture(vec![fmt("text/plain", b"ab\xFFcd")]);
        assert_eq!(c.kind(), Kind::Other);
    }

    #[test]
    fn leading_whitespace_scan_is_bounded() {
        let mut data = vec![b' '; SCAN_BYTES * 2];
        data.extend(b"late");
        let with_image = capture(vec![fmt("text/plain", &data), fmt("image/png", &png(1, 1))]);
        assert_eq!(with_image.kind(), Kind::Image);
    }

    #[test]
    fn huge_first_uri_gives_a_short_preview() {
        let mut list = b"file:///tmp/".to_vec();
        list.resize(1024 * 1024, b'a');
        list.extend(b"\r\nfile:///tmp/b\r\n");
        let c = capture(vec![fmt("text/uri-list", &list)]);
        assert_eq!(c.kind(), Kind::Files);
        assert!(c.preview().chars().count() <= PREVIEW_CHARS);
    }

    #[test]
    fn long_file_list_preview_reads_only_the_start() {
        let mut list = Vec::new();
        for i in 0..5000 {
            list.extend(format!("file:///tmp/file{i}.txt\r\n").bytes());
        }
        let c = capture(vec![fmt("text/uri-list", &list)]);
        let p = c.preview();
        assert!(p.starts_with("file0.txt and "), "{p}");
        assert!(p.ends_with("+ more"), "{p}");
    }

    #[test]
    fn other_preview_is_cut() {
        let long = "x".repeat(1000);
        let c = capture(vec![fmt(&format!("win:{long}"), b"1"), fmt("win:b", b"2")]);
        assert_eq!(c.kind(), Kind::Other);
        assert_eq!(c.preview().chars().count(), PREVIEW_CHARS);
        let many: Vec<Format> = (0..500).map(|i| fmt(&format!("win:f{i}"), b"1")).collect();
        assert!(capture(many).preview().chars().count() <= PREVIEW_CHARS);
    }
}
