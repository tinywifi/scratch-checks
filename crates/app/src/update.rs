use minisign_verify::{PublicKey, Signature};
use semver::Version;
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use toml_edit::{DocumentMut, Item, TableLike};

const MANIFEST: &str =
    "https://github.com/tinywifi/hoardling/releases/latest/download/hoardling-update.toml";
const MAX_MANIFEST: usize = 64 * 1024;
const MAX_SIGNATURE: usize = 16 * 1024;
const MAX_DOWNLOAD: u64 = 256 * 1024 * 1024;
const UNFINISHED_FOR: Duration = Duration::from_secs(60 * 60);

// One macOS build runs on both kinds of Mac.
const PLATFORM: &str = if cfg!(target_os = "macos") {
    "macos"
} else if cfg!(target_arch = "aarch64") {
    "windows-aarch64"
} else {
    "windows-x86_64"
};

#[derive(Debug)]
pub enum UpdateError {
    /// This build was made without a public key.
    NoKey,
    BadKey,
    BadSignature,
    BadVersion(String),
    BadManifest(&'static str),
    TooLarge,
    /// The download is not the file the manifest describes.
    WrongFile,
    Network(String),
    Io(io::Error),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateError::NoKey => write!(f, "this build cannot check for updates"),
            UpdateError::BadKey => write!(f, "the update key in this build is not valid"),
            UpdateError::BadSignature => {
                write!(f, "the update information is not signed by Hoardling")
            }
            UpdateError::BadVersion(text) => write!(f, "\"{text}\" is not a version number"),
            UpdateError::BadManifest(what) => {
                write!(f, "the update information has a bad {what}")
            }
            UpdateError::TooLarge => write!(f, "the server sent more than it should have"),
            UpdateError::WrongFile => {
                write!(
                    f,
                    "the downloaded file is not the published one, so it was deleted"
                )
            }
            UpdateError::Network(message) => write!(f, "cannot reach the update server: {message}"),
            UpdateError::Io(e) => write!(f, "cannot save the update: {e}"),
        }
    }
}

impl std::error::Error for UpdateError {}

impl From<io::Error> for UpdateError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            io::ErrorKind::FileTooLarge => UpdateError::TooLarge,
            _ => UpdateError::Io(e),
        }
    }
}

pub trait Fetch {
    /// Fails with `TooLarge` instead of reading more than `max` bytes.
    fn get(&self, url: &str, max: usize) -> Result<Vec<u8>, UpdateError>;

    /// As `get`, for replies too large to hold in memory.
    fn get_into(&self, url: &str, max: u64, out: &mut dyn Write) -> Result<(), UpdateError> {
        let bytes = self.get(url, usize::try_from(max).unwrap_or(usize::MAX))?;
        Ok(out.write_all(&bytes)?)
    }
}

/// Fetches through the operating system. Blocks, so call it from a worker thread.
#[cfg(any(windows, target_os = "macos"))]
#[derive(Clone)]
pub struct System;

#[cfg(any(windows, target_os = "macos"))]
impl Fetch for System {
    fn get(&self, url: &str, max: usize) -> Result<Vec<u8>, UpdateError> {
        let mut bytes = Vec::new();
        self.get_into(url, max as u64, &mut bytes)?;
        Ok(bytes)
    }

    fn get_into(&self, url: &str, max: u64, out: &mut dyn Write) -> Result<(), UpdateError> {
        use hoardling_sys::http::{self, HttpError};
        http::get(url, max, out).map_err(|e| match e {
            HttpError::TooLarge => UpdateError::TooLarge,
            HttpError::Write(e) => e.into(),
            e => UpdateError::Network(e.to_string()),
        })
    }
}

/// `None` means this build cannot check for updates, so the feature stays hidden.
pub fn build_key() -> Option<&'static str> {
    // The text of packaging/update.pub, put here by build.rs.
    let file: Option<&str> = include!(concat!(env!("OUT_DIR"), "/update_key.rs"));
    file.map(key_line)
}

/// The key in a public key file of minisign, which is a comment and then the key.
/// A file without one gives an empty key, which every check reports.
fn key_line(file: &str) -> &str {
    file.lines().nth(1).unwrap_or_default().trim()
}

/// A newer release. Only a manifest with a good signature produces one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub version: String,
    pub date: String,
    // Checked when the manifest is read, and trusted by `download` after that.
    file: String,
    size: u64,
    sha256: String,
    url: String,
}

impl Update {
    pub fn file(&self) -> &str {
        &self.file
    }

    pub fn size(&self) -> u64 {
        self.size
    }
}

/// What the server calls the latest release. An old signed manifest can be
/// sent again, and the date is the only sign of that.
#[derive(Debug)]
pub struct Release {
    pub version: String,
    pub date: String,
    update: Option<Update>,
}

impl Release {
    pub fn newer_than(self, current: &str) -> Result<Option<Update>, UpdateError> {
        let offered = parse_version(&self.version)?;
        let current = parse_version(current)?;
        let wanted = offered.pre.is_empty() || !current.pre.is_empty();
        let newer = offered.cmp_precedence(&current).is_gt();
        Ok(self.update.filter(|_| wanted && newer))
    }
}

pub fn check(fetch: &dyn Fetch, key: &str, current: &str) -> Result<Option<Update>, UpdateError> {
    latest(fetch, key)?.newer_than(current)
}

pub fn latest(fetch: &dyn Fetch, key: &str) -> Result<Release, UpdateError> {
    if key.is_empty() {
        return Err(UpdateError::NoKey);
    }
    let key = PublicKey::from_base64(key).map_err(|_| UpdateError::BadKey)?;
    let manifest = get_limited(fetch, MANIFEST, MAX_MANIFEST)?;
    let signature = get_limited(fetch, &format!("{MANIFEST}.minisig"), MAX_SIGNATURE)?;
    if !is_signed(&manifest, &signature, &key) {
        return Err(UpdateError::BadSignature);
    }
    parse(&manifest)
}

fn get_limited(fetch: &dyn Fetch, url: &str, max: usize) -> Result<Vec<u8>, UpdateError> {
    let bytes = fetch.get(url, max)?;
    if bytes.len() > max {
        return Err(UpdateError::TooLarge);
    }
    Ok(bytes)
}

fn is_signed(manifest: &[u8], signature: &[u8], key: &PublicKey) -> bool {
    std::str::from_utf8(signature)
        .ok()
        .and_then(|text| Signature::decode(text).ok())
        .is_some_and(|signature| key.verify(manifest, &signature, false).is_ok())
}

fn parse(manifest: &[u8]) -> Result<Release, UpdateError> {
    let doc = std::str::from_utf8(manifest)
        .ok()
        .and_then(|text| text.parse::<DocumentMut>().ok())
        .ok_or(UpdateError::BadManifest("format"))?;
    let version = text(doc.as_table(), "version")?;
    parse_version(&version)?;
    let date = doc
        .get("date")
        .and_then(Item::as_datetime)
        .filter(|d| d.date.is_some() && d.time.is_none())
        .ok_or(UpdateError::BadManifest("date"))?
        .to_string();
    let update = match doc.get(PLATFORM) {
        Some(item) => {
            let entry = item
                .as_table_like()
                .ok_or(UpdateError::BadManifest("platform"))?;
            Some(parse_update(entry, &version, &date)?)
        }
        None => None,
    };
    Ok(Release {
        version,
        date,
        update,
    })
}

fn parse_update(entry: &dyn TableLike, version: &str, date: &str) -> Result<Update, UpdateError> {
    let file = text(entry, "file")?;
    if !is_plain_name(&file) {
        return Err(UpdateError::BadManifest("file"));
    }
    let size = entry
        .get("size")
        .and_then(Item::as_integer)
        .and_then(|size| u64::try_from(size).ok())
        .filter(|size| (1..=MAX_DOWNLOAD).contains(size))
        .ok_or(UpdateError::BadManifest("size"))?;
    let sha256 = text(entry, "sha256")?;
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(UpdateError::BadManifest("sha256"));
    }
    let url = text(entry, "url")?;
    if !url.starts_with("https://") {
        return Err(UpdateError::BadManifest("url"));
    }
    Ok(Update {
        version: version.to_string(),
        date: date.to_string(),
        file,
        size,
        sha256,
        url,
    })
}

fn text(table: &dyn TableLike, key: &'static str) -> Result<String, UpdateError> {
    table
        .get(key)
        .and_then(Item::as_str)
        .map(str::to_string)
        .ok_or(UpdateError::BadManifest(key))
}

fn parse_version(text: &str) -> Result<Version, UpdateError> {
    Version::parse(text).map_err(|_| UpdateError::BadVersion(text.to_string()))
}

// The name becomes a path, so it must not reach outside the chosen folder.
fn is_plain_name(name: &str) -> bool {
    let allowed = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_');
    !name.is_empty() && name.bytes().all(allowed) && !name.starts_with('.') && !name.ends_with('.')
}

/// Saves the file in `dir` and returns its path. It is never opened or run.
pub fn download(fetch: &dyn Fetch, update: &Update, dir: &Path) -> Result<PathBuf, UpdateError> {
    remove_unfinished(dir, update);
    let path = dir.join(&update.file);
    let partial = dir.join(format!("{}.{}.partial", update.file, std::process::id()));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&partial)?;
    let saved = save(fetch, update, file).and_then(|()| Ok(fs::rename(&partial, &path)?));
    if saved.is_err() {
        let _ = fs::remove_file(&partial);
    }
    saved.map(|()| path)
}

// A quit during a download leaves its file behind. Only names that `download` gives are removed,
// of any version. A copy of Hoardling that is downloading right now, this one or another, has
// written to its file in the last hour.
fn remove_unfinished(dir: &Path, update: &Update) {
    let Some((before, after)) = update.file.split_once(&update.version) else {
        return;
    };
    let is_left = |name: &str| {
        let (file, process) = name.strip_suffix(".partial")?.rsplit_once('.')?;
        let version = file.strip_prefix(before)?.strip_suffix(after)?;
        Some(process.parse::<u32>().is_ok() && Version::parse(version).is_ok())
    };
    let is_old = |entry: &fs::DirEntry| {
        let written = entry.metadata().and_then(|file| file.modified()).ok()?;
        Some(written.elapsed().ok()? > UNFINISHED_FOR)
    };
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_name().to_str().and_then(is_left) == Some(true)
            && is_old(&entry) == Some(true)
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn save(fetch: &dyn Fetch, update: &Update, file: File) -> Result<(), UpdateError> {
    let mut out = Hashed {
        file,
        hash: Sha256::new(),
        left: update.size,
    };
    fetch.get_into(&update.url, update.size, &mut out)?;
    let matches = hex(&out.hash.finalize()).eq_ignore_ascii_case(&update.sha256);
    if out.left != 0 || !matches {
        return Err(UpdateError::WrongFile);
    }
    Ok(out.file.sync_all()?)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

struct Hashed {
    file: File,
    hash: Sha256,
    left: u64,
}

impl Write for Hashed {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.left {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let written = self.file.write(bytes)?;
        self.hash.update(&bytes[..written]);
        self.left -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use minisign::{KeyAlgorithm, KeyPair};
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::time::SystemTime;

    const FILE: &[u8] = b"pretend this is an installer";
    const FILE_URL: &str = "https://example.com/Hoardling-1.10.0-setup.exe";
    const NAME: &str = "Hoardling-1.10.0-setup.exe";

    #[derive(Default)]
    struct Site {
        pages: HashMap<String, Vec<u8>>,
        requests: Cell<usize>,
    }

    impl Fetch for Site {
        fn get(&self, url: &str, max: usize) -> Result<Vec<u8>, UpdateError> {
            self.requests.set(self.requests.get() + 1);
            match self.pages.get(url) {
                Some(page) if page.len() > max => Err(UpdateError::TooLarge),
                Some(page) => Ok(page.clone()),
                None => Err(UpdateError::Network(format!("nothing at {url}"))),
            }
        }
    }

    impl Site {
        fn signed(manifest: &str, pair: &KeyPair) -> Site {
            let signature = minisign::sign(None, &pair.sk, manifest.as_bytes(), None, None)
                .unwrap()
                .into_string();
            let mut site = Site::default();
            site.put(MANIFEST, manifest.as_bytes());
            site.put(&format!("{MANIFEST}.minisig"), signature.as_bytes());
            site.put(FILE_URL, FILE);
            site
        }

        fn put(&mut self, url: &str, page: &[u8]) {
            self.pages.insert(url.to_string(), page.to_vec());
        }
    }

    // Sends for as long as it is allowed to, whatever limit it was given.
    #[derive(Default)]
    struct Endless {
        sent: Cell<u64>,
    }

    impl Fetch for Endless {
        fn get(&self, _url: &str, max: usize) -> Result<Vec<u8>, UpdateError> {
            Ok(vec![b'a'; max + 1])
        }

        fn get_into(&self, _: &str, _: u64, out: &mut dyn Write) -> Result<(), UpdateError> {
            while self.sent.get() < 1_000_000 {
                out.write_all(&[b'a'; 10])?;
                self.sent.set(self.sent.get() + 10);
            }
            Ok(())
        }
    }

    fn new_pair() -> KeyPair {
        KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519).unwrap()
    }

    fn manifest(version: &str) -> String {
        format!(
            "version = \"{version}\"\n\
             date = 2026-12-25\n\
             \n\
             [{PLATFORM}]\n\
             file = \"{NAME}\"\n\
             size = {}\n\
             sha256 = \"{}\"\n\
             url = \"{FILE_URL}\"\n",
            FILE.len(),
            hex(&Sha256::digest(FILE)),
        )
    }

    fn check_text(manifest: &str, current: &str) -> Result<Option<Update>, UpdateError> {
        let pair = new_pair();
        check(
            &Site::signed(manifest, &pair),
            &pair.pk.to_base64(),
            current,
        )
    }

    fn update() -> Update {
        check_text(&manifest("1.10.0"), "1.9.0").unwrap().unwrap()
    }

    fn names_in(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn newer_version_is_offered() {
        let update = update();
        assert_eq!(update.version, "1.10.0");
        assert_eq!(update.date, "2026-12-25");
        assert_eq!(update.file(), NAME);
        assert_eq!(update.size(), FILE.len() as u64);
    }

    #[test]
    fn older_version_is_ignored() {
        for current in ["1.10.0", "1.10.1", "2.0.0", "1.11.0-rc.1"] {
            let found = check_text(&manifest("1.10.0"), current).unwrap();
            assert_eq!(found, None, "running {current}");
        }
    }

    #[test]
    fn versions_are_ordered_like_versions() {
        for (offered, current) in [
            ("1.10.0", "1.9.0"),
            ("1.2.0", "1.2.0-rc.1"),
            ("1.2.0-rc.10", "1.2.0-rc.9"),
        ] {
            let found = check_text(&manifest(offered), current).unwrap();
            assert!(found.is_some(), "{offered} after {current}");
            let found = check_text(&manifest(current), offered).unwrap();
            assert_eq!(found, None, "{current} before {offered}");
        }
        // Build metadata does not make a version newer.
        assert_eq!(check_text(&manifest("1.2.0+b2"), "1.2.0+b1").unwrap(), None);
    }

    #[test]
    fn pre_release_is_only_for_those_already_on_one() {
        let text = manifest("1.11.0-rc.2");
        assert_eq!(check_text(&text, "1.10.0").unwrap(), None);
        assert!(check_text(&text, "1.11.0-rc.1").unwrap().is_some());
        assert!(check_text(&text, "1.10.0-rc.1").unwrap().is_some());
    }

    #[test]
    fn malformed_version_is_an_error() {
        for bad in ["", "1.2", "v1.2.0", "1.02.0", "newest"] {
            let offered = check_text(&manifest(bad), "1.0.0");
            assert!(matches!(offered, Err(UpdateError::BadVersion(_))), "{bad}");
            let running = check_text(&manifest("1.2.0"), bad);
            assert!(matches!(running, Err(UpdateError::BadVersion(_))), "{bad}");
        }
    }

    #[test]
    fn date_is_known_without_an_update() {
        let pair = new_pair();
        let site = Site::signed(&manifest("1.0.0"), &pair);
        let release = latest(&site, &pair.pk.to_base64()).unwrap();
        assert_eq!(release.date, "2026-12-25");
        assert_eq!(release.newer_than("1.0.0").unwrap(), None);
    }

    #[test]
    fn altered_manifest_is_refused() {
        let pair = new_pair();
        let mut site = Site::signed(&manifest("1.10.0"), &pair);
        site.put(MANIFEST, manifest("1.10.1").as_bytes());
        let result = check(&site, &pair.pk.to_base64(), "1.0.0");
        assert!(matches!(result, Err(UpdateError::BadSignature)));

        // Refused for its signature, so nothing tried to read it first.
        site.put(MANIFEST, b"\xff not a manifest");
        let result = check(&site, &pair.pk.to_base64(), "1.0.0");
        assert!(matches!(result, Err(UpdateError::BadSignature)));
    }

    #[test]
    fn altered_signature_is_refused() {
        let pair = new_pair();
        let mut site = Site::signed(&manifest("1.10.0"), &pair);
        let url = format!("{MANIFEST}.minisig");
        let good = String::from_utf8(site.pages[&url].clone()).unwrap();
        let altered = good.replace(
            "trusted comment: timestamp:",
            "trusted comment: timestamp:9",
        );
        assert_ne!(altered, good);
        for bad in [
            altered.as_str(),
            "",
            "not a signature",
            "\u{e9}\n\u{e9}\n\u{e9}\n",
        ] {
            site.put(&url, bad.as_bytes());
            let result = check(&site, &pair.pk.to_base64(), "1.0.0");
            assert!(matches!(result, Err(UpdateError::BadSignature)), "{bad}");
        }
    }

    #[test]
    fn the_key_is_the_line_after_the_comment() {
        let public = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519)
            .unwrap()
            .pk;
        let file = public.to_box().unwrap().into_string();
        assert_eq!(key_line(&file), public.to_base64());
        assert_eq!(key_line(&file.replace('\n', "\r\n")), public.to_base64());
        assert_eq!(key_line("untrusted comment: no key\n"), "");
    }

    // Fails when the file that was added is not a public key.
    #[test]
    fn the_key_of_this_build_is_one() {
        if let Some(key) = build_key() {
            assert!(PublicKey::from_base64(key).is_ok());
        }
    }

    // A real signature in minisign's old format, from minisign-verify's own tests.
    #[test]
    fn legacy_signature_is_refused() {
        let key = "RWQf6LRCGA9i53mlYecO4IzT51TGPpvWucNSCh1CBM0QTaLn73Y7GFO3";
        let signature = "untrusted comment: signature from minisign secret key\n\
            RWQf6LRCGA9i59SLOFxz6NxvASXDJeRtuZykwQepbDEGt87ig1BNpWaVWuNrm73YiIiJbq71Wi+dP9eKL8OC351vwIasSSbXxwA=\n\
            trusted comment: timestamp:1555779966\tfile:test\n\
            QtKMXWyYcwdpZAlPF7tE2ENJkRd1ujvKjlj1m9RtHTBnZPa5WKU5uWRs5GoP5M/VqE81QFuMKI5k/SfNQUaOAA==";
        let valid = PublicKey::from_base64(key).unwrap().verify(
            b"test",
            &Signature::decode(signature).unwrap(),
            true,
        );
        assert!(valid.is_ok());

        let mut site = Site::default();
        site.put(MANIFEST, b"test");
        site.put(&format!("{MANIFEST}.minisig"), signature.as_bytes());
        let result = check(&site, key, "1.0.0");
        assert!(matches!(result, Err(UpdateError::BadSignature)));
    }

    #[test]
    fn other_key_is_refused() {
        let site = Site::signed(&manifest("1.10.0"), &new_pair());
        let result = check(&site, &new_pair().pk.to_base64(), "1.0.0");
        assert!(matches!(result, Err(UpdateError::BadSignature)));
    }

    #[test]
    fn nothing_is_fetched_without_a_usable_key() {
        let site = Site::signed(&manifest("1.10.0"), &new_pair());
        assert!(matches!(check(&site, "", "1.0.0"), Err(UpdateError::NoKey)));
        assert!(matches!(
            check(&site, "not a key", "1.0.0"),
            Err(UpdateError::BadKey)
        ));
        assert_eq!(site.requests.get(), 0);
    }

    #[test]
    fn release_without_this_platform_is_no_update() {
        let text = manifest("1.10.0").replace(PLATFORM, "amiga");
        assert_eq!(check_text(&text, "1.0.0").unwrap(), None);
    }

    #[test]
    fn signed_mistakes_are_refused() {
        let good = manifest("1.10.0");
        let size = format!("size = {}", FILE.len());
        let hash = hex(&Sha256::digest(FILE));
        let signed_digit = format!("+f{}", &hash[2..]);
        for (from, to) in [
            ("date = 2026-12-25", "date = \"soon\""),
            ("date = 2026-12-25\n", ""),
            (NAME, "../setup.exe"),
            (NAME, "C:setup.exe"),
            (NAME, ".hidden"),
            (NAME, ""),
            ("https://example.com", "http://example.com"),
            (size.as_str(), "size = 0"),
            (size.as_str(), "size = -5"),
            (size.as_str(), "size = 9000000000000"),
            (hash.as_str(), "abc"),
            (hash.as_str(), signed_digit.as_str()),
            ("version = ", "version "),
        ] {
            let text = good.replace(from, to);
            assert_ne!(text, good);
            let result = check_text(&text, "1.0.0");
            assert!(
                matches!(result, Err(UpdateError::BadManifest(_))),
                "{from} as {to}: {result:?}"
            );
        }
    }

    #[test]
    fn matching_download_gets_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let site = Site::signed(&manifest("1.10.0"), &new_pair());
        let path = download(&site, &update(), dir.path()).unwrap();
        assert_eq!(path, dir.path().join(NAME));
        assert_eq!(fs::read(path).unwrap(), FILE);
        assert_eq!(names_in(dir.path()), [NAME]);
    }

    #[test]
    fn download_removes_what_an_earlier_run_left_unfinished() {
        let dir = tempfile::tempdir().unwrap();
        let kept = [
            "Hoardling-1.9.0-setup.exe",
            "Hoardling-1.9.0-setup.exe.old.partial",
            "Hoardling-mine-setup.exe.12.partial",
            "Other-1.9.0-setup.exe.12.partial",
            "notes.partial",
            "Hoardling-1.10.0-setup.exe.88.partial",
        ];
        let left = [
            "Hoardling-1.9.0-setup.exe.123.partial",
            "Hoardling-1.10.0-setup.exe.77.partial",
        ];
        for name in kept.iter().chain(&left) {
            let file = File::create(dir.path().join(name)).unwrap();
            if !name.contains(".88.") {
                file.set_modified(SystemTime::now() - Duration::from_secs(2 * 3600))
                    .unwrap();
            }
        }
        let site = Site::signed(&manifest("1.10.0"), &new_pair());
        download(&site, &update(), dir.path()).unwrap();
        let mut names = names_in(dir.path());
        names.sort();
        let mut expected = [&kept[..], &[NAME]].concat();
        expected.sort();
        assert_eq!(names, expected);
    }

    #[test]
    fn altered_download_is_refused() {
        let mut altered = FILE.to_vec();
        altered[3] ^= 1;
        for body in [altered.as_slice(), &FILE[..FILE.len() - 1], b""] {
            let dir = tempfile::tempdir().unwrap();
            let mut site = Site::default();
            site.put(FILE_URL, body);
            let result = download(&site, &update(), dir.path());
            assert!(matches!(result, Err(UpdateError::WrongFile)));
            assert!(names_in(dir.path()).is_empty());
        }
    }

    #[test]
    fn refused_download_replaces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(NAME), "already here").unwrap();
        let mut site = Site::default();
        assert!(download(&site, &update(), dir.path()).is_err());
        site.put(FILE_URL, &[b'x'; FILE.len()]);
        assert!(download(&site, &update(), dir.path()).is_err());
        assert_eq!(names_in(dir.path()), [NAME]);
        let kept = fs::read(dir.path().join(NAME)).unwrap();
        assert_eq!(kept, b"already here");
    }

    #[test]
    fn oversized_reply_is_cut_off() {
        let site = Endless::default();
        let result = check(&site, &new_pair().pk.to_base64(), "1.0.0");
        assert!(matches!(result, Err(UpdateError::TooLarge)));

        let dir = tempfile::tempdir().unwrap();
        let result = download(&site, &update(), dir.path());
        assert!(matches!(result, Err(UpdateError::TooLarge)));
        assert!(site.sent.get() <= FILE.len() as u64);
        assert!(names_in(dir.path()).is_empty());
    }
}
