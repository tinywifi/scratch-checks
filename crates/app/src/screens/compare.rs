use super::{Head, Page};
use crate::direction::is_rtl;
use crate::edit_view::{Comparison, Row, Rows, comparison, folded_sentence};
use crate::keymap::readable;
use crate::lang::Lang;
use crate::view::View;
use crate::{ChangeKind, ChangeLine, ChangeRow, Compare, Help, KeyHint, MainWindow};
use hoardling_core::compare::{Change, compare};
use slint::{ComponentHandle, Model, ModelRc, ModelTracker, SharedString, StyledText, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use unicode_segmentation::UnicodeSegmentation;

include!("compare_desk.rs");
include!("changes_desk.rs");

/// Two clips beside each other.
#[derive(Default)]
pub struct ComparePage {
    /// Until the comparison has them.
    sides: RefCell<Option<[Side; 2]>>,
}

pub(crate) struct Side {
    pub(crate) name: String,
    pub(crate) is_code: bool,
    pub(crate) text: String,
}

impl ComparePage {
    pub(crate) fn new(sides: [Side; 2]) -> ComparePage {
        ComparePage {
            sides: RefCell::new(Some(sides)),
        }
    }
}

impl Page for ComparePage {
    fn head(&self, lang: &Lang) -> Head {
        Head::Title(lang.say("screens.compare", &[]))
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, _: &str) {
        let (lang, screen) = (view.lang(), window.global::<Compare>());
        set_words(&screen, lang.clone());
        let Some([left, right]) = self.sides.take() else {
            return fill(&screen, comparison(None, None), &lang);
        };
        screen.set_left_name(left.name.into());
        screen.set_right_name(right.name.into());
        screen.set_code(left.is_code && right.is_code);
        screen.set_sentence(lang.say("compare.working", &[]).into());
        let (post, serial) = (view.post.clone(), view.serial(&*self).unwrap_or_default());
        // Two long texts can take seconds.
        let started = thread::Builder::new()
            .name("compare".into())
            .spawn(move || {
                let found = comparison(Some(&left.text), Some(&right.text));
                post(Box::new(move |view| {
                    let page = view.still_open::<ComparePage>(serial);
                    if let Some((_, window)) = page.zip(view.window()) {
                        fill(&window.global::<Compare>(), found, &view.lang());
                        view.keys_changed();
                    }
                }));
            });
        if let Err(e) = started {
            let said = format!("Not compared: {e}.");
            screen.set_sentence(view.lang().english(&said).as_ref().into());
        }
    }

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        let screen = window.global::<Compare>();
        screen.set_rows(ModelRc::default());
        screen.set_changes(ModelRc::default());
        screen.set_left_name("".into());
        screen.set_right_name("".into());
        screen.set_note("".into());
    }

    fn keys(&self, view: &View, window: &MainWindow) -> Vec<KeyHint> {
        let (lang, screen) = (view.lang(), window.global::<Compare>());
        if !screen.get_sentence().is_empty() {
            return Vec::new();
        }
        let hint = |key: &str, action: &str, help: Help| KeyHint {
            id: SharedString::new(),
            key: readable(key).into(),
            action: lang.say(&format!("compare.key.{action}"), &[]).into(),
            label: help.label,
            description: help.description,
        };
        vec![
            hint("Down", "next", screen.get_next()),
            hint("Up", "previous", screen.get_previous()),
        ]
    }
}
