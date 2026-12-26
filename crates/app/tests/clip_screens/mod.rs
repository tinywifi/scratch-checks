//! What the tests of the editor, the comparison and the QR code have in common.

// Each of them is a program of its own and uses only some of it.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use hoardling::help::entry;
use hoardling::lang::Lang;
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, mock_elapsed_time};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, PhysicalSize, PlatformError, Rgb8Pixel,
    SharedString,
};

/// The head and the footer of the window with their lines, which a screen does not get.
pub const FRAME: f32 = 48.0 + 1.0 + 1.0 + 32.0;

/// Where the keys in a text field are others.
const IS_MAC: bool = cfg!(target_os = "macos");

pub fn wait(millis: u64) {
    // A window that is really drawn starts its timers by the real clock, which may be ahead.
    slint::platform::update_timers_and_animations();
    mock_elapsed_time(Duration::from_millis(millis));
}

/// Label, description and cost of a feature.
pub fn feature(lang: &Lang, id: &str) -> [SharedString; 3] {
    let entry = entry(id).unwrap();
    [lang.label(entry).into(), lang.text(entry).into(), "".into()]
}

/// The same for a control that only this screen has.
pub fn control(lang: &Lang, key: &str, values: &[(&str, &str)]) -> [SharedString; 3] {
    let text = lang.say(&format!("{key}-text"), values);
    [lang.say(key, values).into(), text.into(), "".into()]
}

/// What a person and a screen reader do with a window.
pub trait Used: ComponentHandle + Sized {
    fn send(&self, event: WindowEvent) {
        self.window().dispatch_event(event);
        wait(1);
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.send(WindowEvent::KeyPressed { text: text.clone() });
        self.send(WindowEvent::KeyReleased { text });
    }

    /// One long press.
    fn hold(&self, key: impl Into<SharedString>, repeats: u32) {
        let text = key.into();
        self.send(WindowEvent::KeyPressed { text: text.clone() });
        for _ in 0..repeats {
            self.send(WindowEvent::KeyPressRepeated { text: text.clone() });
        }
        self.send(WindowEvent::KeyReleased { text });
    }

    fn with(&self, held: &[Key], key: impl Into<SharedString>) {
        for held in held {
            let text = (*held).into();
            self.send(WindowEvent::KeyPressed { text });
        }
        self.press(key);
        for held in held {
            let text = (*held).into();
            self.send(WindowEvent::KeyReleased { text });
        }
    }

    /// Of a line in a text field. Home and End do nothing there on a Mac, and Slint says Control for Cmd.
    fn go_to_start(&self) {
        if IS_MAC {
            self.with(&[Key::Control], Key::LeftArrow);
        } else {
            self.press(Key::Home);
        }
    }

    fn go_to_end(&self) {
        if IS_MAC {
            self.with(&[Key::Control], Key::RightArrow);
        } else {
            self.press(Key::End);
        }
    }

    fn write(&self, text: &str) {
        for letter in text.chars() {
            self.press(letter);
        }
    }

    fn resize(&self, width: f32, height: f32) {
        let size = LogicalSize::new(width, height);
        self.send(WindowEvent::Resized { size });
    }

    fn click(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        self.send(WindowEvent::PointerMoved { position });
        self.send(WindowEvent::PointerPressed { position, button });
        self.send(WindowEvent::PointerReleased { position, button });
    }

    fn drag(&self, from: (f32, f32), to: (f32, f32)) {
        let position = LogicalPosition::new(from.0, from.1);
        let button = PointerEventButton::Left;
        self.send(WindowEvent::PointerMoved { position });
        self.send(WindowEvent::PointerPressed { position, button });
        let position = LogicalPosition::new(to.0, to.1);
        self.send(WindowEvent::PointerMoved { position });
        self.send(WindowEvent::PointerReleased { position, button });
    }

    fn roll(&self, by: f32) {
        self.send(WindowEvent::PointerScrolled {
            position: LogicalPosition::new(300.0, 250.0),
            delta_x: 0.0,
            delta_y: by,
        });
    }

    fn all(&self, role: AccessibleRole) -> Vec<ElementHandle>;

    fn part(&self, role: AccessibleRole, label: &str) -> ElementHandle {
        let found = self.all(role);
        let mut found = found
            .into_iter()
            .filter(|part| part.accessible_label().is_some_and(|name| name == label));
        found
            .next()
            .unwrap_or_else(|| panic!("no {role:?} {label}"))
    }

    fn click_on(&self, label: &str) {
        let button = self.part(AccessibleRole::Button, label);
        let (at, size) = (button.absolute_position(), button.size());
        self.click(at.x + size.width / 2.0, at.y + size.height / 2.0);
    }

    /// All that is only read.
    fn sentences(&self) -> Vec<String> {
        let texts = self.all(AccessibleRole::Text);
        let labels = texts.iter().filter_map(|text| text.accessible_label());
        labels.map(String::from).collect()
    }

    fn says(&self, sentence: &str) -> bool {
        self.sentences().iter().any(|text| text == sentence)
    }
}

pub fn all(
    window: &impl i_slint_backend_testing::ElementRoot,
    role: AccessibleRole,
) -> Vec<ElementHandle> {
    ElementQuery::from_root(window)
        .match_accessible_role(role)
        .find_all()
}

/// Whether all of it is in the window.
pub fn is_inside(part: &ElementHandle, width: f32, height: f32) -> bool {
    let (at, size) = (part.absolute_position(), part.size());
    at.x >= 0.0
        && at.y >= 0.0
        && at.x + size.width <= width + 0.5
        && at.y + size.height <= height + 0.5
}

struct Screen(Rc<MinimalSoftwareWindow>);

impl Platform for Screen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

/// For a window that is really drawn. The next one that is made is on it.
pub fn screen() -> Rc<MinimalSoftwareWindow> {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    screen
}

pub fn set_size(screen: &MinimalSoftwareWindow, width: u32, height: u32, scale: f32) {
    screen.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    let real = |side: u32| (side as f32 * scale) as u32;
    screen.set_size(PhysicalSize::new(real(width), real(height)));
    wait(1);
}

pub fn draw(screen: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    slint::platform::update_timers_and_animations();
    screen.request_redraw();
    let size = screen.size();
    let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
    screen.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, size.width as usize);
    });
    pixels
}

pub fn save(screen: &MinimalSoftwareWindow, path: &Path) {
    let size = screen.size();
    let pixels = draw(screen);
    let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    let file = std::fs::File::create(path).unwrap();
    let mut picture = png::Encoder::new(file, size.width, size.height);
    picture.set_color(png::ColorType::Rgb);
    let mut picture = picture.write_header().unwrap();
    picture.write_image_data(&bytes).unwrap();
}

/// Where the pictures for a person to look at go.
pub fn picture_folder() -> PathBuf {
    std::env::var_os("PICTURES")
        .expect("PICTURES is set")
        .into()
}
