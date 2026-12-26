use super::{Head, Page};
use crate::edit_view::{Picture, qr_picture};
use crate::help::entry;
use crate::lang::Lang;
use crate::view::View;
use crate::{Help, KeyHint, MainWindow, Qr};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, SharedString};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

type QrWindow = MainWindow;

include!("qr_desk.rs");

/// The text of a clip for the camera of a phone.
#[derive(Default)]
pub struct QrPage {
    text: RefCell<String>,
}

impl QrPage {
    pub(crate) fn new(text: String) -> QrPage {
        QrPage {
            text: RefCell::new(text),
        }
    }
}

impl Page for QrPage {
    fn head(&self, lang: &Lang) -> Head {
        Head::Title(lang.say("screens.qr", &[]))
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, _: &str) {
        connect(window, self.text.take(), view.lang());
    }

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        let screen = window.global::<Qr>();
        // It has the text.
        screen.on_resized(|_| {});
        screen.set_code(Image::default());
        screen.set_text("".into());
        screen.set_sentence("".into());
    }

    fn keys(&self, _: &View, _: &MainWindow) -> Vec<KeyHint> {
        Vec::new()
    }
}
