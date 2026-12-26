//! What the import, export and backup screens show and ask, as plain data and functions.

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use hoardling_core::archive::ArchiveError;
use hoardling_core::ditto::DittoError;
use hoardling_core::lock::LockError;
use hoardling_core::{Error, Format, Incoming, Skipped};

use crate::backup_plan::{is_foreign, key_file};
use crate::lang::Lang;

const ARCHIVE_MAGIC: &[u8] = b"HOARDLNG";
const ARCHIVE_VERSION: u16 = 1;
const SQLITE_MAGIC: &[u8] = b"SQLite format 3\0";
const SETTINGS_HEADER: &[u8] = b"# Hoardling settings, written by version ";
/// The reason of a clip that `screen` leaves out.
pub const ON_ANOTHER_COMPUTER: &str = "it lists files on another computer";
// Never taken from a file: our reading does not keep these, or they are lists we cannot check.
const NEVER_TAKEN: [&str; 38] = [
    "win:DataObject",
    "win:Ole Private Data",
    "win:OwnerLink",
    "win:ObjectLink",
    "win:Link Source",
    "win:Link Source Descriptor",
    "win:Embed Source",
    "win:Embedded Object",
    "win:Custom Link Source",
    "win:Object Descriptor",
    "win:Native",
    "win:FileContents",
    "win:FileGroupDescriptor",
    "win:FileGroupDescriptorW",
    "win:Preferred DropEffect",
    "win:Performed DropEffect",
    "win:Paste Succeeded",
    "win:Logical Performed DropEffect",
    "win:DragContext",
    "win:DragImageBits",
    "win:Hoardling Own",
    "win:ExcludeClipboardContentFromMonitorProcessing",
    "win:Clipboard Viewer Ignore",
    "win:CanIncludeInClipboardHistory",
    "win:Chromium internal source URL",
    "win:HTML Format",
    "win:Rich Text Format",
    "win:PNG",
    "win:image/png",
    "win:Shell IDList Array",
    "win:FileName",
    "win:FileNameW",
    "mac:public.file-url",
    "mac:public.tiff",
    "mac:public.utf16-external-plain-text",
    "mac:public.utf16-plain-text",
    "mac:com.apple.traditional-mac-plain-text",
    "mac:cc.tinywifi.hoardling.own",
];
// Windows may take `#15` for the number of a standard format.
const NEVER_TAKEN_STARTS: [&str; 6] = [
    "win:#",
    "mac:dyn.",
    "mac:next",
    "mac:apple ",
    "mac:corepasteboardflavortype",
    "mac:org.nspasteboard.",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    /// A history or a Ditto database: `ditto::open` tells which.
    Database,
    Export,
    Settings,
    Encrypted,
    TooNew,
    Other,
}

/// From the first 4096 bytes of a file, or all of a shorter one, and its length.
pub fn file_kind(head: &[u8], len: u64) -> FileKind {
    let text = head.strip_prefix(b"\xef\xbb\xbf").unwrap_or(head);
    if text.starts_with(SETTINGS_HEADER) {
        return FileKind::Settings;
    }
    if head.starts_with(SQLITE_MAGIC) {
        return FileKind::Database;
    }
    if let Some(&[low, high, ..]) = head.strip_prefix(ARCHIVE_MAGIC) {
        return match u16::from_le_bytes([low, high]) {
            0 => FileKind::Other,
            1..=ARCHIVE_VERSION => FileKind::Export,
            _ => FileKind::TooNew,
        };
    }
    // As in the Ditto reader: an encrypted database is whole pages of noise.
    let mut seen = [false; 256];
    head.iter().for_each(|b| seen[usize::from(*b)] = true);
    if seen.iter().filter(|s| **s).count() > 200 && len.is_multiple_of(512) {
        FileKind::Encrypted
    } else {
        FileKind::Other
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Missing,
    Full,
    Locked,
    NotAllowed,
    NotOurs,
    SettingsFile,
    TooNew,
    Damaged,
    /// `hoardling_core::holds_only_ours` says no.
    Altered,
    /// Checking the file was given up: `DittoError::TooSlow`, or the SQLite error code
    /// `OperationInterrupted` from `holds_only_ours`.
    TooSlow,
    Encrypted,
    DittoEncrypted,
    DittoUnknownVersion,
    /// The file is the history that is open here, or belongs to it.
    OwnHistory,
    StillOpen,
    NotClosed,
    NotEncrypted,
    NotABackup,
    /// What the person deleted could not be cleaned out of the history first.
    DeletedText,
    Unexpected,
}

impl Failure {
    pub fn from_io(error: &io::Error) -> Failure {
        use io::ErrorKind::*;
        // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION have no kind of their own.
        if cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33)) {
            return Failure::Locked;
        }
        match error.kind() {
            NotFound | NotADirectory => Failure::Missing,
            StorageFull | QuotaExceeded | FileTooLarge => Failure::Full,
            ResourceBusy | WouldBlock => Failure::Locked,
            PermissionDenied | ReadOnlyFilesystem => Failure::NotAllowed,
            InvalidData | UnexpectedEof => Failure::Damaged,
            _ => Failure::Unexpected,
        }
    }

    pub fn from_archive(error: &ArchiveError) -> Failure {
        match error {
            ArchiveError::NotAnArchive => Failure::NotOurs,
            ArchiveError::NewerVersion(_) => Failure::TooNew,
            ArchiveError::Truncated
            | ArchiveError::Checksum
            | ArchiveError::TooLarge(_)
            | ArchiveError::Corrupt(_) => Failure::Damaged,
            ArchiveError::Io(e) => Failure::from_io(e),
        }
    }

    pub fn from_ditto(error: &DittoError) -> Failure {
        match error {
            DittoError::NotDitto => Failure::NotOurs,
            DittoError::Encrypted => Failure::DittoEncrypted,
            DittoError::UnknownVersion => Failure::DittoUnknownVersion,
            DittoError::Io(e) => Failure::from_io(e),
            DittoError::Damaged(_) => Failure::Damaged,
            DittoError::TooSlow => Failure::TooSlow,
        }
    }

    pub fn from_store(error: &Error) -> Failure {
        use rusqlite::ErrorCode::*;
        match error {
            Error::Io(e) | Error::Lock(LockError::Io(e)) => Failure::from_io(e),
            Error::Db(e) => match e.sqlite_error_code() {
                Some(DiskFull) => Failure::Full,
                Some(DatabaseBusy | DatabaseLocked) => Failure::Locked,
                Some(CannotOpen | ReadOnly | PermissionDenied) => Failure::NotAllowed,
                Some(DatabaseCorrupt | NotADatabase) => Failure::Damaged,
                Some(OperationInterrupted) => Failure::TooSlow,
                _ => Failure::Unexpected,
            },
            Error::NewerSchema { .. } => Failure::TooNew,
            Error::NotOurs => Failure::Altered,
            Error::NotPlain => Failure::NotABackup,
            Error::StillOpen | Error::Lock(LockError::InUse | LockError::Busy) => {
                Failure::StillOpen
            }
            // shortcut: this version opens no encrypted history. Ask for its password once it can.
            Error::NeedsPassword | Error::Lock(_) => Failure::Encrypted,
            Error::NotEncrypted => Failure::NotEncrypted,
            Error::NotClosed => Failure::NotClosed,
            Error::HoldsDeletedText => Failure::DeletedText,
            _ => Failure::Unexpected,
        }
    }

    pub fn sentence(self, lang: &Lang) -> String {
        let key = match self {
            Failure::Missing => "missing",
            Failure::Full => "full",
            Failure::Locked => "locked",
            Failure::NotAllowed => "not-allowed",
            Failure::NotOurs => "not-ours",
            Failure::SettingsFile => "settings-file",
            Failure::TooNew => "too-new",
            Failure::Damaged => "damaged",
            Failure::Altered => "altered",
            Failure::TooSlow => "too-slow",
            Failure::Encrypted => "encrypted",
            Failure::DittoEncrypted => "ditto-encrypted",
            Failure::DittoUnknownVersion => "ditto-version",
            Failure::OwnHistory => "own-history",
            Failure::StillOpen => "still-open",
            Failure::NotClosed => "not-closed",
            Failure::NotEncrypted => "not-encrypted",
            Failure::NotABackup => "not-a-backup",
            Failure::DeletedText => "deleted-text",
            Failure::Unexpected => "unexpected",
        };
        lang.say(&format!("transfer.fail.{key}"), &[])
    }
}

/// Whether a list of files makes this computer connect to another one when it is used.
pub fn names_other_computer(format: &Format) -> bool {
    let name = plain_name(&format.name);
    let (list, data) = match name.as_str() {
        "text/uri-list" | "mac:public.file-url" => (true, String::from_utf8_lossy(&format.data)),
        "mac:public.url" | "win:uniformresourcelocator" => {
            (false, String::from_utf8_lossy(&format.data))
        }
        "win:uniformresourcelocatorw" => {
            let (pairs, _) = format.data.as_chunks();
            let units: Vec<u16> = pairs.iter().map(|p| u16::from_le_bytes(*p)).collect();
            (false, String::from_utf16_lossy(&units).into())
        }
        _ => return false,
    };
    data.split('\0')
        .flat_map(str::lines)
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        // A web address may stay; a list of files holds nothing but files.
        .any(|line| (list || leads_to_files(line)) && !is_local(line))
}

/// Windows takes format names in any case and ends them at a NUL. macOS names of a second
/// item end in `#2` and so on.
fn plain_name(name: &str) -> String {
    let name = name.split('\0').next().unwrap_or_default();
    let name = name.to_ascii_lowercase();
    match name.rsplit_once('#') {
        Some((base, n)) if base.starts_with("mac:") && n.parse::<u16>().is_ok() => base.to_string(),
        _ => name,
    }
}

fn leads_to_files(line: &str) -> bool {
    let line = line.replace('\\', "/").to_ascii_lowercase();
    ["file:", "smb:", "//"]
        .iter()
        .any(|start| line.starts_with(start))
}

fn is_never_taken(name: &str) -> bool {
    let name = plain_name(name);
    NEVER_TAKEN.iter().any(|n| n.eq_ignore_ascii_case(&name))
        || NEVER_TAKEN_STARTS.iter().any(|s| name.starts_with(s))
        || (name.starts_with("mac:ns") && name.ends_with("pboardtype"))
}

/// Every clip read from a file goes through this before the store sees it.
pub fn screen(mut clip: Incoming, other_computers: bool) -> Result<Incoming, Skipped> {
    let formats = &mut clip.capture.formats;
    formats.retain(|f| !is_never_taken(&f.name));
    let why = if formats.is_empty() {
        "nothing is stored for it"
    } else if !other_computers && formats.iter().any(names_other_computer) {
        ON_ANOTHER_COMPUTER
    } else {
        return Ok(clip);
    };
    // Never the title: it may be clip text.
    Err(Skipped {
        what: "a list of files".to_string(),
        why,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Ditto,
    /// `hoardling_core::merge::open` checks its own copy of the file, so nobody has to do that before.
    History,
    Export,
}

/// The step an import is at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Import {
    Ask {
        source: Source,
        clips: Option<u64>,
        /// The person's answer to `say.transfer.other-computers`, off at first.
        other_computers: bool,
    },
    Running {
        done: u64,
        total: Option<u64>,
        stopping: bool,
    },
    Cancelled,
    Done {
        added: u64,
        merged: u64,
        /// The `why` of each skipped entry.
        skipped: Vec<&'static str>,
    },
    Failed(Failure),
}

impl Import {
    pub fn lines(&self, lang: &Lang) -> Vec<String> {
        match self {
            Import::Ask { source, clips, .. } => {
                let key = match source {
                    Source::Ditto => "transfer.ask.ditto",
                    Source::History => "transfer.ask.history",
                    Source::Export => "transfer.ask.export",
                };
                let found = clips.map(|n| lang.count("transfer.found", n, &[]));
                found.into_iter().chain([lang.say(key, &[])]).collect()
            }
            Import::Running { stopping: true, .. } => vec![lang.say("transfer.stopping", &[])],
            Import::Running { done, total, .. } => vec![match total {
                Some(total) => {
                    let done = lang.number(*done);
                    lang.count("transfer.read-of", *total, &[("done", &done)])
                }
                None => lang.count("transfer.read", *done, &[]),
            }],
            Import::Cancelled => vec![lang.say("transfer.cancelled", &[])],
            Import::Done {
                added,
                merged,
                skipped,
            } => summary(lang, *added, *merged, skipped),
            Import::Failed(failure) => vec![failure.sentence(lang)],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Hoard,
    Text,
    Csv,
}

impl Form {
    pub fn label(self, lang: &Lang) -> String {
        let key = match self {
            Form::Hoard => "transfer.export.form.hoard",
            Form::Text => "transfer.export.form.text",
            Form::Csv => "transfer.export.form.csv",
        };
        lang.say(key, &[])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Selected,
    All,
}

/// What can be exported, with the words for each, the one chosen at first in front.
pub fn export_choices(lang: &Lang, selected: u64, all: u64) -> Vec<(What, String)> {
    let chosen = (selected > 0).then(|| {
        let words = lang.count("transfer.export.selected", selected, &[]);
        (What::Selected, words)
    });
    let all = (What::All, lang.count("transfer.export.all", all, &[]));
    chosen.into_iter().chain([all]).collect()
}

/// The name proposed for an export. `date` is the local day as `2026-12-25`.
pub fn export_name(form: Form, date: &str) -> String {
    let ending = match form {
        Form::Hoard => "hoard",
        Form::Text => "txt",
        Form::Csv => "csv",
    };
    format!("hoardling-export-{date}.{ending}")
}

/// What the person reads before the export is written. `clips` is the number chosen.
pub fn export_notes(lang: &Lang, form: Form, clips: u64) -> Vec<String> {
    let kept = match form {
        Form::Hoard => "transfer.export.hoard",
        Form::Text | Form::Csv => "transfer.export.text",
    };
    vec![
        lang.count("transfer.export.count", clips, &[]),
        lang.say(kept, &[]),
        lang.say("transfer.export.unencrypted", &[]),
    ]
}

pub fn export_done(lang: &Lang, written: u64, left_out: u64) -> String {
    let done = lang.count("transfer.export.done", written, &[]);
    if left_out == 0 {
        return done;
    }
    let left = lang.count("transfer.export.left-out", left_out, &[]);
    format!("{done} {left}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFile {
    pub path: PathBuf,
    pub made: SystemTime,
    pub size: u64,
    /// `None` when it does not open as a history of ours. If it is `encrypted`, that says only that
    /// the key of the present history does not fit: on a new computer, and with a backup from before
    /// the history got another key, the person has to give the password first.
    pub clips: Option<u64>,
    /// What `backup_plan::is_foreign` says. Such a file is not listed, whatever its name says.
    pub foreign: bool,
    /// A key file of our own lies beside it, so restoring needs the password from that time.
    pub encrypted: bool,
}

impl BackupFile {
    /// For each file in the folder that is named `hoardling-backup-<tag>-<number>-<seconds>.db`. The tag
    /// may be that of another computer, whose backup a person can want on purpose. `made` is the last of
    /// these numbers, in seconds since 1970, because the date of a file changes when it is copied.
    ///
    /// Asks the drive. `check` is the one that `BackupPlan::run` takes, with `Look::Quick`, since a
    /// backup is read whole when it is restored. It is not called for a file of somebody else.
    pub fn look(
        path: PathBuf,
        made: SystemTime,
        check: impl Fn(&Path) -> Option<u64>,
    ) -> io::Result<BackupFile> {
        let foreign = is_foreign(&path)?;
        Ok(BackupFile {
            made,
            size: path.symlink_metadata()?.len(),
            clips: if foreign { None } else { check(&path) },
            foreign,
            encrypted: matches!(is_foreign(&key_file(&path)), Ok(false)),
            path,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupRow {
    pub file: BackupFile,
    pub age: String,
    pub clips: String,
    pub size: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restore {
    /// Newest first. One without a number of clips cannot be restored, but an `encrypted` one needs
    /// only its password first: `lock::unlock` gives the key, and `check` with that key the number.
    pub rows: Vec<BackupRow>,
    pub proposed: Option<usize>,
    /// Why that one, or why there is none, and that files of others were left out.
    pub why: String,
    /// The language key of that reason, which tells them apart.
    pub reason: &'static str,
}

pub fn restore_list(lang: &Lang, files: Vec<BackupFile>, now: SystemTime) -> Restore {
    let mut files = files;
    let found = files.len();
    files.retain(|f| !f.foreign);
    let left_out = files.len() < found;
    files.sort_by_key(|f| std::cmp::Reverse(f.made));
    let opens = files.iter().position(|f| f.clips.is_some());
    // An empty one is proposed only when no other holds anything.
    let newest = files
        .iter()
        .position(|f| f.clips.is_some_and(|n| n > 0))
        .or(opens);
    // The same measure as the one `backup_plan` keeps a backup by.
    let before_loss = newest.and_then(|at| {
        let held = files[at].clips?;
        files.iter().position(|f| {
            f.clips.is_some_and(|more| {
                more > held.saturating_mul(2) && more >= held.saturating_add(20)
            })
        })
    });
    let reason = match (before_loss, newest) {
        (Some(_), _) => "transfer.restore.before-loss",
        (None, Some(_)) if newest != opens => "transfer.restore.newest-with-clips",
        (None, Some(_)) => "transfer.restore.newest",
        (None, None) if files.is_empty() => "transfer.restore.no-backups",
        (None, None) if files.iter().any(|f| f.encrypted) => {
            "transfer.restore.none-without-password"
        }
        (None, None) => "transfer.restore.none-opens",
    };
    let mut why = lang.say(reason, &[]);
    if left_out {
        why = format!("{why} {}", lang.say("transfer.restore.foreign", &[]));
    }
    let rows = files.into_iter().map(|file| BackupRow {
        age: age(lang, file.made, now),
        clips: match file.clips {
            Some(clips) => lang.count("clips", clips, &[]),
            None if file.encrypted => lang.say("transfer.restore.needs-password", &[]),
            None => lang.say("transfer.restore.unreadable", &[]),
        },
        size: size(lang, file.size),
        file,
    });
    Restore {
        rows: rows.collect(),
        proposed: before_loss.or(newest),
        why,
        reason,
    }
}

/// The question before a restore. `present` is the number of clips of the history now.
pub fn restore_question(lang: &Lang, row: &BackupRow, present: u64) -> Vec<String> {
    let present = lang.count("clips", present, &[]);
    // `row.clips` says why there is no number, which is not one.
    let key = match row.file.clips {
        Some(_) => "transfer.restore.question",
        None => "transfer.restore.question-uncounted",
    };
    vec![
        lang.say(key, &[("age", &row.age), ("clips", &row.clips)]),
        lang.say("transfer.restore.present", &[("clips", &present)]),
        lang.say("transfer.restore.kept", &[]),
    ]
}

/// Whether a line of a list of files stays on this computer. What is not plainly local does not.
fn is_local(line: &str) -> bool {
    // The writers split a `file:` line at `/` only, so a backslash can end up in the host.
    let scheme = line.get(..5);
    if scheme.is_some_and(|s| s.eq_ignore_ascii_case("file:")) && line.contains('\\') {
        return false;
    }
    let line = line.replace('\\', "/");
    let path = match line.get(..5) {
        Some(scheme) if scheme.eq_ignore_ascii_case("file:") => {
            let rest = &line[5..];
            let path = match rest.strip_prefix("//") {
                Some(rest) => {
                    let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
                    if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                        return false;
                    }
                    path
                }
                None => rest,
            };
            percent_decode(path).replace('\\', "/")
        }
        _ => {
            let b = line.as_bytes();
            let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && &b[1..3] == b":/";
            if !drive && !line.starts_with('/') {
                return false;
            }
            line
        }
    };
    // `/??/` is how Windows itself spells a path that can lead to a share.
    !path.starts_with("//") && !path.starts_with("/??/")
}

/// An escape that is not one stays as it is.
fn percent_decode(text: &str) -> String {
    let mut parts = text.split('%');
    let mut out = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        let hex = part
            .get(..2)
            .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
        match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                out.extend_from_slice(&part.as_bytes()[2..]);
            }
            None => {
                out.push(b'%');
                out.extend_from_slice(part.as_bytes());
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// The reasons of the readers and of `screen`, in the order they are told.
const REASONS: [(&str, &str); 12] = [
    ("it is too large", "too-large"),
    ("nothing is stored for it", "nothing"),
    ("it is empty", "empty"),
    ("its name is missing or too long", "name"),
    ("there are too many", "too-many"),
    ("the formatted text is damaged", "formatted"),
    ("the picture is damaged or of an unknown type", "picture"),
    ("the list of files is damaged", "files"),
    ("it is damaged", "damaged"),
    ("it is in too many groups inside each other", "too-deep"),
    ("it was to be deleted soon", "soon"),
    (ON_ANOTHER_COMPUTER, "other-computer"),
];

fn summary(lang: &Lang, added: u64, merged: u64, skipped: &[&str]) -> Vec<String> {
    let added = lang.count("transfer.added", added, &[]);
    let mut lines = vec![match merged {
        0 => added,
        n => format!("{added} {}", lang.count("transfer.merged", n, &[])),
    }];
    if skipped.is_empty() {
        return lines;
    }
    let count = |wanted: Option<&str>| {
        let same = |why: &&&str| {
            let known = REASONS.iter().find(|(reason, _)| reason == *why);
            known.map(|(_, key)| *key) == wanted
        };
        skipped.iter().filter(same).count()
    };
    let known = REASONS.iter().map(|(_, key)| Some(*key));
    let reasons: Vec<String> = known
        .chain([None])
        .filter_map(|key| {
            let n = count(key);
            let key = format!("transfer.why.{}", key.unwrap_or("unknown"));
            (n > 0).then(|| lang.say(&key, &[("count", &n.to_string())]))
        })
        .collect();
    let reasons = reasons.join("; ");
    lines.push(lang.count(
        "transfer.skipped",
        skipped.len() as u64,
        &[("reasons", &reasons)],
    ));
    if skipped.contains(&ON_ANOTHER_COMPUTER) {
        lines.push(lang.say("transfer.again", &[]));
    }
    lines
}

pub(crate) fn age(lang: &Lang, made: SystemTime, now: SystemTime) -> String {
    let Ok(age) = now.duration_since(made) else {
        return lang.say("transfer.age.future", &[]);
    };
    let minutes = age.as_secs() / 60;
    match minutes {
        0 => lang.say("transfer.age.now", &[]),
        1..60 => lang.count("transfer.age.minutes", minutes, &[]),
        60..2880 => lang.count("transfer.age.hours", minutes / 60, &[]),
        _ => lang.count("transfer.age.days", minutes / 1440, &[]),
    }
}

pub(crate) fn size(lang: &Lang, bytes: u64) -> String {
    let (unit, per) = match bytes {
        0..0x10_0000 => ("KB", 1u64 << 10),
        0x10_0000..0x4000_0000 => ("MB", 1 << 20),
        _ => ("GB", 1 << 30),
    };
    let number = if per == 1 << 10 {
        bytes.div_ceil(per).to_string()
    } else {
        format!("{:.1}", bytes as f64 / per as f64)
    };
    let number = if lang.code() == "de" {
        number.replace('.', ",")
    } else {
        number
    };
    format!("{number} {unit}")
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use hoardling_core::{Capture, Origin};

    use super::*;
    use crate::data_folder::tests::give_away;

    fn en() -> Lang {
        Lang::new("en", &[])
    }

    fn files(data: &str) -> Format {
        Format {
            name: "text/uri-list".into(),
            data: data.into(),
        }
    }

    fn format(name: &str, data: impl Into<Vec<u8>>) -> Format {
        Format {
            name: name.into(),
            data: data.into(),
        }
    }

    #[test]
    fn only_names_our_reading_could_make_are_taken() {
        for name in [
            "mac:CorePasteboardFlavorType 0x6675726C",
            "mac:Apple URL pasteboard type",
            "mac:NSStringPboardType",
            "mac:NSFilenamesPboardType#2",
            "mac:NeXT smart paste pasteboard type",
            "mac:dyn.ah62d4rv4gu8y",
            "mac:public.file-url",
            "mac:public.tiff",
            "mac:org.nspasteboard.source",
            "mac:cc.tinywifi.hoardling.own",
            "win:DataObject",
            "win:link source",
            "win:Embedded Object",
            "win:Custom Link Source",
            "win:#15",
            "win:Hoardling Own",
            "win:Chromium internal source URL",
            "win:HTML Format",
            "win:FileNameW",
        ] {
            assert!(
                screen(clip(vec![format(name, "x")]), true).is_err(),
                "{name}"
            );
        }
        for name in [
            "text/html",
            "text/rtf",
            "mac:public.html#2",
            "mac:com.adobe.pdf",
            "win:Csv",
        ] {
            assert!(
                screen(clip(vec![format(name, "x")]), false).is_ok(),
                "{name}"
            );
        }
    }

    #[test]
    fn an_address_of_a_server_is_judged_like_a_file_list() {
        let wide = |text: &str| -> Vec<u8> {
            let units = text.encode_utf16().chain([0]);
            units.flat_map(u16::to_le_bytes).collect()
        };
        for address in [
            "file://server/a",
            "SMB://server/a",
            "//server/a",
            r"\\server\a",
        ] {
            for format in [
                format("win:UniformResourceLocatorW", wide(address)),
                format("win:uniformresourcelocator", format!("{address}\0")),
                format("mac:public.url", address),
                format("mac:public.url#2", address),
                format("mac:public.url#1024", address),
            ] {
                assert!(names_other_computer(&format), "{} {address}", format.name);
            }
        }
        for address in ["https://example.com/a", "file:///C:/a", "mailto:a@b.c"] {
            let url = format("win:UniformResourceLocatorW", wide(address));
            assert!(!names_other_computer(&url), "{address}");
        }
    }

    #[test]
    fn the_ditto_offer_has_a_question() {
        let entry = crate::help::entry("import-ditto").unwrap();
        for lang in [en(), Lang::new("de", &[])] {
            let question = lang.say("transfer.offer-ditto", &[]);
            assert!(question.contains('?'), "{question}");
            assert!(question.contains(lang.label(entry)), "{question}");
        }
    }

    #[test]
    fn words_say_what_happens_in_plain_terms() {
        let done = Import::Done {
            added: 0,
            merged: 0,
            skipped: vec!["its name is missing or too long", "there are too many"],
        };
        let skipped = &done.lines(&en())[1];
        assert!(skipped.contains("unusable name"), "{skipped}");
        assert!(!skipped.contains("format"), "{skipped}");
        let label = en().say("transfer.other-computers", &[]);
        assert!(!label.contains('.'), "{label}");
        let warning = en().say("transfer.other-computers-warning", &[]);
        assert!(warning.contains("sign-in"), "{warning}");
        let now = SystemTime::UNIX_EPOCH;
        let de = Lang::new("de", &[]);
        let later = now + Duration::from_secs(60);
        assert_eq!(age(&de, later, now), "mit einem Zeitpunkt in der Zukunft");
        let list = restore_list(&en(), vec![backup(1, Some(3), later)], later);
        let question = restore_question(&en(), &list.rows[0], 9).join(" ");
        assert!(
            question.contains("This replaces your history. The old one is kept beside it."),
            "{question}"
        );
    }

    #[test]
    fn an_empty_backup_is_not_proposed_over_one_with_clips() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000_000);
        let files = vec![backup(1, Some(0), now), backup(2, Some(15), now)];
        let list = restore_list(&en(), files, now);
        assert_eq!(list.proposed, Some(1));
        assert!(list.why.contains("holds clips"), "{}", list.why);
        let empty = restore_list(&en(), vec![backup(1, Some(0), now)], now);
        assert_eq!(empty.proposed, Some(0));
    }

    fn clip(formats: Vec<Format>) -> Incoming {
        Incoming {
            capture: Capture {
                formats,
                source_app: None,
                at: 0,
                origin: Origin::default(),
            },
            group: Vec::new(),
            keep: false,
            title: Some("secret title".into()),
            app_name: None,
        }
    }

    #[test]
    fn a_file_is_known_by_its_first_bytes() {
        let kind = |head: &[u8]| file_kind(head, head.len() as u64);
        assert_eq!(kind(b"HOARDLNG\x01\0\0\0"), FileKind::Export);
        assert_eq!(kind(b"HOARDLNG\x02\0\0\0"), FileKind::TooNew);
        assert_eq!(kind(b"HOARDLNG\0\0\0\0"), FileKind::Other);
        assert_eq!(kind(b"HOARDLNG"), FileKind::Other);
        assert_eq!(kind(b"SQLite format 3\0rest"), FileKind::Database);
        let settings = b"# Hoardling settings, written by version 1.0.0\n";
        assert_eq!(kind(settings), FileKind::Settings);
        assert_eq!(
            kind(&[b"\xef\xbb\xbf", &settings[..]].concat()),
            FileKind::Settings
        );
        assert_eq!(kind(b""), FileKind::Other);
        assert_eq!(kind(b"hello"), FileKind::Other);
        let noise: Vec<u8> = (0..=255).cycle().take(4096).collect();
        assert_eq!(file_kind(&noise, 8192), FileKind::Encrypted);
        assert_eq!(file_kind(&noise, 8191), FileKind::Other);
    }

    #[test]
    fn server_names_are_found_however_they_are_written() {
        for list in [
            r"\\server\share",
            r"file://\server/share",
            r"file://\server\share/a",
            "//server/share",
            r"\/server\share",
            "file://server/share/a.txt",
            "FILE://Server/a",
            "file:////server/share",
            r"file:\\server\share",
            r"file:///\\server\share",
            "file:///%5C%5Cserver/a",
            "file:///%2F%2Fserver/a",
            "file://localhost//server/a",
            r"file:///\??\UNC\server\a",
            "file://%6cocalhost/a",
            "smb://server/share",
            "file:///C:/ok\r\n  file://server/x  ",
            "# c\nfile:///tmp/a\n//server/x",
        ] {
            assert!(names_other_computer(&files(list)), "{list}");
        }
    }

    #[test]
    fn local_lists_of_both_systems_pass() {
        for list in [
            "file:///C:/Users/a/b.txt\r\nfile:///D:/x%20y",
            "file:///Users/a/b.txt",
            "file://localhost/tmp/a",
            "FILE:///tmp/a%2",
            "file:/tmp/a",
            r"C:\a\b",
            "/home/a",
            "# file://server/comment\n",
            "",
        ] {
            assert!(!names_other_computer(&files(list)), "{list}");
        }
        let other = Format {
            name: "text/plain".into(),
            data: r"\\server\share".into(),
        };
        assert!(!names_other_computer(&other));
        let mac = Format {
            name: "Mac:Public.File-URL#3".into(),
            data: "file://server/a".into(),
        };
        assert!(names_other_computer(&mac));
    }

    #[test]
    fn a_clip_naming_a_server_is_left_out_unless_wanted() {
        let remote = clip(vec![files("file://server/a")]);
        let skipped = screen(remote.clone(), false).unwrap_err();
        assert_eq!(skipped.why, ON_ANOTHER_COMPUTER);
        assert!(!skipped.what.contains("secret"));
        assert_eq!(screen(remote.clone(), true), Ok(remote));
    }

    #[test]
    fn lists_that_cannot_be_checked_are_never_taken() {
        let shell = Format {
            name: "win:shell idlist array\0x".into(),
            data: vec![1],
        };
        let both = clip(vec![files("file:///tmp/a"), shell.clone()]);
        let kept = screen(both, true).unwrap();
        assert_eq!(kept.capture.formats, [files("file:///tmp/a")]);
        assert!(screen(clip(vec![shell]), true).is_err());
    }

    #[test]
    fn import_says_what_will_happen_and_how_far_it_is() {
        let ask = Import::Ask {
            source: Source::Ditto,
            clips: Some(1),
            other_computers: false,
        };
        let lines = ask.lines(&en()).join("\n");
        assert!(lines.contains("1 clip"), "{lines}");
        assert!(lines.contains("only read"), "{lines}");
        let running = |total, stopping| {
            Import::Running {
                done: 3,
                total,
                stopping,
            }
            .lines(&en())
            .join(" ")
        };
        assert_eq!(running(Some(10), false), "3 of 10 clips read");
        assert_eq!(running(None, false), "3 clips read");
        assert!(running(None, true).starts_with("Stopping"));
        assert!(Import::Cancelled.lines(&en())[0].contains("as it was"));
    }

    #[test]
    fn import_shows_counts_and_reasons() {
        let done = Import::Done {
            added: 2,
            merged: 1,
            skipped: vec![
                "it is too large",
                "the picture is damaged or of an unknown type",
                "it is too large",
                "something new",
                ON_ANOTHER_COMPUTER,
            ],
        };
        let lines = done.lines(&en());
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert_eq!(
            lines[0],
            "Added 2 clips. Merged 1 clip with one you already had, whose content and formatting stayed \
             as they were."
        );
        assert_eq!(
            lines[1],
            "Skipped 5 clips or parts of clips: too large: 2; damaged picture: 1; \
             lists files on another computer: 1; other reasons: 1."
        );
        assert!(
            lines[2].contains("import the same file again"),
            "{}",
            lines[2]
        );
        let clean = Import::Done {
            added: 0,
            merged: 0,
            skipped: Vec::new(),
        };
        assert_eq!(clean.lines(&en()).len(), 1);
    }

    #[test]
    fn every_reason_of_the_reader_has_words() {
        for why in [
            "it is too large",
            "nothing is stored for it",
            "it is empty",
            "its name is missing or too long",
            "there are too many",
            "the formatted text is damaged",
            "the picture is damaged or of an unknown type",
            "the list of files is damaged",
            "it is damaged",
            "it is in too many groups inside each other",
            "it was to be deleted soon",
        ] {
            let done = Import::Done {
                added: 0,
                merged: 0,
                skipped: vec![why],
            };
            let lines = done.lines(&Lang::new("de", &[])).join(" ");
            assert!(
                !lines.contains("transfer.") && !lines.contains("andere Gründe"),
                "{lines}"
            );
        }
    }

    #[test]
    fn every_failure_has_its_own_sentence_in_both_languages() {
        use Failure::*;
        let all = [
            Missing,
            Full,
            Locked,
            NotAllowed,
            NotOurs,
            SettingsFile,
            TooNew,
            Damaged,
            Altered,
            TooSlow,
            Encrypted,
            DittoEncrypted,
            DittoUnknownVersion,
            Unexpected,
        ];
        for lang in [en(), Lang::new("de", &[])] {
            let mut said: Vec<String> = all.iter().map(|f| f.sentence(&lang)).collect();
            assert!(said.iter().all(|s| !s.contains("transfer.")), "{said:?}");
            said.sort();
            said.dedup();
            assert_eq!(said.len(), all.len());
        }
        assert_eq!(Import::Failed(Full).lines(&en()), [Full.sentence(&en())]);
    }

    #[test]
    fn errors_become_failures() {
        use io::ErrorKind as K;
        for (kind, failure) in [
            (K::NotFound, Failure::Missing),
            (K::StorageFull, Failure::Full),
            (K::ResourceBusy, Failure::Locked),
            (K::PermissionDenied, Failure::NotAllowed),
            (K::InvalidData, Failure::Damaged),
            (K::Other, Failure::Unexpected),
        ] {
            assert_eq!(Failure::from_io(&kind.into()), failure);
        }
        let from = Failure::from_archive;
        assert_eq!(from(&ArchiveError::NotAnArchive), Failure::NotOurs);
        assert_eq!(from(&ArchiveError::NewerVersion(2)), Failure::TooNew);
        assert_eq!(from(&ArchiveError::Truncated), Failure::Damaged);
        assert_eq!(
            from(&ArchiveError::Io(K::NotFound.into())),
            Failure::Missing
        );
    }

    #[test]
    fn export_names_the_file_and_warns() {
        assert_eq!(
            export_name(Form::Hoard, "2026-12-25"),
            "hoardling-export-2026-12-25.hoard"
        );
        assert_eq!(export_name(Form::Text, "d"), "hoardling-export-d.txt");
        assert_eq!(export_name(Form::Csv, "d"), "hoardling-export-d.csv");
        for form in [Form::Hoard, Form::Text, Form::Csv] {
            let notes = export_notes(&en(), form, 2).join(" ");
            assert!(notes.contains("2 clips"), "{notes}");
            assert!(notes.contains("not encrypted"), "{notes}");
        }
        assert!(export_notes(&en(), Form::Hoard, 1)[1].contains("pins"));
        assert!(export_notes(&en(), Form::Csv, 1)[1].contains("images"));
        assert_eq!(export_done(&en(), 1, 0), "Exported 1 clip.");
        assert!(export_done(&en(), 3, 2).contains("2 clips"));
    }

    #[test]
    fn export_offers_the_selection_first() {
        let choices = export_choices(&en(), 2, 9);
        assert_eq!(choices[0].0, What::Selected);
        assert!(choices[1].1.contains("9 clips"), "{choices:?}");
        assert_eq!(export_choices(&en(), 0, 9).len(), 1);
        for form in [Form::Hoard, Form::Text, Form::Csv] {
            assert!(!form.label(&en()).contains("transfer."));
        }
    }

    fn backup(hours: u64, clips: Option<u64>, now: SystemTime) -> BackupFile {
        BackupFile {
            path: PathBuf::from(format!("{hours}.db")),
            made: now - Duration::from_secs(hours * 3600),
            size: 1_572_864,
            clips,
            foreign: false,
            encrypted: false,
        }
    }

    #[test]
    fn a_backup_of_another_account_is_neither_listed_nor_proposed() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000_000);
        let theirs = BackupFile {
            foreign: true,
            ..backup(2, Some(5000), now)
        };
        for (code, told) in [("en", "another account"), ("de", "anderen Konto")] {
            let lang = Lang::new(code, &[]);
            let files = vec![backup(1, Some(3), now), theirs.clone()];
            let list = restore_list(&lang, files, now);
            assert_eq!((list.rows.len(), list.proposed), (1, Some(0)));
            assert_eq!(list.rows[0].file, backup(1, Some(3), now));
            assert!(list.why.contains(told), "{}", list.why);
            let none = restore_list(&lang, vec![theirs.clone()], now);
            assert_eq!(none.proposed, None);
            assert!(none.why.contains(told), "{}", none.why);
            let all_ours = restore_list(&lang, vec![backup(1, Some(3), now)], now);
            assert!(!all_ours.why.contains(told), "{}", all_ours.why);
        }
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn a_file_of_another_account_is_not_even_opened() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hoardling-backup-1.db");
        std::fs::write(&path, "12345").unwrap();
        let look = || BackupFile::look(path.clone(), SystemTime::now(), |_| Some(9)).unwrap();
        let ours = look();
        assert_eq!((ours.size, ours.clips, ours.foreign), (5, Some(9), false));
        give_away(&path);
        let theirs = look();
        assert_eq!((theirs.clips, theirs.foreign), (None, true));
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn a_backup_with_its_key_file_is_encrypted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hoardling-backup-1.db");
        std::fs::write(&path, "").unwrap();
        std::fs::write(dir.path().join("hoardling-backup-2.db.key"), "").unwrap();
        let encrypted = || BackupFile::look(path.clone(), SystemTime::now(), |_| None);
        assert!(!encrypted().unwrap().encrypted);
        let key = dir.path().join("hoardling-backup-1.db.key");
        std::fs::write(&key, "").unwrap();
        assert!(encrypted().unwrap().encrypted);
        // Anybody could make a plain backup ask for a password with one.
        give_away(&key);
        assert!(!encrypted().unwrap().encrypted);
    }

    #[test]
    fn restore_proposes_the_newest_good_backup() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000_000);
        let list = restore_list(
            &en(),
            vec![
                backup(72, Some(90), now),
                backup(1, None, now),
                backup(2, Some(100), now),
            ],
            now,
        );
        let ages: Vec<&str> = list.rows.iter().map(|r| r.age.as_str()).collect();
        assert_eq!(ages, ["1 hour ago", "2 hours ago", "3 days ago"]);
        assert_eq!(list.proposed, Some(1));
        assert_eq!(list.rows[1].clips, "100 clips");
        assert_eq!(list.rows[1].size, "1.5 MB");
        assert!(list.why.contains("newest"), "{}", list.why);
        let de = restore_list(&Lang::new("de", &[]), vec![backup(1, Some(1), now)], now);
        assert_eq!(de.rows[0].size, "1,5 MB");
    }

    #[test]
    fn restore_proposes_the_backup_from_before_a_loss() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000_000);
        let files = vec![
            backup(1, Some(3), now),
            backup(2, Some(500), now),
            backup(3, Some(900), now),
        ];
        let list = restore_list(&en(), files, now);
        assert_eq!(list.proposed, Some(1));
        assert!(list.why.contains("far more"), "{}", list.why);
        let none = restore_list(&en(), vec![backup(1, None, now)], now);
        assert_eq!(none.proposed, None);
        assert!(!none.why.is_empty());
        assert!(!restore_list(&en(), Vec::new(), now).why.is_empty());
    }

    // On a new computer no key of a backup is known, though each one opens with its password.
    #[test]
    fn an_encrypted_backup_asks_for_its_password() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000_000);
        let locked = BackupFile {
            encrypted: true,
            ..backup(1, None, now)
        };
        for (code, word) in [("en", "password"), ("de", "Passwort")] {
            let lang = Lang::new(code, &[]);
            let list = restore_list(&lang, vec![locked.clone(), backup(2, None, now)], now);
            assert_eq!(list.proposed, None);
            assert!(list.why.contains(word), "{}", list.why);
            assert!(list.rows[0].clips.contains(word), "{:?}", list.rows[0]);
            assert!(!list.rows[1].clips.contains(word), "{:?}", list.rows[1]);
            let damaged = restore_list(&lang, vec![backup(2, None, now)], now);
            assert!(!damaged.why.contains(word), "{}", damaged.why);
        }
    }

    #[test]
    fn restore_keeps_the_present_history() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000_000);
        let list = restore_list(&en(), vec![backup(48, Some(7), now)], now);
        let question = restore_question(&en(), &list.rows[0], 9).join(" ");
        for part in ["2 days ago", "7 clips", "9 clips", "kept beside"] {
            assert!(question.contains(part), "{question}");
        }
    }
}
