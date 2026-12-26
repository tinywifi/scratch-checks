use super::{Head, News, Page};
use crate::commands::Here;
use crate::commands::text::{add_clips, paste_text};
use crate::cues;
use crate::help;
use crate::keymap::{Keymap, readable};
use crate::lang::Lang;
use crate::palette::{Applies, Palette};
use crate::settings::TextChain;
use crate::view::View;
use crate::{
    Help, KeyHint, MainWindow, MainWindow as Frame, NamePart, TextTools, ToolRow, ToolText,
};
use hoardling_core::ClipId;
use hoardling_core::transform::{Transform, TransformError, chain};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::mem;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

include!("text_bench.rs");

/// The text tools, on the clip that was marked when they were asked for.
#[derive(Default)]
pub struct TextPage {
    /// Without them the marked clip and no tool.
    asked: Option<(Here, &'static str)>,
    bench: RefCell<Option<Rc<RefCell<Bench>>>>,
}

impl TextPage {
    pub(crate) fn on(here: Here, tool: &'static str) -> TextPage {
        TextPage {
            asked: Some((here, tool)),
            bench: RefCell::default(),
        }
    }

    fn bench(&self) -> Option<Rc<RefCell<Bench>>> {
        self.bench.borrow().clone()
    }

    /// What follows from a callback of the screen. The bench is free by now.
    fn after(view: &Rc<View>, from: Option<ClipId>, bench: &Rc<RefCell<Bench>>) {
        let (chains, saved, pasted) = {
            let mut bench = bench.borrow_mut();
            let (saved, pasted) = (mem::take(&mut bench.saved), mem::take(&mut bench.pasted));
            (bench.chains.clone(), saved, pasted)
        };
        let mut settings = view.settings();
        if settings.text_chain != chains {
            settings.text_chain = chains;
            view.change_settings(settings);
        }
        if let Some(from) = from {
            add_clips(view, from, saved);
        }
        // The last, since it closes the window.
        for text in pasted {
            paste_text(view, text);
        }
    }

    fn read(&self, view: &Rc<View>, id: ClipId) {
        let tool = self.asked.as_ref().map(|(_, tool)| *tool);
        view.ask(
            self,
            move |store| store.formats(id),
            move |view, page: &TextPage, formats| {
                let (Some(bench), Some(window)) = (page.bench(), view.window()) else {
                    return;
                };
                let plain = formats.and_then(Result::ok).and_then(|formats| {
                    let plain = formats.into_iter().find(|f| f.name == "text/plain")?;
                    String::from_utf8(plain.data).ok()
                });
                let screen = window.global::<TextTools>();
                let at = {
                    let mut bench = bench.borrow_mut();
                    bench.code = plain
                        .as_deref()
                        .and_then(|t| t.lines().next())
                        .is_some_and(cues::is_code);
                    bench.text = plain;
                    bench.show_original(&screen);
                    bench.search(&screen, "");
                    tool.and_then(|tool| bench.tools.iter().position(|row| row.id == tool))
                };
                match at {
                    Some(at) => screen.invoke_pick(at as i32),
                    None => bench.borrow_mut().show(&screen),
                }
            },
        );
    }
}

impl Page for TextPage {
    fn head(&self, lang: &Lang) -> Head {
        Head::Search(lang.say("screens.text", &[]))
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, _: &str) {
        let chains = view.settings().text_chain;
        let bench = Rc::new(RefCell::new(Bench::new(None, chains, view.lang())));
        self.bench.replace(Some(bench.clone()));
        let here = match &self.asked {
            Some((here, _)) => here.clone(),
            None => view.marked(),
        };
        let from = here.clips.first().map(|row| row.id);
        let (weak, held) = (Rc::downgrade(view), Rc::downgrade(&bench));
        connect(
            window,
            &bench,
            Rc::new(move || {
                if let (Some(view), Some(bench)) = (weak.upgrade(), held.upgrade()) {
                    TextPage::after(&view, from, &bench);
                }
            }),
        );
        let weak = Rc::downgrade(view);
        window.global::<TextTools>().on_footer_changed(move || {
            if let Some(view) = weak.upgrade() {
                view.keys_changed();
            }
        });
        match here.clips.first() {
            Some(row) => self.read(view, row.id),
            None => bench.borrow().show_original(&window.global()),
        }
    }

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        self.bench.take();
        let screen = window.global::<TextTools>();
        // All of it can hold secrets.
        screen.set_tools(ModelRc::default());
        screen.set_original(ToolText::default());
        screen.set_result(ToolText::default());
        screen.set_line("".into());
        screen.set_failed_line("".into());
        screen.set_failure("".into());
        screen.set_empty("".into());
        screen.set_typed("".into());
        screen.set_steps(0);
        screen.set_ready(false);
        screen.set_current(-1);
        screen.set_told("".into());
        screen.set_naming(false);
    }

    fn keys(&self, view: &View, window: &MainWindow) -> Vec<KeyHint> {
        let lang = view.lang();
        let screen = window.global::<TextTools>();
        let hint = |key: &str, does: &str| KeyHint {
            id: SharedString::new(),
            key: readable(key).into(),
            action: lang.say(&format!("text-tools.key.{does}"), &[]).into(),
            ..KeyHint::default()
        };
        if screen.get_naming() {
            return vec![hint("Return", "keep")];
        }
        let mut hints = Vec::new();
        if screen.get_can_use() {
            hints.push(hint("Return", "paste"));
            hints.push(hint("Ctrl+S", "new-clip"));
            if screen.get_tool() {
                hints.push(hint("Ctrl+Return", "add-step"));
            }
        }
        let clear = screen.get_typed().is_empty();
        if clear && screen.get_steps() > 0 {
            hints.push(hint("Backspace", "take-back"));
        } else if clear && screen.get_own() {
            hints.push(hint("Delete", "remove"));
        }
        hints
    }

    fn follow(&self, view: &Rc<View>, window: &MainWindow, news: News) {
        let (News::Settings, Some(bench)) = (news, self.bench()) else {
            return;
        };
        let chains = view.settings().text_chain;
        // Its own change is on the screen already.
        let Ok(mut bench) = bench.try_borrow_mut() else {
            return;
        };
        if bench.chains != chains {
            bench.take_chains(&window.global(), chains);
        }
    }
}
