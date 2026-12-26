//! "Read text in this image" and "Save image as a file", without the window.

use crate::lang::Lang;
use hoardling_core::transform::timestamp;
use hoardling_core::{Capture, ClipId, Format, Incoming, Origin};
use hoardling_sys::ocr::OcrError;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

const PNG: &str = "image/png";

/// The one reading that may be under way. The app keeps it, not the window, so
/// that closing the window leaves a job alone.
#[derive(Default)]
pub struct Reading(Option<(ClipId, Weak<AtomicBool>)>);

/// Holds the picture until the text is read. Dropping it frees the place for
/// the next job.
pub struct Job {
    picture: ClipId,
    png: Vec<u8>,
    cancel: Arc<AtomicBool>,
}

pub struct Finished {
    picture: ClipId,
    text: Result<String, OcrError>,
    cancel: Arc<AtomicBool>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A new clip to store, read from the picture of the clip `picture`.
    Clip {
        picture: ClipId,
        clip: Incoming,
    },
    NoText,
    Cancelled,
    /// A sentence for the person.
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    Busy,
    NoPicture,
}

impl Refused {
    pub fn said(self, lang: &Lang) -> String {
        let key = match self {
            Refused::Busy => "images.busy",
            Refused::NoPicture => "images.no-picture",
        };
        lang.say(key, &[])
    }
}

impl Reading {
    /// A second job is refused while one is under way, not queued.
    pub fn start(&mut self, clip: ClipId, formats: Vec<Format>) -> Result<Job, Refused> {
        if self.working().is_some() {
            return Err(Refused::Busy);
        }
        let picture = formats.into_iter().find(|f| f.name == PNG);
        let png = picture.ok_or(Refused::NoPicture)?.data;
        let cancel = Arc::new(AtomicBool::new(false));
        self.0 = Some((clip, Arc::downgrade(&cancel)));
        Ok(Job {
            picture: clip,
            png,
            cancel,
        })
    }

    /// The clip that is being read, from `start` until `Finished::outcome`.
    pub fn working(&self) -> Option<ClipId> {
        let (clip, cancel) = self.0.as_ref()?;
        (cancel.strong_count() > 0).then_some(*clip)
    }

    /// `false` when there was nothing to cancel.
    pub fn cancel(&self) -> bool {
        let cancel = self.0.as_ref().and_then(|(_, cancel)| cancel.upgrade());
        cancel.is_some_and(|cancel| !cancel.swap(true, Ordering::Relaxed))
    }
}

impl Job {
    /// Blocks until the text is read, so call it on a worker thread. The app
    /// passes `reader::read_text`, which does the work in a child process.
    pub fn run(
        self,
        read: impl FnOnce(&[u8], &AtomicBool) -> Result<String, OcrError>,
    ) -> Finished {
        Finished {
            picture: self.picture,
            text: read(&self.png, &self.cancel),
            cancel: self.cancel,
        }
    }
}

impl Finished {
    /// Call it on the thread that calls `Reading::cancel`, just before storing,
    /// so that a cancel that came late still leaves no clip. Before storing a
    /// `Clip`, check that the clip it was read from is still there.
    pub fn outcome(self, at: i64, lang: &Lang) -> Outcome {
        if self.cancel.load(Ordering::Relaxed) {
            return Outcome::Cancelled;
        }
        match self.text {
            Ok(text) if text.trim().is_empty() => Outcome::NoText,
            Ok(text) => Outcome::Clip {
                picture: self.picture,
                clip: Incoming {
                    capture: Capture {
                        formats: vec![Format {
                            name: "text/plain".into(),
                            data: text.into_bytes(),
                        }],
                        source_app: None,
                        at,
                        origin: Origin::default(),
                    },
                    group: Vec::new(),
                    keep: false,
                    title: Some(lang.say("images.title", &[])),
                    app_name: None,
                },
            },
            Err(OcrError::NoLanguage) => {
                let key = if cfg!(windows) {
                    "images.no-language-windows"
                } else {
                    "images.no-language"
                };
                Outcome::Failed(lang.say(key, &[]))
            }
            Err(OcrError::BadImage) => Outcome::Failed(lang.say("images.not-readable", &[])),
            Err(OcrError::Failed(reason)) => {
                Outcome::Failed(lang.say("images.not-read", &[("reason", &reason)]))
            }
        }
    }
}

#[derive(Debug)]
pub enum SaveError {
    NoPicture,
    /// Ask the person, then call `save` again with `replace`.
    Exists,
    /// The chosen name is that of a folder.
    Folder,
    /// The file that is there could not be replaced.
    NotReplaced(io::Error),
    Failed(io::Error),
}

impl SaveError {
    pub fn said(&self, lang: &Lang) -> String {
        let key = match self {
            SaveError::NoPicture => return Refused::NoPicture.said(lang),
            SaveError::Exists => "images.exists",
            SaveError::Folder => "images.folder",
            SaveError::NotReplaced(_) => "images.not-replaced",
            // Only the kind: the error itself can name the temporary file.
            SaveError::Failed(e) => {
                let reason = io::Error::from(e.kind()).to_string();
                return lang.say("images.not-saved", &[("reason", &reason)]);
            }
        };
        lang.say(key, &[])
    }
}

/// The local date and time of the clip, and nothing of what it holds.
pub fn suggested_name(used_at: i64, utc_offset_minutes: i32) -> String {
    let second = used_at.div_euclid(1000).rem_euclid(60);
    let time = timestamp(used_at, utc_offset_minutes).replace(':', ".");
    format!("{time}.{second:02}.png")
}

/// Writes the stored PNG as it is. A clip holds its picture in no other format,
/// since capture and import turn pictures into PNG.
pub fn save(path: &Path, formats: &[Format], replace: bool) -> Result<(), SaveError> {
    let picture = formats.iter().find(|f| f.name == PNG);
    let png = &picture.ok_or(SaveError::NoPicture)?.data;
    write_whole(path, replace, |file| file.write_all(png))
}

// The file appears complete or not at all: it is written under another name in
// the same folder, which is removed again if anything fails.
fn write_whole(
    path: &Path,
    replace: bool,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> Result<(), SaveError> {
    #[cfg(windows)]
    let path = &verbatim(path);
    if path.symlink_metadata().is_ok_and(|found| found.is_dir()) {
        return Err(SaveError::Folder);
    }
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    let mut builder = tempfile::Builder::new();
    builder.prefix(".hoardling-").suffix(".tmp");
    // Without this only the user could open the saved picture.
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    let mut new = builder
        .tempfile_in(folder.unwrap_or(Path::new(".")))
        .map_err(SaveError::Failed)?;
    write(new.as_file_mut())
        .and_then(|()| match new.as_file().sync_all() {
            // macOS says this for drives that cannot sync, though the write worked.
            Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(()),
            synced => synced,
        })
        .map_err(SaveError::Failed)?;

    let done = if replace {
        new.persist(path)
    } else {
        new.persist_noclobber(path).or_else(|failed| {
            // Some drives, such as exFAT on macOS, cannot rename without
            // replacing. Looking first leaves only a very short gap there.
            let unsupported = failed.error.kind() == io::ErrorKind::Unsupported;
            if unsupported && path.symlink_metadata().is_err() {
                failed.file.persist(path)
            } else {
                Err(failed)
            }
        })
    };
    match done {
        Ok(_) => Ok(()),
        Err(e) if !replace && e.error.kind() == io::ErrorKind::AlreadyExists => {
            Err(SaveError::Exists)
        }
        Err(e) if replace && is_held(&e.error) => Err(SaveError::NotReplaced(e.error)),
        Err(e) => Err(SaveError::Failed(e.error)),
    }
}

fn is_held(e: &io::Error) -> bool {
    // 32 is how Windows says that another program has the file open.
    e.kind() == io::ErrorKind::PermissionDenied || cfg!(windows) && e.raw_os_error() == Some(32)
}

// `tempfile` hands paths to Windows as they are, which fails over 260
// characters. A canonical folder starts with `\\?\`, which lifts that limit.
#[cfg(windows)]
pub(crate) fn verbatim(path: &Path) -> PathBuf {
    let full = std::path::absolute(path).ok();
    full.and_then(|full| Some(full.parent()?.canonicalize().ok()?.join(full.file_name()?)))
        .unwrap_or_else(|| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const CLIP: ClipId = ClipId(7);
    // 2026-12-25 14:30:05 UTC.
    const AT: i64 = 1_798_209_005_250;
    const BYTES: &[u8] = b"\x89PNG\r\n\x1a\n\0\x01\r\n\xff not encoded again";

    fn picture() -> Vec<Format> {
        vec![Format {
            name: "image/png".into(),
            data: BYTES.to_vec(),
        }]
    }

    fn names(folder: &Path) -> Vec<String> {
        let entries = fs::read_dir(folder).unwrap();
        entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    fn english() -> Lang {
        Lang::new("en", &[])
    }

    fn outcome_of(read: Result<String, OcrError>) -> Outcome {
        let job = Reading::default().start(CLIP, picture()).unwrap();
        job.run(|_, _| read).outcome(AT, &english())
    }

    #[test]
    fn saved_file_equals_the_stored_bytes() {
        let dir = tempfile::tempdir().unwrap();
        save(&dir.path().join("a.png"), &picture(), false).unwrap();
        assert_eq!(fs::read(dir.path().join("a.png")).unwrap(), BYTES);
        assert_eq!(names(dir.path()), ["a.png"]);
    }

    #[test]
    fn existing_file_is_not_replaced_silently() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        fs::write(&path, "mine").unwrap();
        let refused = save(&path, &picture(), false);
        assert!(matches!(refused, Err(SaveError::Exists)));
        assert_eq!(fs::read(&path).unwrap(), b"mine");
        assert_eq!(names(dir.path()), ["a.png"]);
        save(&path, &picture(), true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), BYTES);
        assert_eq!(names(dir.path()), ["a.png"]);
    }

    #[test]
    fn a_write_that_fails_half_way_leaves_the_folder_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        let full = |file: &mut File| {
            file.write_all(b"half")?;
            Err(io::Error::from(io::ErrorKind::StorageFull))
        };
        assert!(matches!(
            write_whole(&path, false, full),
            Err(SaveError::Failed(_))
        ));
        assert!(names(dir.path()).is_empty());
        fs::write(&path, "mine").unwrap();
        assert!(write_whole(&path, true, full).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"mine");
        assert_eq!(names(dir.path()), ["a.png"]);
    }

    #[cfg(unix)]
    #[test]
    fn saved_file_has_the_usual_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode();
        fs::write(dir.path().join("plain"), "").unwrap();
        save(&dir.path().join("a.png"), &picture(), false).unwrap();
        assert_eq!(
            mode(&dir.path().join("a.png")),
            mode(&dir.path().join("plain"))
        );
    }

    #[test]
    fn a_folder_with_the_chosen_name_has_its_own_sentence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        fs::create_dir(&path).unwrap();
        for replace in [false, true] {
            let error = save(&path, &picture(), replace).unwrap_err();
            assert!(matches!(error, SaveError::Folder), "{error:?}");
            let said = error.said(&english());
            assert!(said.contains("folder"), "{said}");
        }
        assert_eq!(names(dir.path()), ["a.png"]);
    }

    // Only root may mark a file as unchangeable, and not every drive can.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_that_cannot_be_replaced_has_its_own_sentence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        fs::write(&path, "mine").unwrap();
        let chattr = |flag| {
            let mut chattr = std::process::Command::new("chattr");
            chattr
                .arg(flag)
                .arg(&path)
                .status()
                .is_ok_and(|s| s.success())
        };
        if !chattr("+i") {
            eprintln!("not tried: this machine cannot lock a file");
            return;
        }
        let saved = save(&path, &picture(), true);
        assert!(chattr("-i"));
        assert_refused(saved, &path);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_held_open_is_not_replaced() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.png");
        fs::write(&path, "mine").unwrap();
        // Shared for reading only, so nobody may delete or replace it.
        let held = File::options().read(true).share_mode(1).open(&path);
        let held = held.unwrap();
        let saved = save(&path, &picture(), true);
        drop(held);
        assert_refused(saved, &path);
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn assert_refused(saved: Result<(), SaveError>, path: &Path) {
        let error = saved.unwrap_err();
        assert!(matches!(error, SaveError::NotReplaced(_)), "{error:?}");
        let said = error.said(&english());
        assert!(said.contains("could not be replaced"), "{said}");
        assert_eq!(fs::read(path).unwrap(), b"mine");
        assert_eq!(names(path.parent().unwrap()), ["a.png"]);
    }

    #[cfg(windows)]
    #[test]
    fn a_path_over_260_characters_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("a".repeat(150)).join("b".repeat(150));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("a.png");
        save(&path, &picture(), false).unwrap();
        assert!(matches!(
            save(&path, &picture(), false),
            Err(SaveError::Exists)
        ));
        save(&path, &picture(), true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), BYTES);
        assert_eq!(names(&folder), ["a.png"]);
    }

    #[test]
    fn an_error_shows_no_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone").join("a.png");
        let error = save(&path, &picture(), false).unwrap_err();
        let sentence = error.said(&english());
        assert!(!sentence.contains(".hoardling"), "{sentence}");
        assert!(!sentence.contains("gone"), "{sentence}");
    }

    #[test]
    fn a_cancelled_job_is_over_before_the_next_one_starts() {
        let mut reading = Reading::default();
        let job = reading.start(CLIP, picture()).unwrap();
        assert!(reading.cancel());
        assert!(!reading.cancel(), "it was cancelled before");
        let second = reading.start(ClipId(8), picture());
        assert!(matches!(second, Err(Refused::Busy)));
        let finished = job.run(|_, _| Ok("words".into()));
        assert_eq!(finished.outcome(AT, &english()), Outcome::Cancelled);
        let job = reading.start(ClipId(8), picture()).unwrap();
        let outcome = job.run(|_, _| Ok("words".into())).outcome(AT, &english());
        assert!(matches!(outcome, Outcome::Clip { picture, .. } if picture == ClipId(8)));
    }

    #[test]
    fn a_clip_without_a_picture_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let text = vec![Format {
            name: "text/plain".into(),
            data: b"words".to_vec(),
        }];
        let saved = save(&dir.path().join("a.png"), &text, false);
        assert!(matches!(saved, Err(SaveError::NoPicture)));
        assert!(names(dir.path()).is_empty());
        let started = Reading::default().start(CLIP, text);
        assert!(matches!(started, Err(Refused::NoPicture)));
    }

    #[test]
    fn suggested_name_is_the_date_of_the_clip() {
        assert_eq!(suggested_name(AT, 0), "2026-12-25 14.30.05.png");
        assert_eq!(suggested_name(AT, 600), "2026-12-26 00.30.05.png");
        for odd in [i64::MIN, -1, i64::MAX] {
            let name = suggested_name(odd, -720);
            assert!(!name.contains(|c| r#"<>:"/\|?*"#.contains(c)), "{name}");
        }
    }

    #[test]
    fn read_text_becomes_a_new_clip() {
        let Outcome::Clip { picture, clip } = outcome_of(Ok("first\nsecond".into())) else {
            panic!("no clip");
        };
        assert_eq!(picture, CLIP);
        assert_eq!(clip.title.as_deref(), Some("Text from image"));
        assert_eq!(clip.capture.text(), Some("first\nsecond"));
        assert_eq!(clip.capture.at, AT);
        assert_eq!(clip.capture.source_app, None);
        assert_eq!(outcome_of(Ok(" \r\n\t".into())), Outcome::NoText);
    }

    #[test]
    fn cancel_leaves_no_clip() {
        let mut reading = Reading::default();
        // While the child runs.
        let job = reading.start(CLIP, picture()).unwrap();
        let finished = job.run(|_, cancel| {
            reading.cancel();
            assert!(cancel.load(Ordering::Relaxed));
            Err(OcrError::Failed("it was cancelled".into()))
        });
        assert_eq!(finished.outcome(AT, &english()), Outcome::Cancelled);
        // After the child was done, before the app stored anything.
        let job = reading.start(CLIP, picture()).unwrap();
        let finished = job.run(|_, _| Ok("words".into()));
        reading.cancel();
        assert_eq!(finished.outcome(AT, &english()), Outcome::Cancelled);
    }

    #[test]
    fn no_language_tells_what_to_install() {
        let Outcome::Failed(sentence) = outcome_of(Err(OcrError::NoLanguage)) else {
            panic!("not a failure");
        };
        assert!(sentence.contains("language"), "{sentence}");
        // Windows writes it with a capital.
        assert!(sentence.to_lowercase().contains("settings"), "{sentence}");
        let Outcome::Failed(sentence) = outcome_of(Err(OcrError::BadImage)) else {
            panic!("not a failure");
        };
        assert!(sentence.contains("too large"), "{sentence}");
        // A copied file holds no picture, so the advice is not to save one.
        assert!(sentence.contains("picture program"), "{sentence}");
    }

    #[test]
    fn closing_the_window_keeps_the_job() {
        let mut reading = Reading::default();
        let job = reading.start(CLIP, picture()).unwrap();
        // Closing the window drops nothing the job needs, so even this is safe.
        drop(reading);
        let worker = std::thread::spawn(|| {
            job.run(|png, cancel| {
                assert_eq!(png, BYTES);
                assert!(!cancel.load(Ordering::Relaxed));
                Ok("words".into())
            })
        });
        assert!(matches!(
            worker.join().unwrap().outcome(AT, &english()),
            Outcome::Clip { .. }
        ));
    }

    #[test]
    fn a_second_job_is_refused_until_the_first_is_over() {
        let mut reading = Reading::default();
        assert_eq!(reading.working(), None);
        let job = reading.start(CLIP, picture()).unwrap();
        assert_eq!(reading.working(), Some(CLIP));
        let second = reading.start(ClipId(8), picture());
        assert!(matches!(second, Err(Refused::Busy)));
        let finished = job.run(|_, _| Ok("words".into()));
        assert_eq!(reading.working(), Some(CLIP));
        finished.outcome(AT, &english());
        assert_eq!(reading.working(), None);
        // A job that was never run, as when the worker could not take it.
        drop(reading.start(CLIP, picture()).unwrap());
        assert!(reading.start(ClipId(8), picture()).is_ok());
    }
}
