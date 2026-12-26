// How long the list of clips takes, with the real worker, store and renderer:
// cargo test --release -p hoardling --test speed -- --ignored --nocapture

use hoardling::settings::{Look, Settings};
use hoardling::view::{Call, View};
use hoardling::{Clips, MainWindow};
use hoardling_core::{Capture, Format, Origin, Store};
use hoardling_sys::fake::Fake;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent, update_timers_and_animations};
use slint::{ComponentHandle, Model, PhysicalSize, PlatformError, Rgb8Pixel, SharedString};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const CLIPS: usize = 10_000;

struct Screen(Rc<MinimalSoftwareWindow>);

impl Platform for Screen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

struct Bench {
    view: Rc<View>,
    calls: Receiver<Call>,
    screen: Rc<MinimalSoftwareWindow>,
    pixels: RefCell<Vec<Rgb8Pixel>>,
    longest_call: Cell<Duration>,
    /// The part of the last `time` before the drawing.
    undrawn: Cell<Duration>,
}

impl Bench {
    fn new(look: Look) -> Bench {
        let screen = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
        let (post, calls) = mpsc::channel();
        let post = move |call| {
            let _ = post.send(call);
        };
        let mut loaded = Settings::load(Path::new("no such folder"));
        loaded.settings.look = look;
        let platform = Box::new(Fake::default());
        let view = View::new(Path::new(""), history(), loaded, platform, post).unwrap();
        let size = PhysicalSize::new(860, 560);
        screen.set_size(size);
        Bench {
            view,
            calls,
            screen,
            pixels: RefCell::new(vec![Rgb8Pixel::default(); 860 * 560]),
            longest_call: Cell::default(),
            undrawn: Cell::default(),
        }
    }

    fn window(&self) -> MainWindow {
        self.view.window().unwrap()
    }

    fn call(&self, call: Call) {
        let start = Instant::now();
        call(&self.view);
        self.longest_call
            .set(self.longest_call.get().max(start.elapsed()));
    }

    fn draw(&self) {
        update_timers_and_animations();
        self.screen.draw_if_needed(|renderer| {
            renderer.render(&mut self.pixels.borrow_mut(), 860);
        });
    }

    /// Until `done` holds and is drawn, with the time that this took.
    fn time(&self, act: impl FnOnce(), done: impl Fn() -> bool) -> Duration {
        self.longest_call.take();
        let start = Instant::now();
        act();
        while !done() {
            self.call(self.calls.recv_timeout(Duration::from_secs(20)).unwrap());
        }
        self.undrawn.set(start.elapsed());
        self.draw();
        start.elapsed()
    }

    /// Lets everything else come to its end.
    fn rest(&self) {
        while let Ok(call) = self.calls.recv_timeout(Duration::from_millis(60)) {
            self.call(call);
        }
        self.draw();
    }

    fn rows(&self) -> usize {
        self.view.window().map_or(0, |w| w.get_rows().row_count())
    }

    fn press(&self, text: &str) {
        let text = SharedString::from(text);
        let window = self.window();
        let event = WindowEvent::KeyPressed { text: text.clone() };
        window.window().dispatch_event(event);
        window
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    }
}

// Always the same clips, without a crate for chance.
fn history() -> Store {
    let mut store = Store::in_memory().unwrap();
    let words = [
        "meeting", "room", "the", "is", "booked", "until", "half", "past", "two", "bring",
        "chairs", "and", "a", "map", "of", "Leipzig", "ticket", "invoice", "from", "March",
        "please", "check", "lease", "before", "Tuesday", "window", "history", "copy", "paper",
    ];
    let mut chance = 1u64;
    let mut next = move |most: usize| {
        chance = chance
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (chance >> 33) as usize % most
    };
    for n in 0..CLIPS {
        let mut sentence = |length: usize| {
            let words = (0..length).map(|_| words[next(words.len())]);
            words.collect::<Vec<_>>().join(" ")
        };
        let (name, data) = match n % 20 {
            0..10 => ("text/plain", format!("{} {n}", sentence(12)).into_bytes()),
            10..13 => {
                let name = sentence(1);
                let code = format!(
                    "fn {name}_{n}(count: usize) -> String {{\n    let mut out = Vec::new();\n    for at in 0..count {{\n        out.push(at * {n});\n    }}\n    out.join(\"{name}\")\n}}\n"
                );
                ("text/plain", code.into_bytes())
            }
            13..16 => {
                let lines = (0..60).map(|_| sentence(14)).collect::<Vec<_>>();
                let letter = format!("Hello {n},\n\n{}\n", lines.join("\n"));
                ("text/plain", letter.into_bytes())
            }
            16 => {
                let address = format!("https://www.example.org/{}/{n}?a=b", sentence(1));
                ("text/plain", address.into_bytes())
            }
            17 => {
                let files =
                    (0..6).map(|f| format!("file:///home/mira/{}-{n}-{f}.pdf", sentence(1)));
                let list = files.collect::<Vec<_>>().join("\r\n");
                ("text/uri-list", list.into_bytes())
            }
            18 => ("text/plain", format!("#{n:06x}").into_bytes()),
            _ => ("image/png", png(400, 250, n as u32)),
        };
        let clip = Capture {
            formats: vec![Format {
                name: name.into(),
                data,
            }],
            source_app: Some("notepad.exe".into()),
            at: 1_800_000_000_000 + n as i64 * 1000,
            origin: Origin::default(),
        };
        store.add(&clip).unwrap();
    }
    store
}

fn png(width: u32, height: u32, shade: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    let pixels: Vec<u8> = (0..width * height)
        .flat_map(|at| [at as u8, (at >> 8) as u8, shade as u8])
        .collect();
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    out
}

fn middle(mut times: Vec<Duration>) -> f64 {
    times.sort();
    times[times.len() / 2].as_secs_f64() * 1000.0
}

fn measure(look: Look) {
    let bench = Bench::new(look);
    bench.rest();
    let first = bench.time(|| bench.view.open(), || bench.rows() > 0);
    bench.rest();
    let mut opening = Vec::new();
    let mut listed = Vec::new();
    let mut calls = Vec::new();
    for _ in 0..15 {
        bench.view.close();
        bench.rest();
        opening.push(bench.time(|| bench.view.open(), || bench.rows() > 0));
        listed.push(bench.undrawn.get());
        calls.push(bench.longest_call.get());
        bench.rest();
    }

    let mut all_rows = Vec::new();
    let mut made = 0;
    for _ in 0..15 {
        bench.view.close();
        bench.rest();
        bench.time(|| bench.view.open(), || bench.rows() > 0);
        bench.rest();
        let rows = bench.window().get_rows();
        let start = Instant::now();
        made = (0..rows.row_count())
            .filter_map(|at| rows.row_data(at))
            .count();
        all_rows.push(start.elapsed());
    }
    bench.rest();
    let row = middle(all_rows) * 1000.0 / made as f64;

    // The newest clip is at the bottom there.
    let (away, back) = match look {
        Look::Still => ("up", "down"),
        _ => ("down", "up"),
    };
    let mut steps = Vec::new();
    let mut moved = Vec::new();
    for step in 0..300 {
        let window = bench.window();
        steps.push(bench.time(
            || {
                window.invoke_run(if step < 250 { away } else { back }.into());
                while let Ok(call) = bench.calls.try_recv() {
                    bench.call(call);
                }
            },
            || true,
        ));
        moved.push(bench.undrawn.get());
    }
    bench.rest();

    let mut letters = Vec::new();
    let mut found = Vec::new();
    let mut in_calls = Vec::new();
    for _ in 0..5 {
        for letter in "meeting".chars() {
            let before = bench.window().get_rows();
            let typed = letter.to_string();
            letters.push(bench.time(
                || bench.press(&typed),
                // Every search brings a new model, also one that finds as many clips.
                || bench.window().get_rows() != before,
            ));
            found.push(bench.undrawn.get());
            in_calls.push(bench.longest_call.get());
            bench.rest();
        }
        bench.press("\u{1b}");
        bench.rest();
    }
    let page = bench.window().global::<Clips>().get_page();
    println!(
        "{look:?}: first opening {:.1} ms, later {:.2} (undrawn {:.2}, longest call {:.2}), row {row:.2} µs, step {:.3} ms (undrawn {:.3}), letter {:.2} ms (undrawn {:.2}, longest call {:.2}), page {page}",
        first.as_secs_f64() * 1000.0,
        middle(opening),
        middle(listed),
        middle(calls),
        middle(steps),
        middle(moved),
        middle(letters),
        middle(found),
        middle(in_calls),
    );
}

#[test]
#[ignore = "measures, and tells nothing on a busy machine"]
fn how_long_the_list_takes() {
    for look in Look::ALL {
        thread::spawn(move || measure(look)).join().unwrap();
    }
}
