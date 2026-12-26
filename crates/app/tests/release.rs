// The testing backend lets go of everything by itself, so this draws with the real renderer.

use hoardling::cues::{spans, wrap_code};
use hoardling::lang::Lang;
use hoardling::notice_queue::Cause;
use hoardling::screens::commands::answer;
use hoardling::screens::{Head, Page};
use hoardling::settings::{Look, Settings};
use hoardling::shape;
use hoardling::view::{Call, View};
use hoardling::{
    ClipRow, Clips, Frame, KeyHint, LookName, MainWindow, PreviewData, PreviewFile, PreviewKind,
    Qr, Theme,
};
use hoardling_core::Store;
use hoardling_sys::fake::Fake;
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{
    Platform, WindowAdapter, WindowEvent, duration_until_next_timer_update,
    update_timers_and_animations,
};
use slint::{
    Color, ComponentHandle, Image, LogicalPosition, ModelRc, PhysicalSize, PlatformError,
    Rgb8Pixel, SharedPixelBuffer, SharedString, VecModel,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

struct Counting;

static IN_USE: AtomicUsize = AtomicUsize::new(0);
/// Where every block of memory starts and how long it is, once a test has asked for it.
static BLOCKS: Mutex<Option<BTreeMap<usize, usize>>> = Mutex::new(None);

thread_local! {
    // The list of blocks takes memory too, which is not to be in it.
    static LISTING: Cell<bool> = const { Cell::new(false) };
}

fn with_blocks(change: impl FnOnce(&mut Option<BTreeMap<usize, usize>>)) {
    if !LISTING.replace(true) {
        change(&mut BLOCKS.lock().unwrap());
        LISTING.set(false);
    }
}

// SAFETY: every call goes to the system's allocator with the same layout.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        IN_USE.fetch_add(layout.size(), Ordering::Relaxed);
        // Without zeros, what a block held before could still be read in it.
        let memory = unsafe { System.alloc_zeroed(layout) };
        with_blocks(|blocks| {
            if let Some(blocks) = blocks {
                blocks.insert(memory as usize, layout.size());
            }
        });
        memory
    }

    unsafe fn dealloc(&self, memory: *mut u8, layout: Layout) {
        IN_USE.fetch_sub(layout.size(), Ordering::Relaxed);
        with_blocks(|blocks| {
            if let Some(blocks) = blocks {
                blocks.remove(&(memory as usize));
            }
        });
        unsafe { System.dealloc(memory, layout) }
    }
}

/// What follows "zq-" anywhere in the memory in use.
fn words_in_memory() -> BTreeSet<String> {
    let mut found = Vec::new();
    with_blocks(|blocks| {
        for (start, size) in blocks.iter().flatten() {
            // SAFETY: nobody can free the block as long as the list is locked, and all of it was
            // written to, at least with zeros.
            let bytes = unsafe { std::slice::from_raw_parts(*start as *const u8, *size) };
            for (at, _) in bytes.windows(3).enumerate().filter(|(_, w)| *w == b"zq-") {
                let word = bytes[at + 3..].iter().take_while(|b| b.is_ascii_graphic());
                found.push(word.map(|b| char::from(*b)).collect::<String>());
            }
        }
    });
    found.into_iter().collect()
}

#[global_allocator]
static COUNTING: Counting = Counting;

struct Screen(Rc<MinimalSoftwareWindow>);

impl Platform for Screen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

impl Screen {
    fn draw(&self) -> Vec<Rgb8Pixel> {
        update_timers_and_animations();
        self.0.request_redraw();
        let size = self.0.size();
        let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
        self.0.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, size.width as usize);
        });
        pixels
    }
}

fn pixel(colour: Color) -> Rgb8Pixel {
    Rgb8Pixel::new(colour.red(), colour.green(), colour.blue())
}

/// Writing to the pixels copies them if somebody else still holds them.
fn is_free(pixels: &mut SharedPixelBuffer<Rgb8Pixel>) -> bool {
    let before = pixels.as_bytes().as_ptr();
    pixels.make_mut_bytes().as_ptr() == before
}

const LOOKS: [LookName; 6] = [
    LookName::Sheet,
    LookName::Menu,
    LookName::Workbench,
    LookName::Glide,
    LookName::Still,
    LookName::Inset,
];

// The memory in use is counted for all threads.
static ALONE: Mutex<()> = Mutex::new(());

/// On a window with one clip, because a preview belongs to one.
fn open() -> (Screen, MainWindow) {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    let window = MainWindow::new().unwrap();
    window.global::<Clips>().on_wrap_code(wrap_code);
    window.global::<Clips>().on_backwards(shape::backwards);
    window.set_rows(ModelRc::new(VecModel::from(vec![ClipRow::default()])));
    screen.set_size(PhysicalSize::new(720, 440));
    (Screen(screen), window)
}

/// The pixels in every line of a part of the window that is 720 wide.
fn part(of: &ElementHandle) -> impl Iterator<Item = std::ops::Range<usize>> + use<> {
    let (at, size) = (of.absolute_position(), of.size());
    let (left, right) = (at.x.ceil() as usize, (at.x + size.width) as usize);
    let lines = at.y.ceil() as usize..((at.y + size.height) as usize).min(440);
    lines.map(move |y| y * 720 + left..y * 720 + right.min(720))
}

fn paste(action: &str) -> KeyHint {
    KeyHint {
        id: "paste".into(),
        action: action.into(),
        ..Default::default()
    }
}

fn labelled(window: &MainWindow, label: &str) -> ElementHandle {
    let mut found = ElementHandle::find_by_accessible_label(window, label);
    found.next().unwrap_or_else(|| panic!("no {label}"))
}

#[test]
fn text_from_the_right_ends_at_the_right() {
    let _alone = ALONE.lock();
    let (screen, window) = open();
    window.show().unwrap();
    for look in LOOKS {
        window.global::<Theme>().set_look(look);
        window.global::<Clips>().set_previewing(true);
        for (text, rtl) in [("abc", false), ("\u{5e9}\u{5dc}\u{5d5}\u{5dd}", true)] {
            window.set_preview(PreviewData {
                kind: PreviewKind::Prose,
                text: text.into(),
                rtl,
                ..Default::default()
            });
            screen.draw();
            let pixels = screen.draw();
            let lines: Vec<_> = part(&labelled(&window, text)).collect();
            let width = lines[0].len();
            let inked = |x: &usize| {
                lines
                    .iter()
                    .any(|y| pixels[y.start + x] != pixels[lines[0].start])
            };
            let found: Vec<usize> = (0..width).filter(inked).collect();
            let what = format!("{look:?}: {text} at {found:?} of {width}");
            let (first, last) = (found[0], found[found.len() - 1]);
            assert!(last - first < 60, "{what}");
            assert_eq!(first > width * 3 / 4, rtl, "{what}");
        }
    }
}

#[test]
fn the_gear_is_sharp_at_every_scale() {
    let _alone = ALONE.lock();
    let (screen, window) = open();
    // On the page of the clips every look has a button of its own.
    window
        .global::<Frame>()
        .set_shown(hoardling::Screen::Commands);
    window.show().unwrap();
    let ink = pixel(window.global::<Theme>().get_quiet());
    for scale_factor in [1.0, 1.25, 1.5, 2.0] {
        let changed = WindowEvent::ScaleFactorChanged { scale_factor };
        window.window().dispatch_event(changed);
        let whole = |length: f32| (length * scale_factor) as usize;
        let size = PhysicalSize::new(whole(720.0) as u32, whole(440.0) as u32);
        screen.0.set_size(size);
        let pixels = screen.draw();
        let at = |x: usize, y: usize| pixels[y * whole(720.0) + x];

        let bare = at(whole(660.0), whole(10.0));
        let drawn: Vec<_> = (whole(4.0)..whole(44.0))
            .flat_map(|y| (whole(670.0)..whole(716.0)).map(move |x| (x, y)))
            .filter(|(x, y)| at(*x, *y) != bare)
            .collect();
        let left = drawn.iter().map(|(x, _)| *x).min().unwrap();
        let right = drawn.iter().map(|(x, _)| *x).max().unwrap();
        let (top, bottom) = (drawn[0].1, drawn[drawn.len() - 1].1);
        let side = right - left;
        assert_eq!(side, bottom - top, "at {scale_factor}");
        assert!((whole(13.0)..=whole(15.0)).contains(&(side + 1)), "{side}");
        // Every tooth is like the others, and none ends in half a pixel.
        for (x, y) in drawn.iter().map(|(x, y)| (x - left, y - top)) {
            let here = at(left + x, top + y);
            for (x, y) in [(side - x, y), (x, side - y), (y, x)] {
                // Slint draws the four quarters of a ring not quite alike.
                let other = at(left + x, top + y);
                let same = here.r.abs_diff(other.r) < 32;
                assert!(same, "{x} {y} at {scale_factor}: {here:?}, {other:?}");
            }
            assert!(y > 0 || here == ink, "{x} at {scale_factor}");
        }
    }
}

#[test]
fn a_hidden_window_lets_go_of_what_it_showed() {
    let _alone = ALONE.lock();
    let (screen, window) = open();

    let show = |thumbnail: &SharedPixelBuffer<Rgb8Pixel>, image: &SharedPixelBuffer<Rgb8Pixel>| {
        let row = ClipRow {
            thumbnail: Image::from_rgb8(thumbnail.clone()),
            ..Default::default()
        };
        window.set_rows(ModelRc::new(VecModel::from(vec![row; 200])));
        window.set_preview(PreviewData {
            kind: PreviewKind::Image,
            image: Image::from_rgb8(image.clone()),
            ..Default::default()
        });
        window.show().unwrap();
        screen.draw();
    };
    let pixels = || {
        (
            SharedPixelBuffer::new(32, 20),
            SharedPixelBuffer::new(64, 40),
        )
    };
    // The check has to see that these are held. It makes a copy of them, so others go on from here.
    let (mut thumbnail, mut image) = pixels();
    show(&thumbnail, &image);
    assert!(!is_free(&mut thumbnail) && !is_free(&mut image));

    let (mut thumbnail, mut image) = pixels();
    show(&thumbnail, &image);
    // A list that a person has scrolled does not go back to its selection by itself.
    window
        .window()
        .dispatch_event(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(100.0, 200.0),
            delta_x: 0.0,
            delta_y: -1500.0,
        });
    screen.draw();

    window.hide().unwrap();
    window.set_rows(ModelRc::default());
    window.set_preview(PreviewData::default());
    update_timers_and_animations();
    assert!(is_free(&mut thumbnail), "the thumbnails are still held");
    assert!(is_free(&mut image), "the preview is still held");

    let show = |text: &str| {
        window.set_rows(ModelRc::new(VecModel::from(vec![ClipRow::default()])));
        window.show().unwrap();
        window.set_preview(PreviewData {
            kind: PreviewKind::Prose,
            text: text.into(),
            ..Default::default()
        });
        screen.draw();
        let shown = IN_USE.load(Ordering::Relaxed);
        window.hide().unwrap();
        window.set_rows(ModelRc::default());
        window.set_preview(PreviewData::default());
        update_timers_and_animations();
        (shown, IN_USE.load(Ordering::Relaxed))
    };
    // The first text also loads the font, which stays.
    let (_, before) = show("one line");
    let (shown, after) = show(&"one line\n".repeat(2000));
    assert!(shown > before + 1_000_000, "{before} bytes, then {shown}");
    assert!(after < before + 50_000, "{before} bytes, then {after}");
}

/// Asks for every word, as a screen reader does.
fn read_aloud(window: &MainWindow) {
    for element in ElementQuery::from_root(window).find_all() {
        element.accessible_label();
        element.accessible_description();
    }
}

#[test]
fn a_hidden_window_keeps_no_word_of_a_clip() {
    let _alone = ALONE.lock();
    with_blocks(|blocks| *blocks = Some(BTreeMap::new()));
    let (screen, window) = open();
    use PreviewKind::{Code, Colour, Files, Image, Prose};
    let clips = window.global::<Clips>();
    let mut held = Vec::new();
    let ways = LOOKS
        .iter()
        .flat_map(|look| [(*look, false), (*look, true)]);
    let ways = ways.flat_map(|way| [Prose, Code, Colour, Image, Files].map(|kind| (way, kind)));
    for ((look, previewing), kind) in ways {
        window.global::<Theme>().set_look(look);
        for found in [&[][..], &[0..1, 1..3]] {
            let matches = || spans("zq-", found);
            let row = |n: usize| ClipRow {
                age: "zq-age".into(),
                spoken_age: "zq-spoken-age".into(),
                time: "zq-time".into(),
                size: "zq-size".into(),
                source: "zq-program".into(),
                source_matches: matches(),
                line: format!("zq-line-{n}").into(),
                matches: matches(),
                kind,
                more: "zq-more".into(),
                second: "zq-second".into(),
                files: ModelRc::new(VecModel::from(vec!["zq-file".into(); 4])),
                host: "zq-host".into(),
                order: "zq-order".into(),
                ..Default::default()
            };
            let file = |n: usize| PreviewFile {
                name: format!("zq-name-{n}").into(),
                name_matches: matches(),
                folder: format!("zq-folder-{n}").into(),
                folder_matches: matches(),
            };
            window.set_rows(ModelRc::new((0..40).map(row).collect::<VecModel<_>>()));
            window.set_preview(PreviewData {
                kind,
                source: "zq-source".into(),
                detail: "zq-detail".into(),
                position: "zq-position".into(),
                text: "zq-text and more of it\n".repeat(200).into(),
                matches: matches(),
                files: ModelRc::new((0..60).map(file).collect::<VecModel<_>>()),
                ..Default::default()
            });
            clips.set_picked(ModelRc::new((0..3).map(row).collect::<VecModel<_>>()));
            clips.set_away(false);
            window.show().unwrap();
            let event = WindowEvent::WindowActiveChanged(true);
            window.window().dispatch_event(event);
            screen.draw();
            for text in ["a", "b"] {
                let text = SharedString::from(text);
                let event = WindowEvent::KeyPressed { text: text.clone() };
                window.window().dispatch_event(event);
                let event = WindowEvent::KeyReleased { text };
                window.window().dispatch_event(event);
                screen.draw();
            }
            clips.set_previewing(previewing);
            screen.draw();
            read_aloud(&window);
            let shown = words_in_memory();
            for word in ["line-0", "source", "text", "name-0"] {
                assert!(shown.contains(word), "{word} in {kind:?}");
            }

            let event = WindowEvent::WindowActiveChanged(false);
            window.window().dispatch_event(event);
            window.hide().unwrap();
            clips.invoke_forget();
            window.set_rows(ModelRc::default());
            window.set_preview(PreviewData::default());
            clips.set_picked(ModelRc::default());
            window.set_query("".into());
            shape::let_go(&window);
            drop(shown);
            let kept = words_in_memory();
            if !kept.is_empty() {
                let what = format!("{look:?} with {kind:?}, previewing {previewing}");
                held.push(format!("{what}, {} matches: {kept:?}", found.len()));
            }
        }
    }
    with_blocks(|blocks| *blocks = None);
    assert!(held.is_empty(), "{held:#?}");
}

/// The code of a clip, emptied when it is left as the contract asks for.
struct Code;

impl Page for Code {
    fn head(&self, _: &Lang) -> Head {
        Head::Title("zq-title".into())
    }

    fn show(self: Rc<Self>, _: &Rc<View>, window: &MainWindow, _: &str) {
        window.global::<Qr>().set_text("zq-code".into());
        window.global::<Qr>().set_sentence("zq-sentence".into());
    }

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        window.global::<Qr>().set_text("".into());
        window.global::<Qr>().set_sentence("".into());
    }

    fn keys(&self, _: &View, _: &MainWindow) -> Vec<KeyHint> {
        Vec::new()
    }
}

#[test]
fn a_hidden_app_keeps_no_word_of_a_screen_a_question_or_a_notice() {
    let _alone = ALONE.lock();
    let screen = Screen(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer));
    slint::platform::set_platform(Box::new(Screen(screen.0.clone()))).unwrap();
    screen.0.set_size(PhysicalSize::new(720, 440));
    let (post, calls) = std::sync::mpsc::channel::<Call>();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::in_memory().unwrap();
    let mut loaded = Settings::load(Path::new("no such folder"));
    loaded.settings.look = Look::Sheet;
    let send = move |call| drop(post.send(call));
    let view = View::new(dir.path(), store, loaded, Box::new(Fake::default()), send).unwrap();
    let turns = || {
        for _ in 0..30 {
            update_timers_and_animations();
            while let Ok(call) = calls.recv_timeout(std::time::Duration::from_millis(5)) {
                call(&view);
            }
        }
        update_timers_and_animations();
    };
    with_blocks(|blocks| *blocks = Some(BTreeMap::new()));
    /// The last one is what happens to it while the window is hidden.
    type Way = (&'static str, &'static str, fn(&Rc<View>), fn(&Rc<View>));
    let ways: [Way; 4] = [
        (
            "a clip",
            "position",
            |view| {
                let window = view.window().unwrap();
                window.set_rows(ModelRc::new(VecModel::from(vec![ClipRow::default()])));
                window.set_preview(PreviewData {
                    kind: PreviewKind::Prose,
                    position: "zq-position".into(),
                    ..Default::default()
                });
                window.global::<Clips>().set_primary(paste("zq-program"));
            },
            |_| {},
        ),
        (
            "a notice",
            "notice",
            |view| view.tell(Cause::SettingsProblem, "zq-notice"),
            // Until then the queue keeps it for the next opening.
            |view| view.end_notice(Cause::SettingsProblem),
        ),
        (
            "a question",
            "label",
            |view| {
                let rows = |_: &str| vec![answer("yes", "zq-label", "zq-about")];
                view.choose("zq-hint", rows, |_, _, _| Ok(()));
            },
            |_| {},
        ),
        (
            "a screen",
            "code",
            |view| view.go_with(hoardling::Screen::Qr, Rc::new(Code)),
            |_| {},
        ),
    ];
    let mut held = Vec::new();
    let looks = LOOKS.iter().flat_map(|look| ways.map(|way| (*look, way)));
    for (look, (what, word, show, over)) in looks {
        let what = format!("{what} in {look:?}");
        view.open();
        view.window().unwrap().global::<Theme>().set_look(look);
        turns();
        show(&view);
        turns();
        screen.draw();
        read_aloud(&view.window().unwrap());
        assert!(words_in_memory().contains(word), "{what}");
        view.close();
        turns();
        over(&view);
        turns();
        assert_eq!(view.shown(), hoardling::Screen::Clips);
        let kept = words_in_memory();
        if !kept.is_empty() {
            held.push(format!("{what}: {kept:?}"));
        }
        // Draws the clips again, so that the next one starts from nothing.
        view.open();
        turns();
        screen.draw();
        view.close();
        turns();
        let left = words_in_memory();
        if !left.is_empty() {
            held.push(format!("{what}, after the next opening: {left:?}"));
        }
    }
    with_blocks(|blocks| *blocks = None);
    assert!(held.is_empty(), "{held:#?}");
}

#[test]
fn a_match_shows_in_every_row() {
    let _alone = ALONE.lock();
    let (screen, window) = open();
    window.show().unwrap();
    let (prose, code) = (PreviewKind::Prose, PreviewKind::Code);
    let kinds = [(prose, false), (code, false), (prose, true), (code, true)];
    let schemes = [ColorScheme::Light, ColorScheme::Dark];
    for (look, scheme) in LOOKS
        .iter()
        .flat_map(|look| schemes.map(|scheme| (*look, scheme)))
    {
        window.global::<Theme>().set_look(look);
        window.global::<Theme>().set_wanted(scheme);
        let draw = |found: &[std::ops::Range<usize>]| {
            let row = |(kind, marked)| ClipRow {
                line: "select customer_id".into(),
                matches: spans("select", found),
                kind,
                marked,
                ..Default::default()
            };
            let mut rows: Vec<_> = kinds.map(row).into();
            rows.push(row((code, false)));
            window.set_rows(ModelRc::new(VecModel::from(rows)));
            window.set_selected(4);
            screen.draw();
            screen.draw()
        };
        let (plain, marked) = (draw(&[]), draw(&[0..1, 2..4]));
        let rows = ElementQuery::from_root(&window)
            .match_accessible_role(AccessibleRole::ListItem)
            .find_all();
        let rows = rows
            .iter()
            .filter(|row| row.accessible_item_index().is_some());
        assert_eq!(rows.clone().count(), 5);
        for row in rows {
            // The stripe of the selected row can have the colour of a mark too.
            let colours = |pixels: &[Rgb8Pixel]| {
                let mut colours = BTreeMap::new();
                for pixel in part(row).flat_map(|line| &pixels[line]) {
                    *colours.entry((pixel.r, pixel.g, pixel.b)).or_insert(0) += 1;
                }
                colours
            };
            let (before, after) = (colours(&plain), colours(&marked));
            let more = after
                .iter()
                .map(|(colour, count)| count - before.get(colour).unwrap_or(&0));
            let count = more.max().unwrap_or(0);
            let row = row.accessible_item_index();
            assert!(
                count > 40,
                "{count} pixels in row {row:?}, {look:?} {scheme:?}"
            );
        }
    }
}

// A folder with a match uses the regular text ink.
#[test]
fn a_folder_with_a_match_is_not_quiet() {
    let _alone = ALONE.lock();
    let (screen, window) = open();
    window.show().unwrap();
    let theme = window.global::<Theme>();
    theme.set_wanted(ColorScheme::Light);
    let folder = "/home/hill/lilli";
    let darkest = |matches: &[std::ops::Range<usize>]| {
        let file = PreviewFile {
            folder: folder.into(),
            folder_matches: spans(folder, matches),
            ..Default::default()
        };
        window.set_preview(PreviewData {
            kind: PreviewKind::Files,
            files: ModelRc::new(VecModel::from(vec![file])),
            ..Default::default()
        });
        let pixels = screen.draw();
        let lines = part(&labelled(&window, folder));
        lines
            .flat_map(|line| &pixels[line])
            .map(|p| p.r)
            .min()
            .unwrap()
    };
    let (quiet, text) = (darkest(&[]), darkest(&[6..10, 11..16]));
    assert_eq!(
        (quiet, text),
        (theme.get_quiet().red(), theme.get_text().red())
    );
}

#[test]
fn marks_cost_nothing_once_they_are_gone() {
    let _alone = ALONE.lock();
    let (screen, window) = open();
    let ink = pixel(window.global::<Theme>().get_found());

    let text = "le eleven letters\n".repeat(500);
    let found: Vec<_> = text.match_indices("le").map(|(at, _)| at..at + 2).collect();
    assert_eq!(found.len(), 1500);
    let row = ClipRow {
        line: "le eleven letters".into(),
        matches: spans("le eleven letters", &found[..3]),
        ..Default::default()
    };
    let show = |kind, matches: &[std::ops::Range<usize>]| {
        window.show().unwrap();
        // The cursor of the search blinks as long as the window has the focus.
        let away = WindowEvent::WindowActiveChanged(false);
        window.window().dispatch_event(away);
        window.set_rows(ModelRc::new(VecModel::from(vec![row.clone(); 20])));
        window.set_preview(PreviewData {
            kind,
            text: text.as_str().into(),
            matches: spans(&text, matches),
            ..Default::default()
        });
        let pixels = screen.draw();
        // They are there in the first picture, and without the clock of a cursor.
        let preview = pixels.iter().enumerate().filter(|(at, _)| at % 720 > 300);
        let inked = preview.filter(|(_, pixel)| **pixel == ink).count();
        assert_eq!(duration_until_next_timer_update(), None);

        window.hide().unwrap();
        window.set_rows(ModelRc::default());
        window.set_preview(PreviewData::default());
        update_timers_and_animations();
        assert_eq!(duration_until_next_timer_update(), None);
        (inked, IN_USE.load(Ordering::Relaxed))
    };
    for kind in [PreviewKind::Prose, PreviewKind::Code] {
        // The first time also loads the font, which stays.
        show(kind, &[]);
        let (none, before) = show(kind, &[]);
        let (inked, after) = show(kind, &found);
        assert!(inked > none + 1000, "{none} pixels, then {inked}");
        assert!(after < before + 50_000, "{before} bytes, then {after}");
    }
}

// To ask for the place of every letter takes time, and that at every key of a search.
#[test]
fn a_very_long_match_is_marked_at_its_start() {
    let _alone = ALONE.lock();
    let (screen, window) = open();
    window.show().unwrap();
    let ink = pixel(window.global::<Theme>().get_found());
    let text = "word ".repeat(1200);
    window.set_preview(PreviewData {
        kind: PreviewKind::Prose,
        text: text.as_str().into(),
        matches: spans(&text, &[0..text.len(), 0..0]),
        ..Default::default()
    });
    let marked = || screen.draw().iter().filter(|p| **p == ink).count();
    assert!(marked() > 20_000);
    for _ in 0..10 {
        window.invoke_run("scroll-page-down".into());
    }
    assert_eq!(marked(), 0);
}

#[test]
fn a_preview_that_is_there_first_starts_at_its_match_too() {
    let _alone = ALONE.lock();
    let (screen, window) = open();
    let ink = pixel(window.global::<Theme>().get_found());
    let text = format!("{0}needle\n{0}", "a line\n".repeat(100));
    let at = text.find("needle").unwrap();
    for kind in [PreviewKind::Prose, PreviewKind::Code] {
        // A new window learns its size when it is on the screen.
        screen.0.set_size(PhysicalSize::new(1, 1));
        window.set_preview(PreviewData {
            kind,
            text: text.as_str().into(),
            matches: spans(&text, &[at..at + 6, 0..0]),
            ..Default::default()
        });
        window.show().unwrap();
        screen.draw();
        screen.0.set_size(PhysicalSize::new(720, 440));
        let first = screen.draw().iter().position(|p| *p == ink);
        let top = first.map(|at| at / 720);
        assert!(top.is_some_and(|top| top < 200), "{kind:?}: {top:?}");
        window.hide().unwrap();
        window.set_preview(PreviewData::default());
    }
}

/// The middle one, in microseconds.
fn middle(times: &mut [Duration]) -> u128 {
    times.sort();
    times[times.len() / 2].as_micros()
}

// cargo test -p hoardling --test release what_every_look_costs -- --ignored --nocapture
#[test]
#[ignore = "prints how long things take, and proves nothing"]
fn what_every_look_costs() {
    use hoardling::LookName::{Glide, Inset, Menu, Sheet, Still, Workbench};
    let _alone = ALONE.lock();
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    let looks = [
        (Sheet, 832, 520),
        (Menu, 380, 460),
        (Workbench, 860, 528),
        (Glide, 680, 580),
        (Still, 492, 426),
        (Inset, 380, 368),
    ];
    let kind = |n: usize| match n % 3 {
        0 => PreviewKind::Code,
        _ => PreviewKind::Prose,
    };
    let rows = |found: &[std::ops::Range<usize>]| {
        let row = |n: usize| ClipRow {
            id: n.to_string().into(),
            line: format!("select {n} customers and what they spent").into(),
            matches: spans("select", found),
            source: "DBeaver".into(),
            size: "12 lines".into(),
            age: n.to_string().into(),
            age_unit: "m".into(),
            kind: kind(n),
            ..Default::default()
        };
        ModelRc::new((0..1000).map(row).collect::<VecModel<_>>())
    };
    let preview = |n: usize, found: &[std::ops::Range<usize>]| PreviewData {
        kind: kind(n),
        source: "DBeaver".into(),
        detail: "12 lines, 21:40".into(),
        text: format!("select {n} customers and what they spent\n")
            .repeat(12)
            .into(),
        matches: spans("select", found),
        ..Default::default()
    };
    let mut pixels = vec![Rgb8Pixel::default(); 860 * 580];
    let mut draw = |width: u32| {
        update_timers_and_animations();
        screen.draw_if_needed(|renderer| {
            renderer.render(&mut pixels, width as usize);
        });
    };

    let mut all: [[Vec<Duration>; 4]; 6] = Default::default();
    let mut memory = [(0, 0); 6];
    // The round that loads the fonts does not count, and the others take turns, so that a machine that
    // gets busier meets every look alike.
    for round in 0..6 {
        for (at, (look, width, height)) in looks.into_iter().enumerate() {
            let before = IN_USE.load(Ordering::Relaxed);
            let mut took: [Vec<Duration>; 4] = Default::default();
            let start = Instant::now();
            let window = MainWindow::new().unwrap();
            window.global::<Theme>().set_look(look);
            window.global::<Clips>().on_wrap_code(wrap_code);
            window.global::<Clips>().on_backwards(shape::backwards);
            screen.set_size(PhysicalSize::new(width, height));
            for opening in 0..3 {
                let (first, picture) = (rows(&[]), preview(0, &[]));
                let start = if opening == 0 { start } else { Instant::now() };
                window.global::<Clips>().set_away(false);
                window.set_rows(first);
                window.set_selected(0);
                window.set_preview(picture);
                window.show().unwrap();
                let active = WindowEvent::WindowActiveChanged(true);
                window.window().dispatch_event(active);
                draw(width);
                took[opening.min(1)].push(start.elapsed());

                let older = if look == Still { "up" } else { "down" };
                for n in 1..=40 {
                    let next = preview(n, &[]);
                    let start = Instant::now();
                    window.invoke_run(older.into());
                    window.set_preview(next);
                    draw(width);
                    took[2].push(start.elapsed());
                }
                for n in 1..=6 {
                    let found = 0..n;
                    let found = std::slice::from_ref(&found);
                    let (hits, picture) = (rows(found), preview(n, found));
                    let start = Instant::now();
                    window.set_query("select"[..n].into());
                    window.set_rows(hits);
                    window.set_selected(0);
                    window.set_preview(picture);
                    draw(width);
                    took[3].push(start.elapsed());
                }
                memory[at].0 = IN_USE.load(Ordering::Relaxed).saturating_sub(before);

                let away = WindowEvent::WindowActiveChanged(false);
                window.window().dispatch_event(away);
                window.hide().unwrap();
                window.global::<Clips>().invoke_forget();
                window.set_rows(ModelRc::default());
                window.set_preview(PreviewData::default());
                window.set_query("".into());
                shape::let_go(&window);
                update_timers_and_animations();
                memory[at].1 = IN_USE.load(Ordering::Relaxed).saturating_sub(before);
            }
            if round > 0 {
                for (all, took) in all[at].iter_mut().zip(took) {
                    all.extend(took);
                }
            }
        }
    }
    println!("look       new window  opening  one step  one letter  shown  hidden (us, KB)");
    for (at, (look, ..)) in looks.into_iter().enumerate() {
        let [new, opening, step, letter] = all[at].each_mut().map(|times| middle(times));
        let (shown, hidden) = (memory[at].0 / 1000, memory[at].1 / 1000);
        let look = format!("{look:?}");
        println!("{look:<10} {new:>10} {opening:>8} {step:>9} {letter:>11} {shown:>6} {hidden:>7}");
    }
}

#[test]
#[ignore = "run alone in release mode to measure first-start samples"]
fn first_start_pictures() {
    use hoardling::{Start, settings::Theme as Mode};
    let _alone = ALONE.lock();
    let screen = Screen(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer));
    slint::platform::set_platform(Box::new(Screen(screen.0.clone()))).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (post, calls) = std::sync::mpsc::channel::<Call>();
    let mut loaded = Settings::load(dir.path());
    loaded.settings.hotkey.clear();
    let v = View::new(
        dir.path(),
        Store::in_memory().unwrap(),
        loaded,
        Box::new(Fake::default()),
        move |call| drop(post.send(call)),
    )
    .unwrap();
    v.first_start();
    v.open();
    let w = v.window().unwrap();
    let s = w.global::<Start>();
    let draw = |name: &str| {
        let pixels = screen.draw();
        if let Some(folder) = std::env::var_os("HOARDLING_PICTURES") {
            let file =
                std::fs::File::create(Path::new(&folder).join(format!("{name}.png"))).unwrap();
            let size = screen.0.size();
            let mut encoder = png::Encoder::new(file, size.width, size.height);
            encoder.set_color(png::ColorType::Rgb);
            let data: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&data)
                .unwrap();
        }
    };
    let wait = || {
        let limit = Instant::now() + Duration::from_secs(5);
        while s.get_front().size().width == 0 || s.get_right().size().width == 0 {
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(13));
            let now = Instant::now();
            update_timers_and_animations();
            eprintln!("sample turn {:?}", now.elapsed());
        }
    };
    let used = || IN_USE.load(Ordering::Relaxed);
    for (mode, name) in [(1, "light"), (2, "dark")] {
        s.invoke_choose_mode(mode);
        draw(&format!("keys-{name}"));
        let before = used();
        s.invoke_no_shortcut();
        wait();
        draw(&format!("chooser-{name}"));
        let open = used();
        s.invoke_back();
        drop(screen.draw());
        assert_eq!(s.get_front().size().width, 0);
        eprintln!("heap bytes before {before}, open {open}, back {}", used());
    }
    s.invoke_no_shortcut();
    s.invoke_start();
    let turn = || {
        for _ in 0..8 {
            update_timers_and_animations();
            while let Ok(call) = calls.recv_timeout(Duration::from_millis(4)) {
                call(&v)
            }
        }
    };
    turn();
    v.go(hoardling::Screen::Look, "");
    turn();
    screen.0.set_size(PhysicalSize::new(760, 660));
    s.invoke_choose_look(4);
    for (mode, name) in [(Mode::Light, "light"), (Mode::Dark, "dark")] {
        s.invoke_choose_mode(if mode == Mode::Light { 1 } else { 2 });
        wait();
        draw(&format!("look-{name}"));
    }
    v.close();
    assert_eq!(s.get_front().size().width, 0);
    assert_eq!(s.get_left().size().width, 0);
    assert_eq!(s.get_right().size().width, 0);
    turn();
    eprintln!("heap after close {}", used());
}
