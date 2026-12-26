use std::fmt;
use std::io::{self, Read, Write};

use crate::{Capture, Format, Incoming, Origin};

const MAGIC: &[u8; 8] = b"HOARDLNG";
const VERSION: u16 = 1;

const TAG_END: u8 = 0;
const TAG_ENTRY: u8 = 1;

const FLAG_KEEP: u8 = 1;
const FLAG_SOURCE: u8 = 2;
const FLAG_TITLE: u8 = 4;
const FLAGS_KNOWN: u8 = FLAG_KEEP | FLAG_SOURCE | FLAG_TITLE;

const MAX_FORMAT_BYTES: u64 = 1 << 30;
pub(crate) const MAX_FORMATS: usize = 256;
pub(crate) const MAX_GROUP_LEVELS: usize = 64;
pub(crate) const MAX_NAME_BYTES: u32 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub formats: Vec<Format>,
    pub source_app: Option<String>,
    pub used_at: i64,
    pub title: Option<String>,
    pub group: Vec<String>,
    pub keep: bool,
}

impl From<Entry> for Incoming {
    fn from(e: Entry) -> Self {
        Incoming {
            capture: Capture {
                formats: e.formats,
                source_app: e.source_app,
                at: e.used_at,
                origin: Origin::default(),
            },
            group: e.group,
            keep: e.keep,
            title: e.title,
            app_name: None,
        }
    }
}

#[derive(Debug)]
pub enum ArchiveError {
    NotAnArchive,
    NewerVersion(u16),
    Truncated,
    Checksum,
    TooLarge(&'static str),
    Corrupt(&'static str),
    Io(io::Error),
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnArchive => write!(f, "not a Hoardling export file"),
            Self::NewerVersion(v) => {
                write!(f, "file version {v} is newer than this app understands")
            }
            Self::Truncated => write!(f, "file is cut off"),
            Self::Checksum => write!(f, "an entry is damaged"),
            Self::TooLarge(what) => write!(f, "{what} is larger than allowed"),
            Self::Corrupt(what) => write!(f, "file is corrupt: {what}"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for ArchiveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

pub struct Writer<W: Write> {
    w: W,
    count: u64,
}

impl<W: Write> Writer<W> {
    pub fn new(mut w: W) -> io::Result<Self> {
        w.write_all(MAGIC)?;
        w.write_all(&VERSION.to_le_bytes())?;
        w.write_all(&[0, 0])?;
        Ok(Self { w, count: 0 })
    }

    pub fn add(&mut self, e: &Entry) -> io::Result<()> {
        check_entry(e)?;
        self.w.write_all(&[TAG_ENTRY])?;
        let mut out = Hashed::new(&mut self.w);
        let mut flags = 0;
        if e.keep {
            flags |= FLAG_KEEP;
        }
        if e.source_app.is_some() {
            flags |= FLAG_SOURCE;
        }
        if e.title.is_some() {
            flags |= FLAG_TITLE;
        }
        out.put(&e.used_at.to_le_bytes())?;
        out.put(&[flags])?;
        if let Some(s) = &e.source_app {
            out.put_bytes(s.as_bytes())?;
        }
        if let Some(t) = &e.title {
            out.put_bytes(t.as_bytes())?;
        }
        out.put(&[e.group.len() as u8])?;
        for level in &e.group {
            out.put_bytes(level.as_bytes())?;
        }
        out.put(&(e.formats.len() as u16).to_le_bytes())?;
        for f in &e.formats {
            out.put_bytes(f.name.as_bytes())?;
            out.put(&(f.data.len() as u64).to_le_bytes())?;
            out.put(&f.data)?;
        }
        out.finish()?;
        self.count += 1;
        Ok(())
    }

    pub fn finish(mut self) -> io::Result<W> {
        self.w.write_all(&[TAG_END])?;
        self.w.write_all(&self.count.to_le_bytes())?;
        self.w.flush()?;
        Ok(self.w)
    }
}

pub(crate) fn check_entry(e: &Entry) -> io::Result<()> {
    let too_long = |s: &str| s.len() > MAX_NAME_BYTES as usize;
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidInput, what.to_string());
    if e.formats.len() > MAX_FORMATS {
        return Err(bad("too many formats"));
    }
    if e.group.len() > MAX_GROUP_LEVELS {
        return Err(bad("group is nested too deep"));
    }
    let names = e.source_app.iter().chain(e.title.iter()).chain(&e.group);
    if names.into_iter().any(|s| too_long(s)) || e.formats.iter().any(|f| too_long(&f.name)) {
        return Err(bad("name is too long"));
    }
    if e.formats
        .iter()
        .any(|f| f.data.len() as u64 > MAX_FORMAT_BYTES)
    {
        return Err(bad("format data is too large"));
    }
    Ok(())
}

// The checksum catches damage such as a bad disk or a cut-and-pasted download.
// It is not a signature: anyone who edits a file can recompute it.
struct Hashed<'a, W: Write> {
    w: &'a mut W,
    hash: blake3::Hasher,
}

impl<'a, W: Write> Hashed<'a, W> {
    fn new(w: &'a mut W) -> Self {
        Self {
            w,
            hash: blake3::Hasher::new(),
        }
    }

    fn put(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.hash.update(bytes);
        self.w.write_all(bytes)
    }

    fn put_bytes(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.put(&(bytes.len() as u32).to_le_bytes())?;
        self.put(bytes)
    }

    fn finish(self) -> io::Result<()> {
        self.w.write_all(self.hash.finalize().as_bytes())
    }
}

pub struct Reader<R: Read> {
    r: R,
    seen: u64,
    done: bool,
}

impl<R: Read> Reader<R> {
    pub fn new(mut r: R) -> Result<Self, ArchiveError> {
        let mut head = [0u8; 12];
        match r.read_exact(&mut head) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(ArchiveError::NotAnArchive);
            }
            Err(e) => return Err(ArchiveError::Io(e)),
        }
        if &head[..8] != MAGIC {
            return Err(ArchiveError::NotAnArchive);
        }
        let version = u16::from_le_bytes([head[8], head[9]]);
        if version == 0 {
            return Err(ArchiveError::NotAnArchive);
        }
        if version > VERSION {
            return Err(ArchiveError::NewerVersion(version));
        }
        Ok(Self {
            r,
            seen: 0,
            done: false,
        })
    }

    fn read_next(&mut self) -> Result<Option<Entry>, ArchiveError> {
        let mut tag = [0u8; 1];
        read_exact(&mut self.r, &mut tag)?;
        match tag[0] {
            TAG_ENTRY => {
                let entry = self.read_entry()?;
                self.seen += 1;
                Ok(Some(entry))
            }
            TAG_END => {
                let mut count = [0u8; 8];
                read_exact(&mut self.r, &mut count)?;
                if u64::from_le_bytes(count) != self.seen {
                    return Err(ArchiveError::Corrupt("entry count does not match"));
                }
                Ok(None)
            }
            _ => Err(ArchiveError::Corrupt("unknown record type")),
        }
    }

    fn read_entry(&mut self) -> Result<Entry, ArchiveError> {
        let mut src = Hashing {
            r: &mut self.r,
            hash: blake3::Hasher::new(),
            bad_text: false,
        };
        let used_at = i64::from_le_bytes(src.array()?);
        let flags = src.array::<1>()?[0];
        if flags & !FLAGS_KNOWN != 0 {
            return Err(ArchiveError::Corrupt("unknown flags"));
        }
        let source_app = if flags & FLAG_SOURCE != 0 {
            Some(src.string()?)
        } else {
            None
        };
        let title = if flags & FLAG_TITLE != 0 {
            Some(src.string()?)
        } else {
            None
        };
        let levels = src.array::<1>()?[0] as usize;
        if levels > MAX_GROUP_LEVELS {
            return Err(ArchiveError::TooLarge("group depth"));
        }
        let mut group = Vec::new();
        for _ in 0..levels {
            group.push(src.string()?);
        }
        let count = u16::from_le_bytes(src.array()?) as usize;
        if count > MAX_FORMATS {
            return Err(ArchiveError::TooLarge("format count"));
        }
        let mut formats = Vec::new();
        for _ in 0..count {
            let name = src.string()?;
            let len = u64::from_le_bytes(src.array()?);
            if len > MAX_FORMAT_BYTES {
                return Err(ArchiveError::TooLarge("format data"));
            }
            let data = src.bytes(len)?;
            formats.push(Format { name, data });
        }
        let expected = src.hash.finalize();
        let bad_text = src.bad_text;
        let mut stored = [0u8; 32];
        read_exact(&mut self.r, &mut stored)?;
        if stored != *expected.as_bytes() {
            return Err(ArchiveError::Checksum);
        }
        if bad_text {
            return Err(ArchiveError::Corrupt("text is not valid UTF-8"));
        }
        Ok(Entry {
            formats,
            source_app,
            used_at,
            title,
            group,
            keep: flags & FLAG_KEEP != 0,
        })
    }
}

struct Hashing<'a, R: Read> {
    r: &'a mut R,
    hash: blake3::Hasher,
    bad_text: bool,
}

impl<R: Read> Hashing<'_, R> {
    fn array<const N: usize>(&mut self) -> Result<[u8; N], ArchiveError> {
        let mut buf = [0u8; N];
        read_exact(self.r, &mut buf)?;
        self.hash.update(&buf);
        Ok(buf)
    }

    // The buffer grows with what the reader really delivers, so a false
    // length costs nothing.
    fn bytes(&mut self, len: u64) -> Result<Vec<u8>, ArchiveError> {
        let mut data = Vec::new();
        let got = self
            .r
            .take(len)
            .read_to_end(&mut data)
            .map_err(ArchiveError::from)?;
        if got as u64 != len {
            return Err(ArchiveError::Truncated);
        }
        self.hash.update(&data);
        Ok(data)
    }

    fn string(&mut self) -> Result<String, ArchiveError> {
        let len = u32::from_le_bytes(self.array()?);
        if len > MAX_NAME_BYTES {
            return Err(ArchiveError::TooLarge("name"));
        }
        let raw = self.bytes(len.into())?;
        // Decide after the checksum, so damage is reported as damage.
        Ok(String::from_utf8(raw).unwrap_or_else(|_| {
            self.bad_text = true;
            String::new()
        }))
    }
}

fn read_exact<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<(), ArchiveError> {
    r.read_exact(buf).map_err(ArchiveError::from)
}

impl From<io::Error> for ArchiveError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            Self::Truncated
        } else {
            Self::Io(e)
        }
    }
}

impl<R: Read> Iterator for Reader<R> {
    type Item = Result<Entry, ArchiveError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        match self.read_next() {
            Ok(Some(entry)) => Some(Ok(entry)),
            Ok(None) => {
                self.done = true;
                None
            }
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(name: &str, data: &[u8]) -> Format {
        Format {
            name: name.into(),
            data: data.to_vec(),
        }
    }

    fn sample(n: i64) -> Entry {
        Entry {
            formats: vec![
                fmt("text/plain", b"hello"),
                fmt("text/html", b"<b>hello</b>"),
            ],
            source_app: Some("editor".into()),
            used_at: 1_700_000_000_000 + n,
            title: Some(format!("clip {n}")),
            group: vec!["work".into(), "snippets".into()],
            keep: n % 2 == 0,
        }
    }

    fn bare() -> Entry {
        Entry {
            formats: vec![fmt("image/png", &[0, 255, 7])],
            source_app: None,
            used_at: -5,
            title: None,
            group: vec![],
            keep: false,
        }
    }

    fn write_all(entries: &[Entry]) -> Vec<u8> {
        let mut w = Writer::new(Vec::new()).unwrap();
        for e in entries {
            w.add(e).unwrap();
        }
        w.finish().unwrap()
    }

    fn read_all(bytes: &[u8]) -> Vec<Result<Entry, ArchiveError>> {
        Reader::new(bytes).unwrap().collect()
    }

    #[test]
    fn round_trip() {
        let entries = vec![sample(0), bare(), sample(3)];
        let got: Vec<Entry> = read_all(&write_all(&entries))
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(got, entries);
    }

    #[test]
    fn empty_file_round_trips() {
        assert!(read_all(&write_all(&[])).is_empty());
    }

    #[test]
    fn wrong_file_is_refused() {
        assert!(matches!(
            Reader::new(&b"PK\x03\x04 something else entirely"[..]),
            Err(ArchiveError::NotAnArchive)
        ));
        assert!(matches!(
            Reader::new(&b""[..]),
            Err(ArchiveError::NotAnArchive)
        ));
    }

    #[test]
    fn newer_version_is_refused() {
        let mut bytes = write_all(&[bare()]);
        bytes[8..10].copy_from_slice(&(VERSION + 1).to_le_bytes());
        assert!(matches!(
            Reader::new(&bytes[..]),
            Err(ArchiveError::NewerVersion(v)) if v == VERSION + 1
        ));
    }

    #[test]
    fn cut_off_file_reports_it() {
        let bytes = write_all(&[sample(0), sample(1)]);
        let one = write_all(&[sample(0)]);
        let first_end = one.len() - 9;

        // missing only the end marker
        let items = read_all(&bytes[..bytes.len() - 9]);
        assert_eq!(items.len(), 3);
        assert!(items[0].is_ok() && items[1].is_ok());
        assert!(matches!(items[2], Err(ArchiveError::Truncated)));

        // cut in the middle of the second entry
        let items = read_all(&bytes[..first_end + 20]);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].as_ref().unwrap(), &sample(0));
        assert!(matches!(items[1], Err(ArchiveError::Truncated)));
    }

    #[test]
    fn flipped_byte_is_caught() {
        let mut bytes = write_all(&[sample(0), sample(1)]);
        let at = write_all(&[sample(0)]).len() - 9 + 76;
        bytes[at] ^= 0x40;
        let items = read_all(&bytes);
        assert_eq!(items.len(), 2);
        assert!(items[0].is_ok());
        assert!(matches!(items[1], Err(ArchiveError::Checksum)));
    }

    #[test]
    fn iterator_ends_after_an_error() {
        let bytes = write_all(&[sample(0)]);
        let mut r = Reader::new(&bytes[..bytes.len() - 5]).unwrap();
        assert!(r.next().unwrap().is_ok());
        assert!(r.next().unwrap().is_err());
        assert!(r.next().is_none());
    }

    fn crafted(name_len: u32, data_len: u64, data: &[u8]) -> Vec<u8> {
        let mut b = MAGIC.to_vec();
        b.extend(VERSION.to_le_bytes());
        b.extend([0, 0]);
        b.push(TAG_ENTRY);
        b.extend(0i64.to_le_bytes());
        b.push(0);
        b.push(0);
        b.extend(1u16.to_le_bytes());
        b.extend(name_len.to_le_bytes());
        b.extend(vec![b'a'; (name_len as usize).min(16)]);
        b.extend(data_len.to_le_bytes());
        b.extend(data);
        b
    }

    // Remembers the largest buffer it was asked to fill.
    struct Watched<'a> {
        bytes: &'a [u8],
        largest: &'a std::cell::Cell<usize>,
    }

    impl Read for Watched<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.largest.set(self.largest.get().max(buf.len()));
            self.bytes.read(buf)
        }
    }

    #[test]
    fn huge_length_does_not_allocate() {
        let largest = std::cell::Cell::new(0);
        let bytes = &crafted(1, MAX_FORMAT_BYTES, b"abcd")[..];
        let watched = Watched {
            bytes,
            largest: &largest,
        };
        assert!(Reader::new(watched).unwrap().next().unwrap().is_err());
        // Catches `vec![0; claimed]`, which the reader would be asked to fill, but not a capacity.
        assert!(largest.get() < 1 << 20, "{}", largest.get());

        // claims just under the limit but supplies 4 bytes
        let items = read_all(&crafted(1, MAX_FORMAT_BYTES, b"abcd"));
        assert!(matches!(items[0], Err(ArchiveError::Truncated)));

        let items = read_all(&crafted(1, u64::MAX, b"abcd"));
        assert!(matches!(items[0], Err(ArchiveError::TooLarge(_))));

        let items = read_all(&crafted(u32::MAX, 4, b"abcd"));
        assert!(matches!(items[0], Err(ArchiveError::TooLarge(_))));
    }

    #[test]
    fn too_many_formats_is_refused() {
        let mut bytes = crafted(1, 0, b"");
        let at = MAGIC.len() + 4 + 1 + 8 + 2;
        bytes[at..at + 2].copy_from_slice(&(MAX_FORMATS as u16 + 1).to_le_bytes());
        let items = read_all(&bytes);
        assert!(matches!(items[0], Err(ArchiveError::TooLarge(_))));
    }

    #[test]
    fn unknown_flags_are_refused() {
        let mut bytes = crafted(1, 0, b"");
        bytes[MAGIC.len() + 4 + 1 + 8] = 0x80;
        let items = read_all(&bytes);
        assert!(matches!(items[0], Err(ArchiveError::Corrupt(_))));
    }

    #[test]
    fn writer_refuses_oversize_names() {
        let mut e = bare();
        e.title = Some("x".repeat(MAX_NAME_BYTES as usize + 1));
        let mut w = Writer::new(Vec::new()).unwrap();
        assert!(w.add(&e).is_err());
    }

    // An entry with no formats, so that each test can change one thing.
    fn entry_with(levels: u8, names: &[&[u8]]) -> Vec<u8> {
        let mut body = 0i64.to_le_bytes().to_vec();
        body.extend([0, levels]);
        for name in names {
            body.extend((name.len() as u32).to_le_bytes());
            body.extend(*name);
        }
        body.extend(0u16.to_le_bytes());
        let mut file = write_all(&[]);
        file.truncate(MAGIC.len() + 4);
        file.push(TAG_ENTRY);
        file.extend(&body);
        file.extend(blake3::hash(&body).as_bytes());
        file.push(TAG_END);
        file.extend(1u64.to_le_bytes());
        file
    }

    #[test]
    fn group_levels_and_names_are_limited_on_reading() {
        let name: &[u8] = b"g";
        let deepest = vec![name; MAX_GROUP_LEVELS];
        assert!(read_all(&entry_with(64, &deepest))[0].is_ok());
        let items = read_all(&entry_with(65, &[]));
        assert!(matches!(
            items[0],
            Err(ArchiveError::TooLarge("group depth"))
        ));

        let longest = vec![b'a'; 64 * 1024];
        assert!(read_all(&entry_with(1, &[&longest]))[0].is_ok());
        let longer = vec![b'a'; 64 * 1024 + 1];
        let items = read_all(&entry_with(1, &[&longer]));
        assert!(matches!(items[0], Err(ArchiveError::TooLarge("name"))));
    }

    #[test]
    fn a_name_that_is_not_utf8_is_reported() {
        let items = read_all(&entry_with(1, &[b"\xff"]));
        assert!(matches!(
            items[0],
            Err(ArchiveError::Corrupt("text is not valid UTF-8"))
        ));
    }

    #[test]
    fn a_wrong_end_count_is_reported() {
        let mut bytes = write_all(&[bare()]);
        let at = bytes.len() - 8;
        bytes[at] = 2;
        let items = read_all(&bytes);
        assert!(matches!(
            items[1],
            Err(ArchiveError::Corrupt("entry count does not match"))
        ));
    }

    #[test]
    fn version_0_is_no_archive_and_reserved_or_trailing_bytes_are_ignored() {
        let mut bytes = write_all(&[bare()]);
        bytes[10..12].copy_from_slice(&[7, 7]);
        bytes.extend(b"more");
        let items = read_all(&bytes);
        assert_eq!(items.len(), 1);
        assert!(items[0].is_ok());
        bytes[8..10].copy_from_slice(&[0, 0]);
        assert!(matches!(
            Reader::new(&bytes[..]),
            Err(ArchiveError::NotAnArchive)
        ));
    }
}
