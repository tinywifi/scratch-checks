//! Programs that promise a copy with OLE and deliver it later, on the real clipboard. Overwrites it.
#![cfg(windows)]

use hoardling::clipboard::{Done, Requests, spawn};
use hoardling::lang::Lang;
use hoardling::recording::Recording;
use hoardling::settings::Settings;
use hoardling::worker::Job;
use hoardling_sys::{Event, Platform};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};

#[path = "../../sys/tests/windows_clipboard/ole.rs"]
mod ole;

const PATIENCE: Duration = Duration::from_secs(60);

fn recording(left_out: &[&str]) -> Arc<Recording> {
    let mut loaded = Settings::load(Path::new("no such folder"));
    loaded.settings.skip_apps = left_out.iter().map(|app| app.to_string()).collect();
    Arc::new(Recording::new(&loaded, Arc::new(Lang::new("en", &[]))))
}

/// The part of the app between the system and the history.
struct Desk {
    platform: Box<dyn Platform>,
    events: Receiver<Event>,
    requests: Requests,
    jobs: Receiver<Job>,
    done: Receiver<Done>,
}

impl Desk {
    fn new() -> Desk {
        let (send, events) = mpsc::channel();
        let platform = hoardling_sys::start(move |event| {
            let _ = send.send(event);
        })
        .unwrap();
        let (send, jobs) = mpsc::channel();
        let (tell, done) = mpsc::channel();
        let done_with = move |done| {
            let _ = tell.send(done);
        };
        let requests = spawn(platform.clipboard(), recording(&[]), send, done_with).unwrap();
        Desk {
            platform,
            events,
            requests,
            jobs,
            done,
        }
    }

    /// What the event loop does.
    fn turn(&self) {
        let mut msg = MSG::default();
        // SAFETY: the message outlives the calls, and its window belongs to this thread.
        while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            unsafe { DispatchMessageW(&msg) };
        }
        for event in self.events.try_iter() {
            if event == Event::ClipboardChanged {
                self.requests.read();
            }
        }
        thread::sleep(Duration::from_millis(5));
    }

    fn wait_for(&self, what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < PATIENCE, "still waiting: {what}");
            self.turn();
        }
    }

    fn start(&self, steps: &[&str]) -> ole::Program {
        let program = ole::Program::start(steps);
        self.wait_for("the first step", || program.has_done_it());
        program
    }

    fn go_on(&self, program: &mut ole::Program) {
        program.go_on();
        self.wait_for("the next step", || program.has_done_it());
    }

    fn end(&self, mut program: ole::Program) {
        program.go_on();
        self.wait_for("its end", || program.has_ended());
    }

    /// What went to the history since the last look, and what else there was to say. A slow program
    /// has more time for the first `expected` of it.
    fn saved(&self, expected: usize) -> Vec<String> {
        let mut saved = Vec::new();
        let mut start = Instant::now();
        while start.elapsed() < Duration::from_secs(1)
            || (saved.len() < expected && start.elapsed() < PATIENCE)
        {
            self.turn();
            let before = saved.len();
            saved.extend(self.jobs.try_iter().map(|job| match job {
                Job::Capture(copied, ..) => copied.capture.text().unwrap_or("no text").to_string(),
                _ => "another job".to_string(),
            }));
            saved.extend(self.done.try_iter().filter_map(|done| match done {
                Done::NoCopy { rule, .. } => rule.map(|_| "(left out)".to_string()),
                Done::NotRead(e) => Some(format!("(not read: {e})")),
                _ => Some("(something else)".to_string()),
            }));
            if saved.len() > before {
                start = Instant::now();
            }
        }
        saved
    }

    /// As `View` does it.
    fn pause(&self) {
        self.requests.pause();
        self.platform.set_paused(true).unwrap();
    }

    fn resume(&self) {
        let number = self.platform.clipboard().number();
        self.platform.set_paused(false).unwrap();
        self.requests.resume(number, recording(&[]));
    }
}

#[test]
fn a_delivery_brings_no_copy_and_a_copy_is_never_lost_for_one() {
    let desk = Desk::new();
    let mut wrong = Vec::new();
    // Goes on after a mistake, so that one run shows them all.
    let mut check = |case: &str, expected: &[&str]| {
        let saved = desk.saved(expected.len());
        let clipboard = desk.platform.clipboard();
        let line = format!(
            "{case}: saved {saved:?}, number {}, delivered {:?}, unfinished {}",
            clipboard.number(),
            clipboard.delivered(),
            clipboard.may_be_unfinished()
        );
        eprintln!("delivery, {line}");
        if saved != expected {
            wrong.push(line);
        }
    };

    for (kinds, copy) in [
        ("a text", ole::text("one", false)),
        ("all kinds", ole::all_kinds("one", false)),
    ] {
        let mut program = desk.start(&[&copy, ole::DELIVER]);
        check(&format!("{kinds}, promised"), &["one"]);
        desk.go_on(&mut program);
        check(&format!("{kinds}, delivered"), &[]);
        desk.end(program);
        check(&format!("{kinds}, ended"), &[]);
    }

    // It has delivered only what we asked for, and that stays there.
    let program = desk.start(&[&ole::text("not delivered", false)]);
    check("not delivered", &["not delivered"]);
    desk.end(program);
    check("not delivered, ended", &[]);

    for (first, second) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("at once {first}, then {second}");
        let (one, two) = (ole::text("first", first), ole::text("second", second));
        let mut program = desk.start(&[&one, &two, ole::DELIVER]);
        check(&format!("{case}, first"), &["first"]);
        desk.go_on(&mut program);
        check(&format!("{case}, second"), &["second"]);
        desk.go_on(&mut program);
        // With nothing left to deliver it can as well have changed its copy, so that is saved again
        // rather than lost.
        let again: &[&str] = if second { &["second"] } else { &[] };
        check(&format!("{case}, delivered"), again);
        desk.end(program);
        check(&format!("{case}, ended"), &[]);
    }

    // The next copy after a pause counts, but not what was copied during it.
    for at_once in [false, true] {
        for delivers in [true, false] {
            let case = format!("from a pause, at once {at_once}, delivers {delivers}");
            desk.pause();
            let next = ole::text("after the pause", true);
            let secret = ole::text("secret", at_once);
            let step = if delivers { ole::DELIVER } else { &next };
            let mut program = desk.start(&[&secret, step]);
            desk.resume();
            check(&format!("{case}, resumed"), &[]);
            desk.go_on(&mut program);
            let expected: &[&str] = if delivers { &[] } else { &["after the pause"] };
            check(&format!("{case}, went on"), expected);
            desk.end(program);
            check(&format!("{case}, ended"), &[]);
        }
    }

    // A rule leaves it out and says so once.
    desk.requests.set_recording(recording(&["powershell.exe"]));
    for at_once in [false, true] {
        let case = format!("left out, at once {at_once}");
        let mut program = desk.start(&[&ole::text("secret", at_once), ole::DELIVER]);
        check(&format!("{case}, copied"), &["(left out)"]);
        desk.go_on(&mut program);
        check(&format!("{case}, delivered"), &[]);
        desk.end(program);
        check(&format!("{case}, ended"), &[]);
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
