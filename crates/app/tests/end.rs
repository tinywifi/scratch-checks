//! `quit` with a real event loop, which there can be only one of in a process.

use hoardling::images::SaveError;
use hoardling::log;
use hoardling::settings::Settings;
use hoardling::view::{self, View};
use hoardling_core::{Capture, Format, Origin, Source, Store};
use hoardling_sys::Event;
use hoardling_sys::fake::Fake;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

/// Copies something, quits at once and gives the time until the event loop has ended.
fn copy_and_quit(fake: &Fake, history: &Path) -> Duration {
    copy_and_quit_after(|_| {}, fake, history)
}

fn copy_and_quit_after(first: impl FnOnce(&View), fake: &Fake, history: &Path) -> Duration {
    let loaded = Settings::load(Path::new("no such folder"));
    let store = Store::open(history).unwrap().store;
    let platform = Box::new(fake.clone());
    let view = View::new(Path::new(""), store, loaded, platform, view::post).unwrap();
    view.install();
    let capture = Capture {
        formats: vec![Format {
            name: "text/plain".into(),
            data: b"last".to_vec(),
        }],
        source_app: None,
        at: 0,
        origin: Origin::default(),
    };
    fake.copy(capture, vec![Source::default()]);
    view.on_event(Event::ClipboardChanged);
    first(&view);
    let start = Instant::now();
    slint::invoke_from_event_loop(move || view::post(Box::new(|view| view.quit()))).unwrap();
    slint::run_event_loop_until_quit().unwrap();
    let took = start.elapsed();
    View::uninstall();
    took
}

/// How often the end was noted as too early.
fn noted() -> usize {
    let lines = log::recent();
    let is_one = |line: &&String| line.contains("may be lost");
    lines.iter().filter(is_one).count()
}

fn saved(history: &Path) -> usize {
    let store = Store::open(history).unwrap().store;
    store.recent(10, None).unwrap().len()
}

#[test]
fn quit_waits_for_the_last_copy_but_not_for_ever() {
    i_slint_backend_testing::init_integration_test_with_system_time();
    let dir = tempfile::tempdir().unwrap();
    let slow = Duration::from_secs(1);
    let most = Duration::from_secs(5);

    // This program never hands over its copy. It comes first, since the end of the wait would reach
    // the next event loop.
    let history = dir.path().join("stuck.db");
    let fake = Fake::default();
    let _held = fake.hold_reads();
    let took = copy_and_quit(&fake, &history);
    assert!(took >= most && took < 2 * most, "{took:?}");
    assert_eq!(saved(&history), 0);
    assert_eq!(noted(), 1);

    // A picture may take longer than that.
    let history = dir.path().join("picture.db");
    let picture = dir.path().join("a.png");
    let save = |view: &View| {
        let picture = picture.clone();
        view.write_picture(move || {
            thread::sleep(most + slow);
            fs::write(picture, "whole").map_err(SaveError::Failed)
        });
    };
    let took = copy_and_quit_after(save, &Fake::default(), &history);
    assert_eq!(fs::read(&picture).unwrap(), b"whole");
    assert_eq!(saved(&history), 1);
    assert_eq!(noted(), 1);
    assert!(took < 2 * most, "{took:?}");

    let history = dir.path().join("slow.db");
    let fake = Fake::default();
    let took = thread::scope(|scope| {
        scope.spawn(|| {
            let held = fake.hold_reads();
            thread::sleep(slow);
            drop(held);
        });
        copy_and_quit(&fake, &history)
    });
    assert_eq!(saved(&history), 1);
    assert_eq!(noted(), 1);
    assert!(took < most, "{took:?}");
}
