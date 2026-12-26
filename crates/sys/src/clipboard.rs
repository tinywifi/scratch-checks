// What reading the clipboard has in common on both systems. They are the only
// callers of most of it, and neither exists elsewhere.
#![cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]

use std::fmt;
use std::iter;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hoardling_core::{Capture, Format, Origin, Seen, Source, Wanted, is_blank_text};

use crate::Error;

const OTHER_TEXTS: [&str; 3] = ["text/html", "text/rtf", "text/uri-list"];

/// What Excel for the web puts on the clipboard until it has the cells.
// shortcut: only the English text is known, and in other languages it is saved like
// any other copy. Add those once somebody has seen them.
const FETCHING: &str = "Retrieving data. Wait a few seconds and try to cut or copy again";
const MAX_BYTES: usize = 64 << 20;
const WAIT_STEP: Duration = Duration::from_millis(50);
/// An app that has nothing for us says so sooner, unless it has stopped answering.
#[cfg(any(target_os = "macos", test))]
const NO_ANSWER_AFTER: Duration = Duration::from_secs(2);

/// What else to find out about a copy, and how much of it to take. Leave out what no
/// rule needs and what is not recorded, since these can hold private text and cost
/// time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fields {
    pub title: bool,
    /// On Windows it can stand in the HTML format alone, which is asked for then
    /// even if a formats rule leaves it out. It is not part of the capture in that
    /// case.
    pub address: bool,
    /// Whether the rules have patterns. A copy without a plain text is refused then
    /// if one of its other texts cannot be read, since they could not judge it.
    pub judged: bool,
    /// The largest size of one format and of all of them together, as the other
    /// program delivers them: on Windows a text has two bytes for every letter there. A
    /// bitmap or a TIFF counts as the PNG that is made of it. What is over it is named
    /// in `Copied::too_large`.
    pub max_bytes: usize,
    /// Also a copy that is marked private, for a person who asks for it. Nothing of it may be kept.
    pub private: bool,
}

impl Default for Fields {
    fn default() -> Fields {
        Fields {
            title: false,
            address: false,
            judged: false,
            max_bytes: MAX_BYTES,
            private: false,
        }
    }
}

/// A format that was wanted and left out because the whole copy would have been over
/// `Fields::max_bytes`, or because it is a picture with more than 33.5 million pixels.
/// Its own size can be below the limit, so tell the person the limit and not the size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TooLarge {
    pub format: String,
    /// `None` if there was no room left, so that nobody has asked for it, or if a bitmap
    /// was given up on the way to a PNG. For a picture with too many pixels it is the
    /// unpacked size.
    pub bytes: Option<usize>,
}

/// Why there is no data of a format that a copy has.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) enum NoData {
    Missing,
    /// With its size if it is known.
    TooLarge(Option<usize>),
}

/// For `Clipboard::text`.
pub(crate) fn too_much_text() -> Error {
    Error::Os("the text is larger than a clip may be".into())
}

/// A copy and where it came from.
#[derive(Clone, PartialEq, Eq)]
pub struct Copied {
    /// Everything that `Wanted::reads` named, as far as it could be read. Once the
    /// rules have judged it, drop what `Wanted::keeps` refuses for any of the sources.
    pub capture: Capture,
    /// An empty one means that the system could not tell, and never that nobody
    /// has asked it.
    pub source: Source,
    /// macOS tells of a copy only a moment later. If other apps were in front in
    /// that time, these are the sources it would have as a copy of theirs.
    pub others: Vec<Source>,
    /// For `Clipboard::clear`. Asking for the number after the read could
    /// give that of a newer copy.
    pub number: i64,
    pub too_large: Vec<TooLarge>,
    /// The other formats that were wanted and are not in the capture: they came too
    /// slowly, not at all or broken.
    pub missing: Vec<String>,
}

impl Copied {
    /// Save the copy only if the rules allow it for each of them.
    pub fn sources(&self) -> impl Iterator<Item = &Source> {
        iter::once(&self.source).chain(&self.others)
    }
}

/// Without anything out of the clip.
impl fmt::Debug for Copied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Copied")
            .field("formats", &self.capture.formats.len())
            .field("source", &self.source)
            .field("others", &self.others.len())
            .field("too_large", &self.too_large)
            .field("missing", &self.missing)
            .finish()
    }
}

/// Which of the formats to read when several apps can have made the copy: what all
/// of them want, and every text that the patterns have to see for one of them.
// Windows always knows the one app.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn reads_for_all(wanted: &[Wanted], offered: &[&str], judged: bool) -> Vec<String> {
    let reads: Vec<_> = wanted.iter().map(|wanted| wanted.reads(offered)).collect();
    let is_read = |name: &&&str| {
        let mut wants = reads.iter().map(|reads| reads.contains(name));
        if judged && name.starts_with("text/") {
            wants.any(|wants| wants)
        } else {
            wants.all(|wants| wants)
        }
    };
    let names = offered.iter().filter(is_read);
    names.map(|name| name.to_string()).collect()
}

/// What was read of a copy.
pub(crate) struct Taken {
    pub(crate) formats: Vec<Format>,
    /// What `Wanted::reads` named.
    pub(crate) reads: Vec<String>,
    /// For every app that can have made the copy.
    pub(crate) wants: Vec<Wanted>,
    pub(crate) too_large: Vec<TooLarge>,
    pub(crate) number: i64,
}

pub(crate) type Read = Result<Option<Copied>, NotSaved>;

/// Why a copy that is wanted is not saved.
#[derive(Debug)]
pub(crate) enum NotSaved {
    TooLarge(Error),
    Other(Error),
}

impl From<Error> for NotSaved {
    fn from(error: Error) -> NotSaved {
        NotSaved::Other(error)
    }
}

impl From<NotSaved> for Error {
    fn from(not_saved: NotSaved) -> Error {
        let (NotSaved::TooLarge(error) | NotSaved::Other(error)) = not_saved;
        error
    }
}

/// Only names the program that the copy came from.
pub(crate) fn tell_private(want: &dyn Fn(&Source) -> Wanted, source: Source) {
    want(&Source {
        window_title: Seen::Missing,
        page_address: Seen::Missing,
        private: true,
        ..source
    });
}

pub(crate) fn assemble(
    taken: Taken,
    with: Fields,
    source: Source,
    others: Vec<Source>,
) -> Result<Option<Copied>, NotSaved> {
    let Taken {
        formats,
        reads,
        wants,
        mut too_large,
        number,
    } = taken;
    let not_saved = |what: &str, large: Option<&TooLarge>| {
        let error = |why| Error::Os(format!("{what} {why}, so it was not saved"));
        Err(match large {
            // A picture with too many pixels can be below the limit of the caller.
            Some(TooLarge { bytes, .. }) => {
                let limit = bytes.map_or(with.max_bytes, |bytes| bytes.min(with.max_bytes));
                NotSaved::TooLarge(error(format!("is larger than {} MB", limit >> 20)))
            }
            None => NotSaved::Other(error("could not be read".to_string())),
        })
    };
    if let Some(text) = missing_text(&formats, &reads, with.judged) {
        let large = too_large.iter().find(|large| large.format == text);
        return not_saved("the text of the last copy", large);
    }
    if formats.is_empty() && !reads.is_empty() {
        return not_saved("the last copy", too_large.first());
    }
    // Nobody misses what only a pattern had to see.
    let is_kept = |name: &str| wants.iter().all(|wanted| wanted.keeps(name));
    too_large.retain(|large| is_kept(&large.format));
    let mut missing: Vec<String> = Vec::new();
    for name in reads {
        let is_told = !is_kept(&name)
            || formats.iter().any(|format| format.name == name)
            || too_large.iter().any(|large| large.format == name)
            || missing.contains(&name);
        if !is_told {
            missing.push(name);
        }
    }
    let capture = Capture {
        formats,
        source_app: source_app(&source, cfg!(target_os = "macos")),
        at: now_ms(),
        origin: Origin::default(),
    };
    if capture.formats.iter().all(|format| format.data.is_empty()) || is_placeholder(&capture) {
        return Ok(None);
    }
    Ok(Some(Copied {
        capture,
        source,
        others,
        number,
        too_large,
        missing,
    }))
}

/// What the history keeps. The names on a Mac change with the language of the system,
/// and scripts and the list of apps that are never sent go by the identifier.
fn source_app(source: &Source, is_mac: bool) -> Option<String> {
    let (program, path) = (source.program.as_ref(), source.path.as_ref());
    let app = if is_mac {
        path.or(program)
    } else {
        program.or(path)
    };
    app.cloned()
}

/// Patterns look at the plain text, and at the other texts if there is none. If
/// one of those is missing they cannot tell, and would let the copy pass. Without
/// the plain text a copy is of little use in any case.
fn missing_text(formats: &[Format], reads: &[String], judged: bool) -> Option<&'static str> {
    let found = |name: &str| formats.iter().find(|format| format.name == name);
    let lacks = |name: &str| reads.iter().any(|read| read == name) && found(name).is_none();
    let is_blank = || found("text/plain").is_none_or(|plain| is_blank_text(&plain.data));
    if lacks("text/plain") {
        return Some("text/plain");
    }
    let other = OTHER_TEXTS.into_iter().find(|name| lacks(name));
    other.filter(|_| judged && is_blank())
}

fn now_ms() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |time| time.as_millis() as i64)
}

/// The real data comes as a new copy.
fn is_placeholder(capture: &Capture) -> bool {
    capture.text().is_some_and(|text| {
        let text = text.trim().trim_end_matches('.');
        text.eq_ignore_ascii_case(FETCHING)
    })
}

/// Reads on a thread of its own, which is given up after this time: the program that a
/// copy comes from can let us wait for its data for as long as it likes. `want` is
/// still asked on the thread of the caller.
// Windows has a limit for each of its calls.
#[cfg_attr(windows, allow(dead_code))]
pub(crate) fn read_within(
    limit: Duration,
    want: &dyn Fn(&Source) -> Wanted,
    read: impl FnOnce(&dyn Fn(&Source) -> Wanted) -> Read + Send + 'static,
) -> Read {
    enum Said {
        Asks(Source),
        Has(Read),
    }
    let (say, said) = mpsc::channel();
    let (answer, answers) = mpsc::channel();
    let ask = say.clone();
    let reader = move || {
        let want = |source: &Source| {
            let _ = ask.send(Said::Asks(source.clone()));
            // Nobody answers any more once it has been given up.
            answers.recv().unwrap_or_else(|_| Wanted::Nothing {
                rule: String::new(),
            })
        };
        let result = read(&want);
        let _ = say.send(Said::Has(result));
    };
    let spawned = thread::Builder::new().name("clipboard-read".into());
    if let Err(error) = spawned.spawn(reader) {
        let error = format!("cannot start clipboard-read: {error}");
        return Err(Error::Os(error).into());
    }
    let until = Instant::now() + limit;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match said.recv_timeout(left) {
            Ok(Said::Asks(source)) => {
                let _ = answer.send(want(&source));
            }
            Ok(Said::Has(result)) => return result,
            Err(error) => {
                let why = match error {
                    RecvTimeoutError::Timeout => {
                        "the program you copied from did not answer, so the copy was not saved"
                    }
                    RecvTimeoutError::Disconnected => "clipboard-read stopped unexpectedly",
                };
                return Err(Error::Os(why.into()).into());
            }
        }
    }
}

/// What the types of macOS are called in a clip. A copy there can have several items,
/// and the same type in each of them.
#[cfg(any(target_os = "macos", test))]
pub(crate) mod item_names {
    /// More than this are neither read nor written.
    pub(crate) const MAX_ITEMS: usize = 1024;

    /// The name in the first item that has the type. It only has a number if the type
    /// itself ends like one.
    pub(crate) fn first(ty: &str) -> String {
        match split_number(ty) {
            Some(_) => later(ty, 0),
            None => format!("mac:{ty}"),
        }
    }

    pub(crate) fn later(ty: &str, item: usize) -> String {
        format!("mac:{ty}#{}", item + 1)
    }

    /// The type and the item, counted from 0.
    pub(crate) fn parse(name: &str) -> Option<(&str, usize)> {
        let raw = name.strip_prefix("mac:")?;
        Some(split_number(raw).map_or((raw, 0), |(ty, number)| (ty, number - 1)))
    }

    fn split_number(raw: &str) -> Option<(&str, usize)> {
        let (ty, number) = raw.rsplit_once('#')?;
        let number = number.parse().ok()?;
        (1..=MAX_ITEMS).contains(&number).then_some((ty, number))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn every_name_leads_back_to_its_type_and_item() {
            assert_eq!(first("public.png"), "mac:public.png");
            assert_eq!(later("public.png", 1), "mac:public.png#2");
            for ty in [
                "public.png",
                "a#b",
                "a#0",
                "a#1",
                "a#2",
                "a#+2",
                "a#02",
                "a#2#3",
                "a#1024",
                "a#1025",
                "a#",
                "#2",
                "",
            ] {
                assert_eq!(parse(&first(ty)), Some((ty, 0)), "{ty}");
                for item in [1, 2, MAX_ITEMS - 1] {
                    assert_eq!(parse(&later(ty, item)), Some((ty, item)), "{ty}");
                }
            }
            assert_eq!(parse("win:x#2"), None);
        }
    }
}

/// What the app that copied was asked for.
#[cfg(any(target_os = "macos", test))]
#[derive(Default)]
pub(crate) struct Reads {
    pub(crate) tried: usize,
    pub(crate) got: usize,
    pub(crate) has_no_answer: bool,
}

#[cfg(any(target_os = "macos", test))]
impl Reads {
    /// If an app never delivers what it has promised, macOS gives up on it, but takes no
    /// limit from us and does not say after how long. So we wait for that only once, and
    /// then ask for nothing more.
    pub(crate) fn ask<T>(&mut self, get: impl FnOnce() -> Option<T>) -> Option<T> {
        if self.has_no_answer {
            return None;
        }
        self.tried += 1;
        let started = Instant::now();
        let data = get();
        match data {
            Some(_) => self.got += 1,
            None => self.has_no_answer = started.elapsed() > NO_ANSWER_AFTER,
        }
        data
    }
}

/// Keeps a flag up until it is dropped, which a panic does too.
pub(crate) struct Raised(&'static AtomicBool);

impl Raised {
    pub(crate) fn new(flag: &'static AtomicBool) -> Raised {
        flag.store(true, Ordering::SeqCst);
        Raised(flag)
    }
}

impl Drop for Raised {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// Ends early with `false` once `go_on` says no.
pub(crate) fn wait(time: Duration, go_on: impl Fn() -> bool) -> bool {
    let until = Instant::now() + time;
    loop {
        if !go_on() {
            return false;
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        thread::sleep(left.min(WAIT_STEP));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FETCHING_TEXT: &str =
        "Retrieving data. Wait a few seconds and try to cut or copy again.\r\n";

    fn format(name: &str, data: &[u8]) -> Format {
        Format {
            name: name.to_string(),
            data: data.to_vec(),
        }
    }

    fn taken(formats: Vec<Format>, reads: &[&str]) -> Taken {
        Taken {
            formats,
            reads: reads.iter().map(|name| name.to_string()).collect(),
            wants: vec![Wanted::All],
            too_large: Vec::new(),
            number: 7,
        }
    }

    fn copied(formats: &[(&str, &str)]) -> Result<Option<Copied>, NotSaved> {
        let formats = formats.iter();
        let formats = formats
            .map(|(name, text)| format(name, text.as_bytes()))
            .collect();
        let taken = taken(formats, &[]);
        assemble(taken, Fields::default(), Source::default(), Vec::new())
    }

    #[test]
    fn a_placeholder_is_not_a_copy() {
        for text in [FETCHING_TEXT, &FETCHING_TEXT.to_uppercase()] {
            let read = copied(&[("text/html", "<table>"), ("text/plain", text)]);
            assert_eq!(read.unwrap(), None);
        }
        let about = format!("Excel said: {FETCHING_TEXT}");
        let read = copied(&[("text/plain", &about)]).unwrap().unwrap();
        assert_eq!(read.capture.text(), Some(&*about));
    }

    #[test]
    fn waiting_ends_early_when_there_is_no_need_any_more() {
        let started = Instant::now();
        let time = Duration::from_millis(120);
        assert!(wait(time, || true));
        assert!(started.elapsed() >= time);

        let started = Instant::now();
        let go_on = || started.elapsed() < time;
        assert!(!wait(Duration::from_secs(20), go_on));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_read_that_takes_too_long_is_given_up() {
        let limit = Duration::from_secs(20);
        let read = |want: &dyn Fn(&Source) -> Wanted| {
            let source = Source {
                program: Some("Mail".into()),
                ..Source::default()
            };
            assert!(want(&source) == Wanted::All);
            assert!(matches!(want(&Source::default()), Wanted::Nothing { .. }));
            copied(&[("text/plain", "hi")])
        };
        let here = thread::current().id();
        let want = |source: &Source| {
            assert_eq!(thread::current().id(), here);
            match source.program {
                Some(_) => Wanted::All,
                None => Wanted::Nothing { rule: "x".into() },
            }
        };
        let found = read_within(limit, &want, read).unwrap().unwrap();
        assert_eq!(found.capture.text(), Some("hi"));

        let (tell, late) = mpsc::channel();
        let slow = move |want: &dyn Fn(&Source) -> Wanted| {
            thread::sleep(Duration::from_millis(300));
            let _ = tell.send(want(&Source::default()));
            Ok(None)
        };
        let result = read_within(Duration::from_millis(50), &|_| Wanted::All, slow);
        let Err(Error::Os(why)) = result.map_err(Error::from) else {
            panic!("it was not given up");
        };
        assert!(why.contains("did not answer"), "{why}");
        // By then the copy can be another one, which nobody has allowed.
        let wanted = late.recv_timeout(limit).unwrap();
        assert!(matches!(wanted, Wanted::Nothing { .. }));

        // The limit is for all of it, however often it asks.
        let asks_on = |want: &dyn Fn(&Source) -> Wanted| {
            for _ in 0..8 {
                thread::sleep(Duration::from_millis(100));
                want(&Source::default());
            }
            Ok(None)
        };
        let result = read_within(Duration::from_millis(400), &|_| Wanted::All, asks_on);
        assert!(result.is_err());

        let ends = read_within(limit, &|_| Wanted::All, |_| panic!("for a test"));
        assert!(matches!(ends.map_err(Error::from), Err(Error::Os(_))));
    }

    #[test]
    fn an_app_that_does_not_answer_is_waited_for_once() {
        let mut reads = Reads::default();
        assert_eq!(reads.ask(|| None::<u8>), None);
        // The person can take that long to allow it.
        let slowly = |data| {
            thread::sleep(NO_ANSWER_AFTER + Duration::from_millis(1));
            data
        };
        assert_eq!(reads.ask(|| slowly(Some(1))), Some(1));
        assert_eq!(reads.ask(|| slowly(None)), None);
        assert_eq!(reads.ask(|| -> Option<u8> { panic!("asked again") }), None);
        assert_eq!((reads.tried, reads.got), (3, 1));
    }

    #[test]
    fn a_flag_does_not_stay_up_after_a_panic() {
        static FLAG: AtomicBool = AtomicBool::new(false);
        let stopped = std::panic::catch_unwind(|| {
            let _raised = Raised::new(&FLAG);
            assert!(!FLAG.load(Ordering::SeqCst), "in the middle of a write");
        });
        assert!(stopped.is_err(), "it was not up");
        assert!(!FLAG.load(Ordering::SeqCst));
    }

    #[test]
    fn of_several_apps_every_one_has_to_want_a_format() {
        let offered = ["text/plain", "text/html", "image/png", "win:Other"];
        let chosen = |without: &str, judge| Wanted::Chosen {
            only: Vec::new(),
            without: vec![without.to_string()],
            judge,
        };
        let reads = |wanted: &[Wanted], judged| reads_for_all(wanted, &offered, judged);
        assert_eq!(reads(&[Wanted::All], false), offered);
        let both = [Wanted::All, chosen("image/*", false)];
        assert_eq!(
            reads(&both, false),
            ["text/plain", "text/html", "win:Other"]
        );
        let both = [chosen("text/*", false), Wanted::All];
        assert_eq!(reads(&both, false), ["image/png", "win:Other"]);
        // A pattern of the second app has to see the texts.
        assert_eq!(reads(&both, true), offered);
        assert_eq!(reads(&[chosen("text/*", true)], true), offered);
    }

    #[test]
    fn a_copy_whose_text_could_not_be_read_is_refused() {
        let image = || format("image/png", b"png");
        let plain = |text: &str| format("text/plain", text.as_bytes());
        let read = |formats, reads: &[&str], judged| {
            let with = Fields {
                judged,
                ..Fields::default()
            };
            assemble(taken(formats, reads), with, Source::default(), Vec::new())
        };
        let is_refused = |formats, reads: &[&str]| read(formats, reads, true).is_err();
        assert!(is_refused(vec![image()], &["text/plain", "image/png"]));
        assert!(is_refused(vec![image()], &["text/html", "image/png"]));
        // Without a plain text to look at, patterns go by the others.
        for blank in ["", " \r\n\u{a0}", "\u{200b}", "\u{fffc}\0"] {
            assert!(is_refused(vec![plain(blank)], &["text/plain", "text/rtf"]));
        }
        assert!(!is_refused(
            vec![plain("hi")],
            &["text/plain", "text/html", "text/rtf", "text/uri-list"]
        ));
        assert!(!is_refused(
            vec![plain("hi")],
            &["text/plain", "image/png", "win:Other"]
        ));
        assert!(!is_refused(vec![image()], &["image/png"]));

        // Nobody has to judge it, so the picture is worth more than nothing.
        let copied = read(vec![image()], &["text/rtf", "image/png"], false);
        assert_eq!(copied.unwrap().unwrap().capture.formats, [image()]);
        assert!(read(vec![image()], &["text/plain", "image/png"], false).is_err());
    }

    #[test]
    fn a_copy_of_which_nothing_could_be_read_is_not_dropped_silently() {
        let picture = || TooLarge {
            format: "image/png".to_string(),
            bytes: Some(100 << 20),
        };
        let read = |taken| {
            let with = Fields {
                max_bytes: 80 << 20,
                ..Fields::default()
            };
            assemble(taken, with, Source::default(), Vec::new())
        };
        let message = |taken| match read(taken).map_err(Error::from) {
            Err(Error::Os(message)) => message,
            _ => panic!("it is gone without a word"),
        };
        assert_eq!(
            message(taken(Vec::new(), &["image/png"])),
            "the last copy could not be read, so it was not saved"
        );
        let mut large = taken(Vec::new(), &["image/png"]);
        large.too_large.push(picture());
        assert_eq!(
            message(large),
            "the last copy is larger than 80 MB, so it was not saved"
        );
        // A rule leaves out all that there is.
        assert_eq!(read(taken(Vec::new(), &[])).unwrap(), None);
        let mut pixels = taken(Vec::new(), &["image/png"]);
        pixels.too_large.push(TooLarge {
            bytes: Some(70 << 20),
            ..picture()
        });
        assert_eq!(
            message(pixels),
            "the last copy is larger than 70 MB, so it was not saved"
        );

        let text = || format("text/plain", b"hi");
        let mut large = taken(vec![text()], &["text/plain", "image/png"]);
        large.too_large.push(picture());
        assert_eq!(read(large).unwrap().unwrap().too_large, [picture()]);
        let mut large = taken(Vec::new(), &["text/plain"]);
        large.too_large.push(TooLarge {
            format: "text/plain".to_string(),
            bytes: None,
        });
        assert_eq!(
            message(large),
            "the text of the last copy is larger than 80 MB, so it was not saved"
        );
    }

    #[test]
    fn what_did_not_come_is_named() {
        let formats = vec![format("text/plain", b"hi"), format("win:Other", b"1")];
        // On macOS every file is an item with that name.
        let reads = [
            "text/plain",
            "text/html",
            "image/png",
            "text/uri-list",
            "text/uri-list",
            "win:Other",
        ];
        let mut taken = taken(formats, &reads);
        taken.too_large.push(TooLarge {
            format: "image/png".to_string(),
            bytes: None,
        });
        let assemble = |taken| {
            let copied = assemble(taken, Fields::default(), Source::default(), Vec::new());
            copied.unwrap().unwrap()
        };
        assert_eq!(assemble(taken).missing, ["text/html", "text/uri-list"]);

        // A rule leaves these two out, and they were read for a pattern.
        let mut taken = self::taken(vec![format("text/plain", b"hi")], &reads[..4]);
        taken.wants.push(Wanted::Chosen {
            only: Vec::new(),
            without: vec!["text/html".to_string(), "image/png".to_string()],
            judge: true,
        });
        taken.too_large.push(TooLarge {
            format: "image/png".to_string(),
            bytes: None,
        });
        let copied = assemble(taken);
        assert_eq!(copied.missing, ["text/uri-list"]);
        assert_eq!(copied.too_large, []);
    }

    #[test]
    fn a_copy_without_any_data_is_none() {
        assert!(copied(&[]).unwrap().is_none());
        assert!(
            copied(&[("text/plain", ""), ("text/html", "")])
                .unwrap()
                .is_none()
        );
        assert!(
            copied(&[("text/plain", ""), ("win:Flag", "1")])
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn the_app_is_named_after_the_source() {
        let source = Source {
            program: Some("Editor".to_string()),
            path: Some("com.example.editor".to_string()),
            ..Source::default()
        };
        let only_path = Source {
            program: None,
            ..source.clone()
        };
        let only_name = Source {
            path: None,
            ..source.clone()
        };
        let (name, id) = (Some("Editor"), Some("com.example.editor"));
        for (source, on_windows, on_mac) in [
            (source, name, id),
            (only_path, id, id),
            (only_name, name, name),
            (Source::default(), None, None),
        ] {
            assert_eq!(source_app(&source, false).as_deref(), on_windows);
            assert_eq!(source_app(&source, true).as_deref(), on_mac);

            let taken = taken(vec![format("text/plain", b"hi")], &["text/plain"]);
            let copied = assemble(taken, Fields::default(), source.clone(), Vec::new());
            let copied = copied.unwrap().unwrap();
            assert_eq!(copied.number, 7);
            assert_eq!(copied.capture.source_app.is_some(), on_mac.is_some());
            assert!(copied.source == source);
        }
    }

    #[test]
    fn printing_a_copy_shows_no_private_text() {
        let copied = copied(&[("text/plain", "secret")]).unwrap().unwrap();
        let shown = format!("{copied:?}");
        assert!(
            !shown.contains("secret") && !shown.contains("115"),
            "{shown}"
        );
    }
}
