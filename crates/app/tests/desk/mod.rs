//! The app without a system: the real window, worker and store, on a clipboard in memory.

// Each test program uses only some of it.
#![allow(dead_code)]

use hoardling::cli::Command;
use hoardling::instance::Answer;
use hoardling::settings::{Loaded, Look, Settings};
use hoardling::view::{self, Call, View};
use hoardling::worker::Job;
use hoardling::{Clips, MainWindow};
use hoardling_core::{Capture, Format, Origin, Source, Store};
use hoardling_sys::Event;
use hoardling_sys::fake::Fake;
use slint::language::KeyboardModifiers;
use slint::platform::WindowEvent;
use slint::{ComponentHandle, Model, SharedString};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};
use tempfile::TempDir;

pub const PATIENCE: Duration = Duration::from_secs(20);
pub const HOTKEY: Event = Event::Hotkey(1);

thread_local! {
    static READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// For a test that has set a platform of its own, such as one that draws.
pub fn has_platform() {
    READY.set(true);
}

pub struct App {
    pub view: Rc<View>,
    pub fake: Fake,
    pub calls: Receiver<Call>,
    pub post: Sender<Call>,
    /// Where the settings are saved.
    pub dir: TempDir,
}

impl App {
    pub fn new() -> App {
        App::with(Store::in_memory().unwrap(), sheet())
    }

    pub fn with(store: Store, settings: Settings) -> App {
        App::on(Fake::default(), store, settings)
    }

    pub fn on(fake: Fake, store: Store, settings: Settings) -> App {
        let mut loaded = Settings::load(Path::new("no such folder"));
        loaded.settings = settings;
        App::loaded(fake, store, loaded)
    }

    pub fn loaded(fake: Fake, store: Store, loaded: Loaded) -> App {
        App::in_dir(tempfile::tempdir().unwrap(), fake, store, loaded)
    }

    pub fn in_dir(dir: TempDir, fake: Fake, store: Store, loaded: Loaded) -> App {
        // Only once for each test, even if it has several apps.
        if !READY.replace(true) {
            i_slint_backend_testing::init_no_event_loop();
        }
        let (post, calls) = mpsc::channel();
        let send = post.clone();
        let later = move |call| {
            let _ = send.send(call);
        };
        let platform = Box::new(fake.clone());
        let view = View::new(dir.path(), store, loaded, platform, later).unwrap();
        App {
            view,
            fake,
            calls,
            post,
            dir,
        }
    }

    /// As the thread of the command line does it.
    pub fn obey(&self, command: Command) -> JoinHandle<Answer> {
        let (gate, post) = (self.view.gate(), self.post.clone());
        thread::spawn(move || {
            view::obey(command, &gate, |call| {
                let _ = post.send(call);
            })
        })
    }

    pub fn answer(&self, command: Command) -> Answer {
        let answer = self.obey(command);
        self.until("an answer", |_| answer.is_finished());
        answer.join().unwrap()
    }

    /// Handles what the other threads send until `done` holds.
    pub fn until(&self, what: &str, done: impl Fn(&App) -> bool) {
        let end = Instant::now() + PATIENCE;
        while !done(self) {
            assert!(Instant::now() < end, "still waiting: {what}");
            if let Ok(call) = self.calls.recv_timeout(Duration::from_millis(10)) {
                call(&self.view);
            }
            settle();
        }
    }

    /// Lets the pause come to its end.
    pub fn resume(&self) {
        self.view.pause(false);
        self.until("the end of the pause", |app| {
            app.fake.calls().ends_with(&["resume"])
        });
    }

    /// Handles what they send for long enough that a copy would have shown up in the list.
    pub fn wait(&self) {
        let end = Instant::now() + Duration::from_millis(300);
        self.until("some time has passed", |_| Instant::now() > end);
    }

    pub fn copy(&self, text: &str) {
        self.fake.copy(capture(text), vec![source("notepad.exe")]);
        self.view.on_event(Event::ClipboardChanged);
    }

    /// This program marks what is on the clipboard as private.
    pub fn mark(&self, program: &str) {
        let reads = self.fake.reads();
        self.fake.mark_private(vec![source(program)]);
        self.view.on_event(Event::ClipboardChanged);
        self.until("the mark is seen", |app| app.fake.reads() > reads);
    }

    /// Copies something new, and gives its text once it is listed and selected.
    pub fn copy_secret(&self, number: u32) -> String {
        let secret = format!("secret {number}");
        self.copy(&secret);
        self.until("the copy", |app| {
            app.lines().first().is_some_and(|line| *line == secret)
        });
        self.select(0);
        secret
    }

    /// The same with clips from an earlier run.
    pub fn open_on_old(texts: &[&str]) -> App {
        let mut store = Store::in_memory().unwrap();
        for text in texts {
            store.add(&capture(text)).unwrap();
        }
        let app = App::with(store, sheet());
        app.view.on_event(HOTKEY);
        app.until("the rows", |app| app.lines().len() == texts.len());
        app
    }

    /// Handles all that the history was asked for so far.
    pub fn catch_up(&self) {
        let done = Arc::new(AtomicBool::default());
        let tell = done.clone();
        self.view.send(Job::Read(Box::new(move |_| {
            Box::new(move |_| tell.store(true, Ordering::SeqCst))
        })));
        self.until("the answers", |_| done.load(Ordering::SeqCst));
    }

    /// Opens the window on these clips, the last one on top.
    pub fn open_with(texts: &[&str]) -> App {
        let app = App::new();
        app.view.on_event(HOTKEY);
        for (n, text) in texts.iter().enumerate() {
            app.copy(text);
            app.until("the copy is listed", |app| app.lines().len() == n + 1);
        }
        app.select(0);
        app
    }

    pub fn window(&self) -> MainWindow {
        self.view.window().expect("an open window")
    }

    pub fn lines(&self) -> Vec<String> {
        let rows = self.view.window().map(|w| w.get_rows());
        let rows = rows
            .into_iter()
            .flat_map(|rows| rows.iter().collect::<Vec<_>>());
        rows.map(|row| row.line.into()).collect()
    }

    /// Like a click on that row.
    pub fn select(&self, index: i32) {
        let window = self.window();
        window.set_selected(index);
        window
            .global::<Clips>()
            .invoke_moved(index, KeyboardModifiers::default());
        settle();
    }

    pub fn selected_line(&self) -> String {
        self.lines()[self.window().get_selected() as usize].clone()
    }

    pub fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        let window = self.window();
        window
            .window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        window
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        settle();
    }

    pub fn resize(&self, width: u32, height: u32) {
        let size = slint::PhysicalSize::new(width, height);
        self.window().window().set_size(size);
        settle();
    }

    /// The key goes down, in the same turn as what came before it.
    pub fn hold(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.window()
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text });
    }

    /// Slint knows the held keys of a thread, so the next app there would still have this one.
    pub fn release(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.window()
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    }

    pub fn type_text(&self, text: &str) {
        for letter in text.chars() {
            self.press(letter);
        }
    }

    pub fn calls(&self, after: &str) -> Vec<&'static str> {
        let calls = self.fake.calls();
        let at = calls.iter().rposition(|call| *call == after).unwrap();
        calls[at + 1..].to_vec()
    }
}

/// Most tests need a preview beside the rows.
pub fn sheet() -> Settings {
    Settings {
        look: Look::Sheet,
        ..Settings::default()
    }
}

pub fn settle() {
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
}

pub fn capture(text: &str) -> Capture {
    Capture {
        formats: vec![format("text/plain", text), format("text/html", text)],
        source_app: None,
        at: UNIX_EPOCH.elapsed().unwrap().as_millis() as i64,
        origin: Origin::default(),
    }
}

pub fn source(program: &str) -> Source {
    Source {
        program: Some(program.into()),
        ..Source::default()
    }
}

pub fn format(name: &str, text: &str) -> Format {
    Format {
        name: name.into(),
        data: text.into(),
    }
}
