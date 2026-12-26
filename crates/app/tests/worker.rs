use hoardling::clipboard::Stored;
use hoardling::lang::Lang;
use hoardling::listing::Wanted;
use hoardling::log;
use hoardling::notice_queue::Cause;
use hoardling::preview::Content;
use hoardling::recording::Recording;
use hoardling::settings::{KindLimits, Settings};
use hoardling::worker::{self, Job, Reply};
use hoardling_core::{
    Added, Capture, ClipId, Format, HotkeyTarget, Kind, Origin, Row, Source, Store,
};
use hoardling_sys::Copied;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use std::{fs, thread};

const PATIENCE: Duration = Duration::from_secs(20);
const ROOM: (u32, u32) = (800, 400);

struct Worker {
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
}

impl Worker {
    fn new(settings: &Settings) -> Worker {
        Worker::with(Store::in_memory().unwrap(), settings)
    }

    fn with(store: Store, settings: &Settings) -> Worker {
        let (send, replies) = mpsc::channel();
        let reply = move |reply| {
            let _ = send.send(reply);
        };
        let jobs = worker::spawn(store, settings, reply).unwrap();
        Worker { jobs, replies }
    }

    fn send(&self, job: Job) {
        self.jobs.send(job).unwrap();
    }

    fn next(&self) -> Reply {
        self.replies.recv_timeout(PATIENCE).expect("a reply")
    }

    /// What the thread of the clipboard gets for a paste.
    fn read(&self, id: ClipId) -> Result<Stored, String> {
        let (to, answer) = mpsc::channel();
        self.send(Job::Fetch { id, to });
        answer.recv_timeout(PATIENCE).expect("an answer")
    }

    fn store(&self, formats: &[(&str, &[u8])]) {
        self.send(copy(formats));
        assert!(matches!(self.next(), Reply::Saved));
    }

    fn list(&self, input: &str) -> Vec<Row> {
        self.send(list(input, 7));
        match self.next() {
            Reply::Rows { ticket: 7, listing } => listing.rows,
            _ => panic!("no rows for {input}"),
        }
    }

    fn lines(&self, input: &str) -> Vec<String> {
        self.list(input).into_iter().map(|r| r.preview).collect()
    }
}

fn capture(formats: &[(&str, &[u8])]) -> Capture {
    let formats = formats.iter().map(|(name, data)| Format {
        name: name.to_string(),
        data: data.to_vec(),
    });
    Capture {
        formats: formats.collect(),
        source_app: None,
        at: now(),
        origin: Origin::default(),
    }
}

fn copy(formats: &[(&str, &[u8])]) -> Job {
    copy_by(&[""], formats, Instant::now())
}

/// Without a name for a program that is not known.
fn by(program: &str) -> Source {
    Source {
        program: (!program.is_empty()).then(|| program.into()),
        ..Source::default()
    }
}

/// With all the programs that can have made it, and when it was read.
fn copy_by(programs: &[&str], formats: &[(&str, &[u8])], at: Instant) -> Job {
    let loaded = Settings::load(Path::new("no such folder"));
    let recording = Recording::new(&loaded, Arc::new(Lang::new("en", &[])));
    let copied = Copied {
        capture: capture(formats),
        source: by(programs[0]),
        others: programs[1..].iter().map(|program| by(program)).collect(),
        number: 0,
        too_large: Vec::new(),
        missing: Vec::new(),
    };
    Job::Capture(Box::new(copied), Arc::new(recording), at)
}

fn now() -> i64 {
    let since = std::time::UNIX_EPOCH.elapsed().unwrap();
    since.as_millis() as i64
}

fn list(input: &str, ticket: u64) -> Job {
    let wanted = Wanted {
        input: input.into(),
        limit: 100,
        ..Wanted::default()
    };
    Job::List { wanted, ticket }
}

fn preview(id: ClipId) -> Job {
    Job::Preview {
        id,
        room: ROOM,
        sought: None,
    }
}

#[test]
fn copies_are_stored_and_found() {
    let worker = Worker::new(&Settings::default());
    worker.store(&[("text/plain", b"one")]);
    worker.store(&[("text/plain", b"two")]);
    worker.store(&[("text/plain", b"one")]);
    assert_eq!(worker.lines(""), ["one", "two"]);
    assert_eq!(worker.lines("tw"), ["two"]);
}

#[test]
fn a_copy_is_found_by_the_name_and_by_the_identifier_of_its_app() {
    let worker = Worker::new(&Settings::default());
    let Job::Capture(mut copied, recording, at) = copy(&[("text/plain", b"a drawing")]) else {
        unreachable!()
    };
    copied.capture.source_app = Some("com.example.draw".into());
    copied.source.program = Some("Sketch Pad".into());
    worker.send(Job::Capture(copied, recording, at));
    assert!(matches!(worker.next(), Reply::Saved));
    for input in ["app:sketch", "app:com.example"] {
        assert_eq!(worker.lines(input), ["a drawing"]);
    }
}

#[test]
fn stale_searches_are_dropped() {
    let (send, replies) = mpsc::channel();
    let (go, gate) = mpsc::channel::<()>();
    let reply = move |reply| {
        let _ = send.send(reply);
        let _ = gate.recv();
    };
    let settings = Settings::default();
    let jobs = worker::spawn(Store::in_memory().unwrap(), &settings, reply).unwrap();

    // The worker is held in its first reply while the others pile up.
    jobs.send(list("a", 1)).unwrap();
    assert!(matches!(
        replies.recv_timeout(PATIENCE),
        Ok(Reply::Rows { ticket: 1, .. })
    ));
    for ticket in 2..=5 {
        jobs.send(list("a", ticket)).unwrap();
        let id = ClipId(ticket as i64);
        jobs.send(preview(id)).unwrap();
    }
    jobs.send(Job::Stop).unwrap();
    drop(go);

    let rest: Vec<Reply> = replies.iter().collect();
    assert!(matches!(
        rest[..],
        [
            Reply::Rows { ticket: 5, .. },
            Reply::Preview(ClipId(5), _),
            Reply::Stopped
        ]
    ));
}

#[test]
fn bad_query_reports_a_problem() {
    let worker = Worker::new(&Settings::default());
    worker.store(&[("text/plain", b"one")]);
    for input in ["/[/", "since:never"] {
        worker.send(list(input, 1));
        match worker.next() {
            Reply::NoRows { ticket: 1, why } => assert!(why.starts_with("bad "), "{why}"),
            _ => panic!("{input} was accepted"),
        }
    }
    assert_eq!(worker.lines(""), ["one"]);
}

#[test]
fn a_clip_is_read_as_it_is_stored() {
    let worker = Worker::new(&Settings::default());
    worker.store(&[("text/plain", b"one"), ("text/html", b"<b>one</b>")]);
    let id = worker.list("")[0].id;
    for on in [true, false] {
        worker.send(Job::With(Box::new(move |store| {
            store.set_template(id, on).unwrap();
            nothing()
        })));
        assert!(matches!(worker.next(), Reply::Then(_)));
        let clip = worker.read(id).unwrap();
        let names: Vec<_> = clip.formats.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["text/plain", "text/html"]);
        assert_eq!(clip.template, on);
    }
}

#[test]
fn pasting_moves_a_clip_to_the_top_unless_switched_off() {
    for (paste_moves_up, want) in [(true, ["one", "two"]), (false, ["two", "one"])] {
        let worker = Worker::new(&Settings {
            paste_moves_up,
            ..Settings::default()
        });
        worker.store(&[("text/plain", b"one")]);
        worker.store(&[("text/plain", b"two")]);
        let id = worker.list("")[1].id;
        worker.send(Job::Used(vec![id]));
        if paste_moves_up {
            assert!(matches!(worker.next(), Reply::Changed));
        }
        assert_eq!(worker.lines(""), want);
    }
}

#[test]
fn a_deleted_clip_has_nothing_to_paste() {
    let worker = Worker::new(&Settings::default());
    assert!(worker.read(ClipId(9)).unwrap().formats.is_empty());
}

#[test]
fn too_large_a_copy_is_told() {
    let worker = Worker::new(&Settings {
        max_clip_mb: 1,
        ..Settings::default()
    });
    worker.send(copy(&[("text/plain", &vec![b'a'; (1 << 20) + 1])]));
    match worker.next() {
        Reply::Problem(_, text) => assert!(text.contains("1 MB"), "{text}"),
        _ => panic!("nothing was said"),
    }
    assert!(worker.list("").is_empty());
}

#[test]
fn a_copy_must_fit_into_the_whole_history() {
    let with = |max_history_mb| Settings {
        max_clip_mb: 3,
        max_history_mb,
        ..Settings::default()
    };
    let large = vec![b'a'; (1 << 20) + 1];
    let is_refused = |worker: &Worker| {
        worker.send(copy(&[("text/plain", &large)]));
        match worker.next() {
            Reply::Problem(_, text) => {
                assert!(text.contains("larger than 1 MB"), "{text}");
                true
            }
            Reply::Saved => false,
            _ => panic!("nothing was said"),
        }
    };
    let worker = Worker::new(&with(Some(1)));
    assert!(is_refused(&worker));
    worker.send(Job::Settings(Box::new(with(None))));
    assert!(!is_refused(&worker));
    worker.send(Job::Settings(Box::new(with(Some(1)))));
    assert!(is_refused(&worker));
}

#[test]
fn limits_are_applied() {
    let kinds = |image, files, other| KindLimits {
        image,
        files,
        other,
    };
    let with = |max_clips, max_history_mb, max_age_days, kind_limits| Settings {
        max_clips,
        max_history_mb,
        max_age_days,
        kind_limits,
        ..Settings::default()
    };
    let none = || kinds(None, None, None);
    let all = ["text", "image", "files", "other"];
    for (settings, left) in [
        (with(None, None, None, none()), &all[..]),
        (with(Some(2), None, None, none()), &["files", "other"]),
        (with(None, Some(1), None, none()), &["files", "other"]),
        (with(None, None, Some(2), none()), &[]),
        (
            with(None, None, Some(2), kinds(Some(9), None, None)),
            &["image"],
        ),
        (
            with(None, None, None, kinds(Some(2), None, None)),
            &["text", "files", "other"],
        ),
        (
            with(None, None, None, kinds(None, Some(2), None)),
            &["text", "image", "other"],
        ),
        (
            with(None, None, None, kinds(None, None, Some(2))),
            &["text", "image", "files"],
        ),
    ] {
        let mut store = Store::in_memory().unwrap();
        let more_than_half = vec![b'a'; 600_000];
        for (name, data) in [
            ("text/plain", &more_than_half[..]),
            ("image/png", &more_than_half),
            ("text/uri-list", b"file:///work/plan.txt"),
            ("application/x-drawing", &more_than_half),
        ] {
            let mut clip = capture(&[(name, data)]);
            clip.at -= 3 * 86_400_000;
            store.add(&clip).unwrap();
        }
        let worker = Worker::with(store, &settings);
        assert_eq!(worker.list("").len(), all.len());
        worker.send(Job::Expire);
        assert!(matches!(worker.next(), Reply::Changed));
        let kind = |row: &Row| match row.kind {
            Kind::Text => "text",
            Kind::Image => "image",
            Kind::Files => "files",
            Kind::Other => "other",
        };
        let mut found: Vec<_> = worker.list("").iter().map(kind).collect();
        found.reverse();
        assert_eq!(found, left);
    }
}

#[test]
fn deleting_removes_the_clip() {
    let worker = Worker::new(&Settings::default());
    worker.store(&[("text/plain", b"one")]);
    let id = worker.list("")[0].id;
    worker.send(Job::Delete(vec![id]));
    assert!(matches!(worker.next(), Reply::Changed));
    assert!(worker.list("").is_empty());
}

#[test]
fn previews_are_made_from_the_stored_clip() {
    let worker = Worker::new(&Settings::default());
    worker.store(&[("text/plain", b"one\ntwo")]);
    let id = worker.list("")[0].id;
    worker.send(preview(id));
    match worker.next() {
        Reply::Preview(of, preview) => {
            assert_eq!(of, id);
            assert!(matches!(preview.content, Content::Text(text) if text == "one\ntwo"));
        }
        _ => panic!("no preview"),
    }
}

#[test]
fn a_paste_does_not_wait_for_a_preview() {
    let mut png = Vec::new();
    let (width, height) = (5000, 5000);
    let mut encoder = png::Encoder::new(&mut png, width, height);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&vec![9; 100_000_000]).unwrap();
    writer.finish().unwrap();

    let worker = Worker::new(&Settings::default());
    worker.store(&[("image/png", &png)]);
    let id = worker.list("")[0].id;
    worker.send(preview(id));
    worker.send(Job::Used(vec![id]));
    assert!(matches!(worker.next(), Reply::Changed));
    assert!(matches!(worker.next(), Reply::Preview(of, _) if of == id));

    // One that is no longer wanted does not come back.
    worker.store(&[("text/plain", b"one")]);
    let text = worker.list("")[0].id;
    worker.send(preview(id));
    thread::sleep(Duration::from_millis(50));
    worker.send(preview(text));
    assert!(matches!(worker.next(), Reply::Preview(of, _) if of == text));
}

#[test]
fn everything_copied_before_the_end_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let (send, replies) = mpsc::channel();
    let reply = move |reply| {
        let _ = send.send(reply);
    };
    let store = Store::open(&path).unwrap().store;
    let jobs = worker::spawn(store, &Settings::default(), reply).unwrap();
    for n in 0..20 {
        let text = format!("clip {n}");
        jobs.send(copy(&[("text/plain", text.as_bytes())])).unwrap();
    }
    jobs.send(Job::Stop).unwrap();
    let last = replies.iter().last();
    assert!(matches!(last, Some(Reply::Stopped)));

    let store = Store::open(&path).unwrap().store;
    assert_eq!(store.recent(100, None).unwrap().len(), 20);
}

#[test]
fn a_copy_waits_for_a_locked_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let other = rusqlite::Connection::open(&path).unwrap();
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    for text in ["one", "two"] {
        worker.send(copy(&[("text/plain", text.as_bytes())]));
    }
    // Everything else goes on meanwhile.
    let start = Instant::now();
    assert!(worker.list("").is_empty());
    assert!(start.elapsed() < Duration::from_secs(1));
    other.execute_batch("COMMIT").unwrap();
    for _ in 0..2 {
        assert!(matches!(worker.next(), Reply::Saved));
    }
    assert_eq!(worker.lines(""), ["two", "one"]);
}

#[test]
fn the_end_waits_a_moment_for_a_locked_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let other = rusqlite::Connection::open(&path).unwrap();
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    worker.send(copy(&[("text/plain", b"last")]));
    worker.send(Job::Stop);
    thread::sleep(Duration::from_millis(500));
    other.execute_batch("COMMIT").unwrap();
    assert!(matches!(worker.next(), Reply::Stopped));
    let store = Store::open(&path).unwrap().store;
    assert_eq!(store.recent(9, None).unwrap()[0].preview, "last");
}

fn marked_by(program: &str, at: Instant) -> Job {
    let source = Source {
        private: true,
        ..by(program)
    };
    Job::MarkedPrivate(Box::new(source), at, None)
}

fn numbered(job: Job, to: i64) -> Job {
    match job {
        Job::Capture(mut copied, recording, at) => {
            copied.number = to;
            Job::Capture(copied, recording, at)
        }
        Job::MarkedPrivate(source, at, _) => Job::MarkedPrivate(source, at, Some(to)),
        job => job,
    }
}

#[test]
fn a_mark_that_was_only_added_takes_the_clip_of_its_copy_and_no_other() {
    let worker = Worker::new(&Settings::default());
    let (start, ms) = (Instant::now(), Duration::from_millis);
    let copy = |text: &str, number: i64| {
        let at = start + ms(100 * number as u64);
        let copied = copy_by(&["Front"], &[("text/plain", text.as_bytes())], at);
        worker.send(numbered(copied, number));
        assert!(matches!(worker.next(), Reply::Saved));
    };
    copy("ordinary", 1);
    copy("secret", 2);
    // On a copy that a rule left out.
    worker.send(numbered(marked_by("Front", start + ms(300)), 3));
    assert_eq!(worker.lines(""), ["secret", "ordinary"]);
    // The program takes a second step for its copy, and marks that however late.
    copy("secret", 4);
    worker.send(numbered(marked_by("Front", start + ms(5000)), 4));
    assert!(matches!(worker.next(), Reply::Changed));
    assert_eq!(worker.lines(""), ["ordinary"]);
}

#[test]
fn a_new_clip_goes_if_its_program_marks_it_as_private_in_time() {
    let ms = Duration::from_millis;
    let longest = 500;
    for (programs, marks, after, goes) in [
        (&["Vault"][..], "Vault", ms(0), true),
        (&["Vault"], "Vault", ms(longest), true),
        (&["Vault"], "Vault", ms(longest + 1), false),
        (&["Vault"], "Mail", ms(1), false),
        // One of them cannot be named.
        (&["Vault"], "", ms(1), true),
        (&[""], "Vault", ms(1), true),
        (&[""], "Vault", ms(longest + 1), false),
        // macOS cannot tell which of them it was.
        (&["Mail", "Vault"], "Vault", ms(1), true),
    ] {
        let worker = Worker::new(&Settings::default());
        let start = Instant::now();
        worker.send(copy_by(programs, &[("text/plain", b"secret")], start));
        assert!(matches!(worker.next(), Reply::Saved));
        worker.send(marked_by(marks, start + after));
        if goes {
            assert!(matches!(worker.next(), Reply::Changed));
        }
        // Without an answer to a mark that changes nothing.
        let left = worker.lines("").len();
        assert_eq!(left == 0, goes, "{programs:?} {marks:?} {after:?}");
    }
}

#[test]
fn a_mark_takes_nothing_that_was_there_before() {
    let worker = Worker::new(&Settings::default());
    let copy = |text: &str, at| {
        worker.send(copy_by(&["Vault"], &[("text/plain", text.as_bytes())], at));
        assert!(matches!(worker.next(), Reply::Saved));
    };
    let start = Instant::now();
    let second = Duration::from_secs(1);
    copy("old", start);
    copy("other", start + second);
    copy("old", start + 2 * second);
    worker.send(marked_by("Vault", start + 2 * second));
    assert_eq!(worker.lines(""), ["old", "other"]);

    // One of them came twice, but it was not there before either. All that came right before the
    // mark goes, since a program can take several steps.
    for text in ["new", "newer", "new"] {
        copy(text, start + 3 * second);
    }
    worker.send(marked_by("Vault", start + 3 * second));
    assert!(matches!(worker.next(), Reply::Changed));
    assert_eq!(worker.lines(""), ["old", "other"]);
    // Its text is new again.
    copy("new", start + 4 * second);
    assert_eq!(worker.lines(""), ["new", "old", "other"]);
}

#[test]
fn a_private_copy_does_not_wait_for_a_locked_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let other = rusqlite::Connection::open(&path).unwrap();
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = Instant::now();
    for (program, text) in [("Vault", "secret"), ("Mail", "one")] {
        let formats = [("text/plain", text.as_bytes())];
        worker.send(copy_by(&[program], &formats, start));
    }
    worker.send(marked_by("Vault", start));
    assert!(worker.list("").is_empty());
    other.execute_batch("COMMIT").unwrap();
    assert!(matches!(worker.next(), Reply::Saved));
    assert_eq!(worker.lines(""), ["one"]);
}

#[test]
fn a_private_clip_goes_once_the_history_is_no_longer_locked() {
    for ends in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let other = rusqlite::Connection::open(&path).unwrap();
        let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
        let start = Instant::now();
        worker.send(copy_by(&["Vault"], &[("text/plain", b"secret")], start));
        assert!(matches!(worker.next(), Reply::Saved));
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        worker.send(marked_by("Vault", start));
        if ends {
            worker.send(Job::Stop);
        }
        // The store itself waits for two seconds.
        thread::sleep(Duration::from_millis(2500));
        other.execute_batch("COMMIT").unwrap();
        // Where waiting takes longer than it should, the first try still gets through.
        if ends {
            let first = worker.next();
            assert!(matches!(first, Reply::Stopped) || matches!(worker.next(), Reply::Stopped));
        } else {
            assert!(matches!(worker.next(), Reply::Changed));
        }
        let left = "SELECT count(*) FROM clips";
        let left: u32 = other.query_row(left, [], |row| row.get(0)).unwrap();
        assert_eq!(left, 0);
    }
}

const SECRET: &str = "correct horse battery staple";

fn holds_secret(dir: &Path) -> bool {
    // The third file holds only page numbers, and Windows refuses to read it while it is locked.
    let contents = ["clips.db", "clips.db-wal"].map(|name| match fs::read(dir.join(name)) {
        // The log is gone while no history is open.
        Err(e) if e.kind() == ErrorKind::NotFound && name != "clips.db" => Vec::new(),
        data => data.unwrap(),
    });
    contents
        .iter()
        .any(|data| data.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()))
}

fn wait_until_gone(dir: &Path) {
    let start = Instant::now();
    while holds_secret(dir) {
        assert!(start.elapsed() < PATIENCE, "the text is still in the file");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn text_that_was_deleted_leaves_the_file_with_the_next_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    worker.store(&[("text/plain", SECRET.as_bytes())]);
    let id = worker.list("")[0].id;
    worker.send(Job::Delete(vec![id]));
    assert!(matches!(worker.next(), Reply::Changed));
    worker.send(Job::Stop);
    assert!(matches!(worker.next(), Reply::Stopped));
    // Until then the person can take it back.
    assert!(holds_secret(dir.path()));
    let _worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    wait_until_gone(dir.path());
}

#[test]
fn text_that_turns_out_to_be_private_leaves_the_file_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    worker.store(&[("text/plain", b"one")]);
    let start = Instant::now() + Duration::from_secs(1);
    let formats = [("text/plain", SECRET.as_bytes())];
    worker.send(copy_by(&["Vault"], &formats, start));
    assert!(matches!(worker.next(), Reply::Saved));
    assert!(holds_secret(dir.path()));
    worker.send(marked_by("Vault", start));
    assert!(matches!(worker.next(), Reply::Changed));
    wait_until_gone(dir.path());
    assert_eq!(worker.lines(""), ["one"]);
}

#[test]
fn a_start_finishes_the_clean_up_of_the_last_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    for n in 0..20u8 {
        let image = vec![n; 100_000];
        store.add(&capture(&[("image/png", &image)])).unwrap();
    }
    let rows = store.recent(100, None).unwrap();
    let ids: Vec<ClipId> = rows.iter().map(|row| row.id).collect();
    store.delete(&ids).unwrap();
    drop(store);
    let size = || fs::metadata(&path).unwrap().len();
    assert!(size() > 900_000, "{}", size());

    let store = Store::open(&path).unwrap().store;
    let _worker = Worker::with(store, &Settings::default());
    let start = Instant::now();
    while size() > 500_000 {
        assert!(start.elapsed() < 3 * PATIENCE, "still {} bytes", size());
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn what_work_removes_for_good_leaves_the_file_at_once_if_it_asks_for_that() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    worker.store(&[("text/plain", SECRET.as_bytes())]);
    let id = worker.list("")[0].id;
    worker.send(Job::With(Box::new(move |store| {
        assert_eq!(store.delete_now(&[id]).unwrap(), 1);
        Box::new(|_| {})
    })));
    worker.send(Job::Purge);
    assert!(matches!(worker.next(), Reply::Then(_)));
    wait_until_gone(dir.path());
}

#[test]
fn the_end_of_a_clean_up_that_was_asked_for_is_told_when_the_file_is_small() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    for n in 0..20u8 {
        worker.store(&[("image/png", &vec![n; 100_000])]);
    }
    let ids: Vec<ClipId> = worker.list("").iter().map(|row| row.id).collect();
    let (tell, told) = mpsc::channel();
    let look = move || {
        let (tell, path) = (tell.clone(), path.clone());
        let look: worker::Look = Box::new(move |store| {
            // What was just stored can be only in the log.
            let files = [path.clone(), path.with_extension("db-wal")];
            let sizes = files.map(|file| fs::metadata(file).map_or(0, |file| file.len()));
            tell.send((store.is_some(), sizes.iter().sum::<u64>()))
                .unwrap();
            nothing()
        });
        Job::Compact(look)
    };
    worker.send(look());
    assert!(matches!(worker.next(), Reply::Then(_)));
    let (_, full) = told.recv().unwrap();
    assert!(full > 1_900_000, "{full}");

    worker.send(Job::With(Box::new(move |store| {
        store.delete_now(&ids).unwrap();
        nothing()
    })));
    worker.send(look());
    for _ in 0..2 {
        assert!(matches!(worker.next(), Reply::Then(_)));
    }
    let (is_open, small) = told.recv().unwrap();
    assert!(is_open && small < 500_000, "{small}");

    worker.send(Job::Reopen(Box::new(|| (None, nothing()))));
    worker.send(look());
    while !matches!(worker.next(), Reply::Problem(_, why) if why.contains("not done")) {}
    assert!(told.try_recv().is_err());
}

fn nothing() -> hoardling::view::Call {
    Box::new(|_| {})
}

#[test]
fn copies_wait_while_the_history_is_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    worker.store(&[("text/plain", b"before")]);
    let (go_on, may_go_on) = mpsc::channel::<()>();
    worker.send(Job::Reopen(Box::new(move || {
        let _ = may_go_on.recv();
        // Nobody else has it open.
        let alone = rusqlite::Connection::open(&path).unwrap();
        alone.pragma_update(None, "journal_mode", "delete").unwrap();
        drop(alone);
        (Some(Store::open(&path).unwrap().store), nothing())
    })));
    for text in ["one", "two", "three"] {
        worker.send(copy(&[("text/plain", text.as_bytes())]));
    }
    // Everything else is refused and not kept waiting.
    worker.send(list("", 7));
    assert!(matches!(worker.next(), Reply::NoRows { ticket: 7, .. }));
    assert!(worker.read(ClipId(1)).is_err());
    worker.send(Job::With(Box::new(|_| panic!("there is no history"))));
    assert!(matches!(worker.next(), Reply::Problem(_, why) if why.contains("not done")));
    let second = Job::Reopen(Box::new(|| panic!("there is one at work")));
    worker.send(Job::OrElse(Box::new(second), nothing()));
    assert!(matches!(worker.next(), Reply::Problem(_, why) if why.contains("not done")));
    assert!(matches!(worker.next(), Reply::Then(_)));
    drop(go_on);
    assert!(matches!(worker.next(), Reply::Then(_)));
    assert!(matches!(worker.next(), Reply::Changed));
    for _ in 0..3 {
        assert!(matches!(worker.next(), Reply::Saved));
    }
    assert_eq!(worker.lines(""), ["three", "two", "one", "before"]);
}

#[test]
fn a_history_that_cannot_be_opened_again_is_said_and_the_copies_are_kept() {
    let worker = Worker::new(&Settings::default());
    let (go_on, may_go_on) = mpsc::channel::<()>();
    worker.send(Job::Reopen(Box::new(move || {
        let _ = may_go_on.recv();
        (None, nothing())
    })));
    worker.send(copy(&[("text/plain", b"kept")]));
    worker.send(list("", 7));
    assert!(matches!(worker.next(), Reply::NoRows { .. }));
    drop(go_on);
    assert!(matches!(worker.next(), Reply::Then(_)));
    assert!(matches!(worker.next(), Reply::Changed));
    assert!(matches!(worker.next(), Reply::Problem(_, why) if why.ends_with("wait for it: 1")));

    // From here on the window says that nothing is recorded.
    worker.send(copy(&[("text/plain", b"a password")]));
    assert!(matches!(worker.next(), Reply::NoHistory));
    worker.send(Job::Reopen(Box::new(|| (None, nothing()))));
    assert!(matches!(worker.next(), Reply::Then(_)));
    assert!(matches!(worker.next(), Reply::Changed));
    assert!(matches!(worker.next(), Reply::Problem(_, why) if why.ends_with("wait for it: 1")));
    worker.send(Job::Reopen(Box::new(|| {
        (Store::in_memory().ok(), nothing())
    })));
    assert!(matches!(worker.next(), Reply::Then(_)));
    assert!(matches!(worker.next(), Reply::Changed));
    assert!(matches!(worker.next(), Reply::Saved));
    assert_eq!(worker.lines(""), ["kept"]);
}

#[test]
fn a_damaged_history_is_told_and_a_new_one_ends_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let store = Store::open(&path).unwrap().store;
    let other = rusqlite::Connection::open(&path).unwrap();
    // As the store notes it when it meets the damage.
    let noted = "INSERT INTO meta (key, value) VALUES ('damaged', 1)";
    other.execute(noted, []).unwrap();
    let worker = Worker::with(store, &Settings::default());
    assert!(matches!(worker.next(), Reply::Damaged(true)));
    for damaged in [true, false] {
        let path = path.clone();
        worker.send(Job::Reopen(Box::new(move || {
            let store = match damaged {
                true => Store::open(&path).unwrap().store,
                false => Store::in_memory().unwrap(),
            };
            (Some(store), nothing())
        })));
        // Not twice.
        if !damaged {
            assert!(matches!(worker.next(), Reply::Damaged(false)));
        }
        assert!(matches!(worker.next(), Reply::Then(_)));
        assert!(matches!(worker.next(), Reply::Changed));
    }
}

#[test]
fn work_that_breaks_off_does_not_take_the_worker_with_it() {
    let worker = Worker::new(&Settings::default());
    worker.send(Job::Reopen(Box::new(|| panic!("on purpose"))));
    assert!(matches!(worker.next(), Reply::Problem(_, why) if why.contains("broke off")));
    assert!(matches!(worker.next(), Reply::Changed));
    worker.send(copy(&[("text/plain", b"lost")]));
    assert!(matches!(worker.next(), Reply::NoHistory));
    worker.send(Job::Stop);
    assert!(matches!(worker.next(), Reply::Stopped));
}

#[test]
fn work_that_comes_after_the_end_is_in_the_log() {
    let worker = Worker::new(&Settings::default());
    let (go_on, may_go_on) = mpsc::channel::<()>();
    worker.send(Job::With(Box::new(move |_| {
        let _ = may_go_on.recv();
        nothing()
    })));
    worker.send(Job::Stop);
    worker.send(copy(&[("text/plain", b"late")]));
    drop(go_on);
    while !matches!(worker.next(), Reply::Stopped) {}
    let lines = log::recent();
    assert!(lines.iter().any(|line| line.contains("may be lost")));
}

#[test]
fn the_end_waits_for_the_work_on_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    let again = path.clone();
    worker.send(Job::Reopen(Box::new(move || {
        thread::sleep(Duration::from_millis(300));
        (Some(Store::open(&again).unwrap().store), nothing())
    })));
    worker.send(copy(&[("text/plain", b"last")]));
    worker.send(Job::Stop);
    while !matches!(worker.next(), Reply::Stopped) {}
    let store = Store::open(&path).unwrap().store;
    assert_eq!(store.recent(9, None).unwrap()[0].preview, "last");
}

#[test]
fn a_list_does_not_wait_while_a_private_clip_cannot_be_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let other = rusqlite::Connection::open(&path).unwrap();
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    let start = Instant::now();
    worker.send(copy_by(&["Vault"], &[("text/plain", b"secret")], start));
    assert!(matches!(worker.next(), Reply::Saved));
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    worker.send(marked_by("Vault", start));
    for _ in 0..10 {
        let asked = Instant::now();
        worker.list("");
        assert!(asked.elapsed() < Duration::from_secs(1));
        thread::sleep(Duration::from_millis(100));
    }
    other.execute_batch("COMMIT").unwrap();
    assert!(matches!(worker.next(), Reply::Changed));
    assert!(worker.list("").is_empty());
}

#[test]
fn the_time_for_the_mark_counts_from_the_last_step_of_a_copy() {
    let worker = Worker::new(&Settings::default());
    let (start, ms) = (Instant::now(), Duration::from_millis);
    let text: (&str, &[u8]) = ("text/plain", b"secret");
    let both = [text, ("text/html", b"<b>secret</b>")];
    worker.send(copy_by(&["Vault"], &[text], start));
    worker.send(copy_by(&["Vault"], &both, start + ms(400)));
    // The same text of another program is not a step of it.
    worker.send(copy_by(&["Mail"], &[text], start + ms(800)));
    worker.send(marked_by("Vault", start + ms(900)));
    // Three copies and one removal.
    for _ in 0..3 {
        assert!(matches!(worker.next(), Reply::Saved));
    }
    assert!(matches!(worker.next(), Reply::Changed));
    assert!(worker.list("").is_empty());

    worker.send(copy_by(&["Vault"], &[text], start));
    worker.send(copy_by(&["Mail"], &[text], start + ms(400)));
    worker.send(marked_by("Vault", start + ms(900)));
    for _ in 0..2 {
        assert!(matches!(worker.next(), Reply::Saved));
    }
    assert_eq!(worker.lines(""), ["secret"]);
}

#[test]
fn a_mark_reaches_every_step_of_a_copy_that_waits_for_the_history() {
    for saved_before in [0, 1] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let other = rusqlite::Connection::open(&path).unwrap();
        let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
        let (start, ms) = (Instant::now(), Duration::from_millis);
        let text: (&str, &[u8]) = ("text/plain", b"secret");
        let both = [text, ("text/html", b"<b>secret</b>")];
        let steps = [
            copy_by(&["Vault"], &[text], start),
            copy_by(&["Vault"], &both, start + ms(400)),
        ];
        for (number, step) in steps.into_iter().enumerate() {
            if number == saved_before {
                other.execute_batch("BEGIN IMMEDIATE").unwrap();
            }
            worker.send(step);
            if number < saved_before {
                assert!(matches!(worker.next(), Reply::Saved));
            }
        }
        worker.send(marked_by("Vault", start + ms(850)));
        worker.list("");
        other.execute_batch("COMMIT").unwrap();
        // Whatever still waited is saved before this.
        worker.send(copy(&[("text/plain", b"one")]));
        if saved_before == 1 {
            assert!(matches!(worker.next(), Reply::Changed));
        }
        assert!(matches!(worker.next(), Reply::Saved));
        assert_eq!(worker.lines(""), ["one"], "{saved_before}");
    }
}

/// A clip was deleted, and after it one that was kept, named and given a hotkey. The worker has
/// just saved that one again.
fn kept_and_deleted_and_back(dir: &Path, start: Instant) -> (Worker, Store, ClipId) {
    let path = dir.join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    let mut add = |text: &str| {
        let Added::New(id) = store
            .add(&capture(&[("text/plain", text.as_bytes())]))
            .unwrap()
        else {
            panic!("it was there");
        };
        id
    };
    let (earlier, iban) = (add("earlier"), add("iban"));
    store.set_keep(&[iban], true).unwrap();
    store.set_title(iban, Some("My account")).unwrap();
    store
        .set_hotkey(HotkeyTarget::Clip(iban), Some("Ctrl+Alt+I"))
        .unwrap();
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    for id in [earlier, iban] {
        worker.send(Job::Delete(vec![id]));
        assert!(matches!(worker.next(), Reply::Changed));
    }
    worker.send(copy_by(&["Vault"], &[("text/plain", b"iban")], start));
    assert!(matches!(worker.next(), Reply::Saved));
    assert_eq!(worker.lines(""), ["iban"]);
    (worker, store, iban)
}

#[test]
fn an_undo_finds_a_deleted_clip_that_came_back_with_a_private_copy() {
    // Also if the person has undone something between the copy and the mark.
    for undone_before in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let (worker, mut store, iban) = kept_and_deleted_and_back(dir.path(), start);
        if undone_before {
            assert_eq!(store.undo_delete().unwrap(), Some(1));
        }
        worker.send(marked_by("Vault", start));
        assert!(matches!(worker.next(), Reply::Changed));
        assert!(!worker.lines("").contains(&"iban".into()));
        assert_eq!(store.undo_delete().unwrap(), Some(1));
        let row = store.row(iban).unwrap().unwrap();
        assert_eq!(row.title.as_deref(), Some("My account"));
        assert!(row.keep && row.hotkey.is_some());
    }
}

#[test]
fn a_deleted_clip_that_came_back_goes_again_once_the_history_is_no_longer_locked() {
    let dir = tempfile::tempdir().unwrap();
    let start = Instant::now();
    let (worker, mut store, iban) = kept_and_deleted_and_back(dir.path(), start);
    let other = rusqlite::Connection::open(dir.path().join("clips.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    worker.send(marked_by("Vault", start));
    let asked = Instant::now();
    assert_eq!(worker.lines(""), ["iban"]);
    assert!(asked.elapsed() < Duration::from_secs(1));
    other.execute_batch("COMMIT").unwrap();
    assert!(matches!(worker.next(), Reply::Changed));
    assert!(worker.list("").is_empty());
    store.undo_delete().unwrap();
    assert!(store.row(iban).unwrap().is_some());
}

#[test]
fn a_private_clip_that_cannot_be_removed_is_told_of() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    let start = Instant::now();
    worker.send(copy_by(&["Vault"], &[("text/plain", b"secret")], start));
    assert!(matches!(worker.next(), Reply::Saved));
    // Stands in for an error that does not pass, like a full disk.
    let refuse = "CREATE TRIGGER refuse BEFORE DELETE ON clips
        BEGIN SELECT RAISE(ABORT, 'the disk is full'); END";
    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch(refuse).unwrap();
    worker.send(marked_by("Vault", start));
    let Reply::Problem(cause, why) = worker.next() else {
        panic!("nothing was said");
    };
    assert_eq!(cause, Cause::PrivateNotRemoved);
    let said =
        "A copy that was marked as private could not be removed, so it is still in the history: ";
    assert!(
        why.starts_with(said) && why.contains("the disk is full"),
        "{why}"
    );
    assert_eq!(worker.lines(""), ["secret"]);

    other
        .execute_batch("DROP TRIGGER refuse; DELETE FROM clips")
        .unwrap();
    // The list and the news come in either order.
    worker.send(list("", 7));
    let mut news = [worker.next(), worker.next()];
    news.sort_by_key(|reply| matches!(reply, Reply::PrivateRemoved));
    let [Reply::Rows { listing, .. }, Reply::PrivateRemoved] = news else {
        panic!("another answer");
    };
    assert!(listing.rows.is_empty());
}

/// Goes on with this history once the sender is gone.
fn reopen_as(path: &Path) -> (Sender<()>, Job) {
    let (go_on, may_go_on) = mpsc::channel::<()>();
    let path = path.to_path_buf();
    let work = move || {
        let _ = may_go_on.recv();
        (Some(Store::open(&path).unwrap().store), nothing())
    };
    (go_on, Job::Reopen(Box::new(work)))
}

#[test]
fn a_mark_that_comes_while_the_history_is_closed_counts_once_it_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    let start = Instant::now();
    worker.send(copy_by(&["Vault"], &[("text/plain", b"secret")], start));
    assert!(matches!(worker.next(), Reply::Saved));
    let (go_on, reopen) = reopen_as(&path);
    worker.send(reopen);
    worker.send(marked_by("Vault", start));
    drop(go_on);
    assert!(matches!(worker.next(), Reply::Then(_)));
    for _ in 0..2 {
        assert!(matches!(worker.next(), Reply::Changed));
    }
    assert!(worker.lines("").is_empty());
}

#[test]
fn a_mark_takes_nothing_out_of_another_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name| dir.path().join(name);
    let mut other = Store::open(&path("other.db")).unwrap().store;
    let mut years_ago = capture(&[("text/plain", b"years ago")]);
    years_ago.at = 1;
    other.add(&years_ago).unwrap();
    drop(other);
    let worker = Worker::with(
        Store::open(&path("one.db")).unwrap().store,
        &Settings::default(),
    );
    let start = Instant::now();
    worker.send(copy_by(&["Vault"], &[("text/plain", b"secret")], start));
    assert!(matches!(worker.next(), Reply::Saved));
    let (go_on, reopen) = reopen_as(&path("other.db"));
    worker.send(reopen);
    worker.send(marked_by("Vault", start));
    drop(go_on);
    assert!(matches!(worker.next(), Reply::Then(_)));
    assert!(matches!(worker.next(), Reply::Changed));
    assert_eq!(worker.lines(""), ["years ago"]);
}

#[test]
fn settled_work_waits_until_no_copy_can_be_marked_any_more() {
    let worker = Worker::new(&Settings::default());
    let start = Instant::now();
    for (program, text) in [("notepad.exe", b"kept" as &[u8]), ("Vault", b"secret")] {
        worker.send(copy_by(&[program], &[("text/plain", text)], start));
        assert!(matches!(worker.next(), Reply::Saved));
    }
    let (tell, told) = mpsc::channel();
    let count = Job::Read(Box::new(move |store| {
        let _ = tell.send(store.map(|store| store.clips().unwrap()));
        nothing()
    }));
    worker.send(Job::Settled(Box::new(count)));
    // The jobs behind it go on meanwhile.
    assert_eq!(worker.lines("").len(), 2);
    worker.send(marked_by("Vault", start));
    assert_eq!(told.recv_timeout(PATIENCE), Ok(Some(1)));
    assert!(start.elapsed() >= Duration::from_millis(1500));
}

#[test]
fn a_mark_reaches_a_copy_that_waits_for_the_closed_history() {
    let worker = Worker::new(&Settings::default());
    let (go_on, may_go_on) = mpsc::channel::<()>();
    worker.send(Job::Reopen(Box::new(move || {
        let _ = may_go_on.recv();
        (Store::in_memory().ok(), nothing())
    })));
    let start = Instant::now();
    worker.send(copy_by(&["Vault"], &[("text/plain", b"secret")], start));
    worker.send(marked_by("Vault", start));
    worker.send(copy_by(&["Mail"], &[("text/plain", b"open")], start));
    drop(go_on);
    assert!(matches!(worker.next(), Reply::Then(_)));
    assert!(matches!(worker.next(), Reply::Changed));
    assert!(matches!(worker.next(), Reply::Saved));
    assert_eq!(worker.lines(""), ["open"]);
}

/// Such as a backup or an encrypted copy.
#[test]
fn work_on_the_history_does_not_begin_while_a_private_clip_is_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    let start = Instant::now();
    worker.send(copy_by(&["Vault"], &[("text/plain", b"secret")], start));
    assert!(matches!(worker.next(), Reply::Saved));
    let lock = rusqlite::Connection::open(&path).unwrap();
    lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    worker.send(marked_by("Vault", start));
    worker.send(Job::Reopen(Box::new(|| panic!("it would find the clip"))));
    // The window has taken its clips away for the work.
    assert!(matches!(worker.next(), Reply::Changed));
    assert!(matches!(worker.next(), Reply::Problem(_, why) if why.contains("was not done")));
    lock.execute_batch("COMMIT").unwrap();
    assert!(matches!(worker.next(), Reply::Changed));
    let (tell, seen) = mpsc::channel();
    worker.send(Job::Reopen(Box::new(move || {
        let store = Store::open(&path).unwrap().store;
        let _ = tell.send(store.recent(9, None).unwrap().len());
        (Some(store), nothing())
    })));
    assert_eq!(seen.recv_timeout(PATIENCE), Ok(0));
}

/// Otherwise a disk that fails would stop every backup until the next start.
#[test]
fn work_on_the_history_begins_if_only_a_fault_keeps_a_private_clip_in_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let log = dir.path().join("clips.db-wal");
    let worker = Worker::with(Store::open(&path).unwrap().store, &Settings::default());
    let start = Instant::now();
    worker.send(copy_by(&["Vault"], &[("text/plain", b"secret")], start));
    assert!(matches!(worker.next(), Reply::Saved));
    // Only the removal reads the end of the log, and that is missing until the work is done.
    let needed = "CREATE TABLE lost (x);
        CREATE TRIGGER needs BEFORE DELETE ON clips BEGIN SELECT x FROM lost; END";
    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch(needed).unwrap();
    let end = fs::metadata(&log).unwrap().len();
    other.execute_batch("INSERT INTO lost VALUES (1)").unwrap();
    let whole = fs::read(&log).unwrap();
    let file = fs::File::options().write(true).open(&log).unwrap();
    file.set_len(end).unwrap();
    worker.send(marked_by("Vault", start));
    worker.send(Job::Reopen(Box::new(move || {
        fs::write(&log, whole).unwrap();
        (Some(Store::open(&path).unwrap().store), nothing())
    })));
    let said = "could not be removed, so it is still in the history";
    assert!(matches!(worker.next(), Reply::Problem(_, why) if why.contains(said)));
    assert!(matches!(worker.next(), Reply::Then(_)));
    // The work is done, and then the clip is gone after all.
    for _ in 0..2 {
        assert!(matches!(worker.next(), Reply::Changed));
    }
    assert!(worker.lines("").is_empty());
}
