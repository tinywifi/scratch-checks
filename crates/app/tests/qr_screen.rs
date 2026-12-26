// The app is built without an edition of the Slint language, and so is this. Slint warns about that
// with a deprecated constant.
#![allow(deprecated)]

mod clip_screens;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use clip_screens::*;
use hoardling::edit_view::{Picture, qr_picture};
use hoardling::help::entry;
use hoardling::lang::Lang;
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
use slint::language::ColorScheme;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::{Key, WindowEvent};
use slint::{
    ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel,
};

slint::slint! {
    import { Theme } from "../../ui/ui/theme.slint";
    import { Describe, Help } from "../../ui/ui/describe.slint";
    import { Keys } from "../../ui/ui/parts.slint";
    import { Qr, QrScreen } from "../../ui/ui/qr.slint";
    import { Around, FooterKey, Frame } from "clip_screens/frame.slint";

    export { Around, Describe, FooterKey, Help, Keys, Qr, Theme }

    export component Stage inherits Frame {
        public function open() { screen.open(); }

        screen := QrScreen { }
    }
}

impl Used for Stage {
    fn all(&self, role: AccessibleRole) -> Vec<ElementHandle> {
        all(self, role)
    }
}

type QrWindow = Stage;

include!("../src/screens/qr_desk.rs");

const WIFI: &str = "WIFI:T:WPA;S:Reading room;P:lamp-orchid-42;;";
const TOO_SMALL: &str = "There is no room for the code here. Make the window larger.";

struct Fixture {
    stage: Stage,
    calls: Rc<RefCell<Vec<String>>>,
}

fn open(text: &str, lang: &str) -> Fixture {
    let stage = Stage::new().unwrap();
    connect(&stage, text.into(), Arc::new(Lang::new(lang, &[])));
    let calls = Rc::new(RefCell::new(Vec::new()));
    let log = calls.clone();
    let around = stage.global::<Around>();
    around.on_left(move || log.borrow_mut().push("left".into()));
    stage.show().unwrap();
    stage.send(WindowEvent::WindowActiveChanged(true));
    stage.invoke_open();
    wait(1);
    Fixture { stage, calls }
}

/// What a camera reads in the drawn window, and how many pixels the code is wide with its edge.
fn scan(screen: &MinimalSoftwareWindow) -> Option<String> {
    let (size, pixels) = (screen.size(), draw(screen));
    let width = size.width as usize;
    let grey = |x: usize, y: usize| pixels[y * width + x].g;
    let mut picture =
        rqrr::PreparedImage::prepare_from_greyscale(width, size.height as usize, grey);
    let grids = picture.detect_grids();
    Some(grids.first()?.decode().ok()?.1)
}

#[test]
fn a_camera_can_read_it_at_every_size_and_in_both_themes() {
    let screen = screen();
    let long =
        "https://example.org/reading-room/bookings?week=2026-W48&room=214&seats=6 ".repeat(8);
    for text in [WIFI, &long, "Grüße aus 東京 🗼"] {
        let fixture = open(text, "en");
        for (width, height) in [(720, 440), (480, 260), (900, 700)] {
            for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
                set_size(&screen, width, height, scale);
                for scheme in [ColorScheme::Light, ColorScheme::Dark] {
                    fixture.stage.global::<Theme>().set_wanted(scheme);
                    wait(1);
                    draw(&screen);
                    let read = scan(&screen);
                    // Only one pixel for a square would fit, so there is a sentence instead.
                    let fits = text != long || (width, scale) != (480, 1.0);
                    assert_eq!(read.as_deref(), fits.then_some(text), "{width} at {scale}");
                    assert_eq!(fixture.stage.says(TOO_SMALL), !fits, "{width} at {scale}");
                }
            }
        }
    }
}

/// Every pixel of the code is black or white, so no square has a blurred edge, and the white edge
/// is four squares wide on each side.
#[test]
fn it_is_sharp_and_has_its_edge() {
    let screen = screen();
    let fixture = open(WIFI, "en");
    fixture
        .stage
        .global::<Theme>()
        .set_wanted(ColorScheme::Dark);
    for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
        set_size(&screen, 720, 440, scale);
        draw(&screen);
        let (pixels, width) = (draw(&screen), screen.size().width as usize);
        let code = fixture.stage.part(AccessibleRole::Image, "QR code");
        let (at, size) = (code.absolute_position(), code.size());
        let real = |length: f32| (length * scale).round() as usize;
        let (left, top, side) = (real(at.x), real(at.y), real(size.width));
        assert!(
            (left as f32 - at.x * scale).abs() < 0.01,
            "{} {scale}",
            at.x * scale
        );
        assert!(
            (top as f32 - at.y * scale).abs() < 0.01,
            "{} {scale}",
            at.y * scale
        );
        assert_eq!(
            side,
            fixture.stage.global::<Qr>().get_code().size().width as usize
        );
        let is = |x: usize, y: usize, value: u8| {
            let pixel = pixels[(top + y) * width + left + x];
            [pixel.r, pixel.g, pixel.b] == [value; 3]
        };
        let mut first = side;
        for y in 0..side {
            for x in 0..side {
                assert!(is(x, y, 0) || is(x, y, 255), "{x} {y} {scale}");
                if is(x, y, 0) {
                    first = first.min(x).min(y);
                }
            }
        }
        // The top left corner has a black line of seven squares.
        let line = (first..side).take_while(|&x| is(x, first, 0)).count();
        assert_eq!(first, line / 7 * 4, "{scale}");
        // As large as fits: with one more pixel for each square it would not.
        let room = (440.0 - FRAME) * scale;
        let squares = side / (line / 7);
        assert!(
            side as f32 <= room && (side + squares) as f32 > room - 32.0 * scale,
            "{side} {room}"
        );
    }
}

#[test]
fn a_text_that_is_too_long_gets_a_sentence() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = open(&"a".repeat(20_000), "en");
    let stage = &fixture.stage;
    let sentence =
        "This text is too long for a QR code. It has 20,000 bytes, and up to 2,953 always fit.";
    assert!(stage.says(sentence), "{:?}", stage.sentences());
    assert!(stage.all(AccessibleRole::Image).is_empty());
    stage.press(Key::Escape);
    assert_eq!(fixture.calls.take(), ["left"]);
}

#[test]
fn a_window_without_the_room_says_so() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = open(&"a".repeat(2_900), "en");
    let stage = &fixture.stage;
    // Its 185 squares need two pixels each.
    for (height, fits) in [(700.0, true), (440.0, false), (468.0, true)] {
        stage.resize(900.0, height);
        wait(1);
        assert_eq!(stage.says(TOO_SMALL), !fits, "{:?}", stage.sentences());
        assert_eq!(stage.all(AccessibleRole::Image).is_empty(), !fits);
    }
}

#[test]
fn a_screen_reader_gets_the_text_and_keys_reach_the_window() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = open(WIFI, "en");
    let stage = &fixture.stage;
    let code = stage.part(AccessibleRole::Image, "QR code");
    assert_eq!(code.accessible_description().unwrap(), WIFI);
    assert!(is_inside(&code, 720.0, 407.0));
    assert!(stage.says("Point the camera of your phone at it."));
    stage.press(Key::Tab);
    stage.press(Key::Escape);
    assert_eq!(fixture.calls.take(), ["left"]);
}

/// PICTURES=<folder> cargo test -p hoardling --test qr_screen -- --ignored pictures
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = picture_folder();
    let screen = screen();
    let letter = "The van with the shelves comes on Saturday 17 January at 4 pm. The crew needs the key to the north door and a parking permit for two vans. Please keep the loading bay free for about three hours, and call extension 214 if anything changes. ";
    let states: [(&str, &str, (u32, u32), &str); 7] = [
        ("wifi", WIFI, (720, 440), "en"),
        (
            "address",
            "https://example.org/reading-room/bookings?week=2026-W48&room=214",
            (720, 440),
            "en",
        ),
        ("long-text", &letter.repeat(4), (720, 440), "en"),
        ("too-long", &letter.repeat(40), (720, 440), "en"),
        ("too-long-de", &letter.repeat(40), (720, 440), "de"),
        ("small", WIFI, (480, 260), "de"),
        ("too-small", &letter.repeat(12), (480, 260), "de"),
    ];
    for (name, text, (width, height), lang) in states {
        for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
            for scale in [1.0, 2.0] {
                let fixture = open(text, lang);
                fixture.stage.global::<Theme>().set_wanted(scheme);
                let around = fixture.stage.global::<Around>();
                around.set_name("Search".into());
                around.set_footer(ModelRc::new(VecModel::from(vec![FooterKey {
                    key: "Esc".into(),
                    action: "back".into(),
                }])));
                set_size(&screen, width, height, scale);
                draw(&screen);
                wait(1);
                let file = format!("{name}-{theme}-{}.png", (scale * 100.0) as u32);
                save(&screen, &folder.join(file));
            }
        }
    }
}
