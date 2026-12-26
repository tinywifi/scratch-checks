//! Shows the window with made-up clips.
//!
//! cargo run --example window -- --look still --size 480x346 --theme dark --clips 1000 --select 5

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use hoardling::cues::{file_row, hints, is_code, key_hint, row_keys, set_age, spans, wrap_code};
use hoardling::direction::is_rtl;
use hoardling::keymap::Keymap;
use hoardling::lang::Lang;
use hoardling::settings::{Look, Settings};
use hoardling::{
    ClipRow, Clips, MainWindow, PreviewData, PreviewFile, PreviewKind, Span, Theme, hands, opening,
    shape, themes,
};
use slint::language::{ColorScheme, KeyboardModifiers};
use slint::{
    Color, ComponentHandle, Image, LogicalSize, MapModel, Model, ModelRc, Rgb8Pixel,
    SharedPixelBuffer, Timer, TimerMode, VecModel, Weak,
};

#[derive(Clone)]
struct Clip {
    id: usize,
    row: ClipRow,
    preview: PreviewData,
}

fn main() -> Result<(), slint::PlatformError> {
    let mut count = 1000;
    let mut selected = None;
    let mut notice = String::new();
    let mut query = String::new();
    let mut theme = ColorScheme::Unknown;
    let mut look = Look::Menu;
    let mut size = None;
    let mut args = std::env::args().skip(1);
    while let (Some(name), Some(value)) = (args.next(), args.next()) {
        match name.as_str() {
            "--clips" => count = value.parse().expect("--clips takes a number"),
            "--select" => selected = value.parse().ok(),
            "--notice" => notice = value,
            "--search" => query = value,
            "--look" => {
                let known = Look::ALL.into_iter().find(|look| look.name() == value);
                look = known.expect("--look takes the name of one");
            }
            "--size" => {
                let sides = value.split_once('x');
                let sides = sides.and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)));
                size = Some(sides.expect("--size takes two numbers, as in 480x346"));
            }
            "--theme" if value == "dark" => theme = ColorScheme::Dark,
            "--theme" if value == "light" => theme = ColorScheme::Light,
            _ => panic!("unknown option {name} {value}"),
        }
    }

    let window = MainWindow::new()?;
    window.global::<Theme>().set_wanted(theme);
    let settings = Settings {
        look,
        ..Settings::default()
    };
    themes::apply(&window, &settings, &hoardling::lang::Lang::new("en", &[]));
    window.set_notice(notice.into());
    window.set_row_keys(row_keys(&Keymap::default()));
    window.set_settings(key_hint("settings", "", &Keymap::default()));
    window
        .global::<Clips>()
        .on_command(|id| println!("command {id}"));
    window.global::<Clips>().on_wrap_code(wrap_code);
    window.global::<Clips>().on_backwards(shape::backwards);
    let mut clips = sample_clips(count);
    for (id, clip) in clips.iter_mut().enumerate() {
        clip.id = id;
        clip.row.id = id.to_string().into();
    }
    let first_recent = clips.iter().position(|clip| !clip.row.pinned);
    let first = first_recent.filter(|_| query.is_empty());
    let selected = selected.or(first).unwrap_or(0) as i32;
    let demo = Rc::new(Demo {
        window: window.as_weak(),
        clips: RefCell::new(clips),
        shown: Default::default(),
        anchor: Cell::default(),
        typed: Timer::default(),
    });
    demo.search(&query, selected);
    window.set_query(query.into());

    let of = demo.clone();
    window.on_key(move |text, held, repeated| of.on_key(&text, &held, repeated));
    let of = demo.clone();
    window.global::<Clips>().on_search(move |query| {
        of.search(&query, 0);
        of.say_matches(&query);
    });
    let of = demo.clone();
    window.global::<Clips>().on_removed(move |_| of.remove());
    let of = demo.clone();
    window
        .global::<Clips>()
        .on_moved(move |index, held| of.mark(index, &held));
    let of = demo.clone();
    window.on_preview_resized(move || of.show_preview());
    let of = demo.clone();
    window.global::<Clips>().on_chosen(move |index, plain| {
        println!("paste {index}{}", if plain { " as plain text" } else { "" });
        let _ = of.window.unwrap().hide();
    });
    let of = demo.clone();
    window.on_dismissed(move || {
        let _ = of.window.unwrap().hide();
    });

    window.show()?;
    let of_look = opening::normal(window.global::<Theme>().get_look(), 1.0);
    let (width, height) = size.unwrap_or((of_look.width as f32, of_look.height as f32));
    window.window().set_size(LogicalSize::new(width, height));
    slint::run_event_loop()?;
    window.hide()
}

struct Demo {
    window: Weak<MainWindow>,
    clips: RefCell<Vec<Clip>>,
    shown: RefCell<Rc<VecModel<Clip>>>,
    /// Where a selection with Shift starts.
    anchor: Cell<i32>,
    /// Runs out half a second after the last key of a search.
    typed: Timer,
}

impl Demo {
    fn on_key(&self, text: &str, held: &KeyboardModifiers, repeated: bool) -> bool {
        let window = self.window.unwrap();
        let run = |id: &str| shape::run(&window, id);
        hands::take(&window, text, held, repeated)
            || Keymap::default().pressed(text, held).is_some_and(run)
    }

    fn search(&self, query: &str, selected: i32) {
        let clips = self.clips.borrow();
        let found = clips.iter().filter_map(|clip| clip.matching(query));
        let found: Vec<Clip> = found.collect();
        let shown = Rc::new(VecModel::from(found));
        self.shown.replace(shown.clone());
        self.mark_sections();
        let window = self.window.unwrap();
        let rows = MapModel::new(shown, |clip: Clip| clip.row);
        window.set_rows(ModelRc::new(rows));
        window.set_selected(selected);
        self.anchor.set(selected);
        self.show_count(query);
        self.show_preview();
    }

    /// For screen readers, which would otherwise read the first match after every key.
    fn say_matches(&self, query: &str) {
        self.typed.stop();
        if query.is_empty() {
            return;
        }
        let status = match self.shown.borrow().row_count() {
            0 => "No matches".into(),
            1 => "1 match".into(),
            count => format!("{count} matches"),
        };
        let window = self.window.clone();
        let half = Duration::from_millis(500);
        self.typed.start(TimerMode::SingleShot, half, move || {
            window.unwrap().set_status(status.as_str().into());
        });
    }

    /// Shift marks everything up to the clip, and Control adds the clip or takes it out.
    fn mark(&self, index: i32, held: &KeyboardModifiers) {
        let shown = self.shown.borrow().clone();
        let none = !shown.iter().any(|clip| clip.row.marked);
        let from = self.anchor.get();
        if !held.shift {
            self.anchor.set(index);
        }
        for (row, mut clip) in shown.iter().enumerate() {
            let at = row as i32;
            let marked = if held.shift {
                from != index && (from.min(index)..=from.max(index)).contains(&at)
            } else if held.control {
                clip.row.marked != (at == index) || none && at == from
            } else {
                false
            };
            if clip.row.marked != marked {
                clip.row.marked = marked;
                shown.set_row_data(row, clip);
            }
        }
        // The clip that was taken out is no longer the selected one, if there is another.
        let marked = |row: usize| shown.row_data(row).is_some_and(|clip| clip.row.marked);
        if !marked(index as usize)
            && let Some(other) = (0..shown.row_count()).find(|row| marked(*row))
        {
            self.window.unwrap().set_selected(other as i32);
        }
        let count = shown.iter().filter(|clip| clip.row.marked).count();
        if count > 1 {
            let status = format!("{count} clips selected");
            self.window.unwrap().set_status(status.into());
        }
        self.show_preview();
    }

    fn remove(&self) {
        let window = self.window.unwrap();
        let shown = self.shown.borrow().clone();
        let selected = window.get_selected();
        let one = !shown.iter().any(|clip| clip.row.marked);
        for row in (0..shown.row_count()).rev() {
            let clip = shown.row_data(row).unwrap();
            if clip.row.marked || one && row as i32 == selected {
                shown.remove(row);
                self.clips.borrow_mut().retain(|other| other.id != clip.id);
            }
        }
        self.mark_sections();
        window.set_selected(selected.min(shown.row_count() as i32 - 1).max(0));
        self.anchor.set(window.get_selected());
        self.show_count(&window.get_query());
        self.show_preview();
    }

    fn mark_sections(&self) {
        let shown = self.shown.borrow();
        let mut kept = false;
        for (row, mut clip) in shown.iter().enumerate() {
            let starts = clip.row.pinned != kept;
            kept = clip.row.pinned;
            if clip.row.starts_section != starts {
                clip.row.starts_section = starts;
                shown.set_row_data(row, clip);
            }
        }
    }

    fn show_count(&self, query: &str) {
        let all = self.clips.borrow().len();
        let count = match query {
            "" => all.to_string(),
            _ => format!("{} / {all}", self.shown.borrow().row_count()),
        };
        self.window.unwrap().set_count(count.into());
    }

    fn show_preview(&self) {
        let window = self.window.unwrap();
        let clip = self.shown.borrow().row_data(window.get_selected() as usize);
        let mut preview = clip.map(|clip| clip.preview).unwrap_or_default();
        if preview.kind == PreviewKind::Image {
            let wide = window.get_preview_width() / PICTURE.0 as f32;
            let high = window.get_preview_height() / PICTURE.1 as f32;
            preview.image = picture(wide.min(high).min(1.0));
        }
        window.set_preview(preview);
        let shown = self.shown.borrow();
        let mut picked: Vec<ClipRow> = shown.iter().map(|clip| clip.row).collect();
        picked.retain(|row| row.marked);
        if picked.is_empty() {
            let open = shown.row_data(window.get_selected() as usize);
            picked.extend(open.map(|clip| clip.row));
        }
        let searches = !window.get_query().is_empty();
        let (settings, english) = (Settings::default(), Lang::new("en", &[]));
        let look = window.global::<Theme>().get_look();
        let hints = hints(&picked, searches, look, &settings, &english);
        window.set_keys(hints);
    }
}

fn sample_clips(count: usize) -> Vec<Clip> {
    let table: String = (1..=120)
        .map(|n| {
            format!(
                "{:02}.{:02}.2026;{}.{:02}\n",
                1 + n % 28,
                1 + n / 28,
                40 + n * 37 % 900,
                n * 53 % 100
            )
        })
        .collect();
    let recent = [
        text(
            "Thunderbird",
            "Could we move Thursday's call to 3 pm? The room is booked until half past two, and I'd like ten minutes to set up the projector before everyone comes in.\n\nIf that doesn't suit you, Friday before eleven works as well.",
        ),
        text(
            "Visual Studio Code",
            "fn retry<T, E>(mut attempts: u32, run: impl Fn() -> Result<T, E>) -> Result<T, E> {\n    loop {\n        match run() {\n            Ok(value) => return Ok(value),\n            Err(error) if attempts <= 1 => return Err(error),\n            Err(_) => attempts -= 1,\n        }\n    }\n}",
        ),
        colour("Figma", "#2F6F62", Color::from_rgb_u8(0x2f, 0x6f, 0x62)),
        image("Snipping Tool"),
        files(
            "File Explorer",
            &[
                ("lease-2027-signed-by-everyone.pdf", "D:\\Flat\\Contracts"),
                ("inventory.xlsx", "D:\\Flat\\Contracts"),
                ("meter readings.txt", "D:\\Flat\\Contracts"),
                ("hallway.jpg", "D:\\Flat\\Photos before moving in"),
                ("kitchen window.jpg", "D:\\Flat\\Photos before moving in"),
            ],
        ),
        text(
            "Firefox",
            "https://www.bahn.de/buchung/fahrplan/suche#sts=true&so=Leipzig%20Hbf&zo=Praha%20hl.n.&kl=2&r=13:16:KLASSENLOS:1&soid=A%3D1%40O%3DLeipzig%20Hbf%40X%3D12382049%40Y%3D51345479%40U%3D80%40L%3D8010205",
        ),
        text("Firefox", "東京都渋谷区神宮前1丁目14番30号"),
        text(
            "WhatsApp",
            "שלום מירה, הרכבת מגיעה ב-14:20 לתחנת Leipzig Hbf. נוכל להיפגש ליד הכניסה הראשית ולשתות קפה.\n\nלהתראות מחר!",
        ),
        text(
            "Windows Terminal",
            "ffmpeg -i talk.mkv -vf \"scale=1280:-2\" -c:v libx264 -crf 23 -preset slow -c:a aac -b:a 128k talk.mp4",
        ),
        text(
            "Notepad",
            "2 onions, 400 g chickpeas, coconut milk, spinach, cumin, rice",
        ),
        text(
            "Slack",
            "The numbers in the March sheet are net, the ones in April are gross.",
        ),
        text("Calculator", "1184.50"),
        text(
            "DBeaver",
            "select customer_id, count(*) as orders, sum(total) as spent\nfrom orders\nwhere placed_at >= date '2026-10-01'\ngroup by customer_id\nhaving count(*) > 3\norder by spent desc;",
        ),
        text("LibreOffice Calc", &table),
    ];
    let kept = [
        text(
            "Notepad",
            "Best regards,\nMira Holub\nTechnical editing and translation",
        ),
        text("Firefox", "DE02 1203 0000 0000 2020 51"),
        text(
            "Windows Terminal",
            "git log --oneline --graph --decorate --all",
        ),
    ];

    let kept_count = (count / 3).min(kept.len());
    let kept = kept.into_iter().take(kept_count).zip([5, 23, 58]);
    let mut clips = Vec::with_capacity(count);
    let english = Lang::new("en", &[]);
    for (mut clip, days) in kept {
        clip.row.pinned = true;
        clip.used(days * 1440 + 77, &english);
        clips.push(clip);
    }

    for (n, mut clip) in recent
        .into_iter()
        .cycle()
        .take(count - kept_count)
        .enumerate()
    {
        clip.used(n * (n + 5) / 2, &english);
        clips.push(clip);
    }
    clips
}

/// Where `text` has the letters of a search.
fn places(text: &str, query: &str) -> ModelRc<Span> {
    let letters = |text: &str| text.to_ascii_lowercase();
    let (text, query) = (letters(text), letters(query));
    let found = text.match_indices(&query);
    let found: Vec<_> = found
        .filter(|_| !query.is_empty())
        .map(|(at, part)| at..at + part.len())
        .collect();
    spans(&text, &found)
}

impl Clip {
    /// With the places of the matches, if it has any.
    fn matching(&self, query: &str) -> Option<Clip> {
        let mut clip = self.clone();
        clip.row.matches = places(&clip.row.line, query);
        clip.preview.matches = places(&clip.preview.text, query);
        let files = clip.preview.files.iter().map(|mut file| {
            file.name_matches = places(&file.name, query);
            file.folder_matches = places(&file.folder, query);
            file
        });
        let files: Vec<PreviewFile> = files.collect();
        let has = |file: &PreviewFile| {
            file.name_matches.row_count() + file.folder_matches.row_count() > 0
        };
        let first = files.iter().position(has);
        clip.preview.first_file = first.unwrap_or(0) as i32;
        clip.preview.files = ModelRc::new(VecModel::from(files));
        let count = clip.row.matches.row_count() + clip.preview.matches.row_count();
        (query.is_empty() || count > 0 || first.is_some()).then_some(clip)
    }

    fn used(&mut self, minutes_ago: usize, lang: &Lang) {
        let age = Duration::from_secs(minutes_ago as u64 * 60);
        set_age(&mut self.row, age, lang);
        // It is always the same evening, so that pictures can be compared.
        let now = 21 * 60 + 40;
        let days = (minutes_ago + 1439 - now) / 1440;
        let minutes = now + days * 1440 - minutes_ago;
        let time = format!("{:02}:{:02}", minutes / 60, minutes % 60);
        let when = match days {
            0 => time,
            _ => format!("{} {time}", before_christmas(days)),
        };
        let size = &self.preview.detail;
        self.preview.detail = match size.as_str() {
            "" => when.into(),
            _ => format!("{size}, {when}").into(),
        };
    }
}

fn before_christmas(days: usize) -> String {
    let (mut year, mut month, mut day) = (2026, 12, 25);
    for _ in 0..days {
        day -= 1;
        if day == 0 {
            (year, month) = if month == 1 {
                (year - 1, 12)
            } else {
                (year, month - 1)
            };
            day = match month {
                2 => 28,
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
        }
    }
    format!("{year}-{month:02}-{day:02}")
}

fn clip(kind: PreviewKind, source: &str, line: &str, detail: String) -> Clip {
    Clip {
        id: 0,
        row: ClipRow {
            line: line.trim().into(),
            source: source.into(),
            size: detail.as_str().into(),
            kind,
            ..Default::default()
        },
        preview: PreviewData {
            kind,
            source: source.into(),
            detail: detail.into(),
            ..Default::default()
        },
    }
}

fn text(source: &str, text: &str) -> Clip {
    // The app gets the first 200 characters on one line.
    let line: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let line: String = line.chars().take(200).collect();
    let (kind, detail) = if is_code(&line) {
        let detail = match text.lines().count() {
            1 => "1 line".into(),
            lines => format!("{lines} lines"),
        };
        (PreviewKind::Code, detail)
    } else {
        let detail = format!("{} characters", text.chars().count());
        (PreviewKind::Prose, detail)
    };
    let mut clip = clip(kind, source, &line, detail);
    clip.preview.text = text.into();
    clip.preview.rtl = is_rtl(text);
    clip
}

fn colour(source: &str, text: &str, colour: Color) -> Clip {
    let mut clip = clip(PreviewKind::Colour, source, text, String::new());
    clip.preview.text = text.into();
    clip.preview.colour = colour;
    clip.row.colour = colour;
    clip
}

fn image(source: &str) -> Clip {
    let detail = format!("{} \u{d7} {}", PICTURE.0, PICTURE.1);
    let mut clip = clip(PreviewKind::Image, source, &detail, detail.clone());
    clip.row.thumbnail = picture(40.0 / PICTURE.1 as f32);
    clip
}

fn files(source: &str, files: &[(&str, &str)]) -> Clip {
    let line = match files {
        [(only, _)] => only.to_string(),
        [(first, _), rest @ ..] => format!("{first} and {} more", rest.len()),
        [] => String::new(),
    };
    let detail = format!("{} files", files.len());
    let (name, more) = file_row(&line);
    let mut clip = clip(PreviewKind::Files, source, name, detail);
    clip.row.more = more.into();
    let files = files.iter().map(|(name, folder)| PreviewFile {
        name: (*name).into(),
        folder: (*folder).into(),
        ..Default::default()
    });
    clip.preview.files = ModelRc::new(files.collect::<VecModel<_>>());
    clip
}

const PICTURE: (u32, u32) = (960, 600);

/// Hills at dusk, painted at the size they are shown in because Slint shrinks an image badly.
fn picture(scale: f32) -> Image {
    let part = |side: u32| ((side as f32 * scale).round() as u32).max(1);
    let (width, height) = (part(PICTURE.0), part(PICTURE.1));
    let mut pixels = SharedPixelBuffer::<Rgb8Pixel>::new(width, height);
    for (index, pixel) in pixels.make_mut_slice().iter_mut().enumerate() {
        let x = (index as u32 % width) as f32 / width as f32;
        let y = (index as u32 / width) as f32 / height as f32;
        let hill = |level: f32, swing: f32, turns: f32| y > level + swing * (x * turns).sin();
        let (r, g, b) = if hill(0.82, 0.05, 5.0) {
            (38.0, 48.0, 58.0)
        } else if hill(0.68, 0.06, 8.0) {
            (74.0, 84.0, 98.0)
        } else if hill(0.56, 0.04, 13.0) {
            (124.0, 122.0, 134.0)
        } else {
            (150.0 + 90.0 * y, 160.0 + 40.0 * y, 188.0 - 30.0 * y)
        };
        *pixel = Rgb8Pixel::new(r as u8, g as u8, b as u8);
    }
    Image::from_rgb8(pixels)
}
