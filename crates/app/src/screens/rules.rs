use super::{Head, News, Page};
use crate::commands::Here;
use crate::help;
use crate::keymap::readable;
use crate::lang::Lang;
use crate::rules_view::{Compiled, Outcome, RuleTest, compile};
use crate::settings::{AppFormats, CleanReplace, FileRule, Loaded, PatternRule, Settings};
use crate::settings_view;
use crate::view::View;
use crate::{
    Describe, Help, KeyHint, MainWindow, MainWindow as Frame, ReadyRule, RuleField, RuleKind,
    RuleList, RuleRow, RuleSpot, RuleStep, RuleSwitch, Rules,
};
use hoardling_core::{Capture, Source};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

include!("rules_desk.rs");

/// The screen of the rules. It is kept while a rule on it waits, because neither an unfinished one
/// nor an unfinished change is in the settings file.
#[derive(Default)]
pub struct RulesPage {
    desk: RefCell<Option<Rc<RefCell<Desk>>>>,
    /// The rule test was asked for, about these clips. The list is left by the time the screen shows.
    about: RefCell<Option<Here>>,
}

impl RulesPage {
    pub(crate) fn about(&self, here: Here) {
        self.about.replace(Some(here));
    }

    fn desk(&self) -> Option<Rc<RefCell<Desk>>> {
        self.desk.borrow().clone()
    }

    /// The test runs on the thread of the history, since a slow pattern may take its whole limit.
    fn test(view: &Rc<View>, desk: &Rc<RefCell<Desk>>) {
        let (asked, tested, loaded, lang) = {
            let desk = desk.borrow();
            let Some(tested) = desk.clip.clone() else {
                return;
            };
            (desk.tests, tested, desk.loaded.clone(), view.lang())
        };
        let is_mine = |page: &RulesPage| page.desk().is_some_and(|d| Rc::ptr_eq(&d, desk));
        let Some(page) = view.find_page(is_mine) else {
            return;
        };
        view.ask(
            &*page,
            move |_| compile(&loaded, &lang).test(tested.capture, &tested.source, &lang),
            move |view, page: &RulesPage, found| {
                let (Some(desk), Some(window), Some(found)) = (page.desk(), view.window(), found)
                else {
                    return;
                };
                let desk = desk.borrow();
                // A change since then has started another one.
                if desk.tests == asked {
                    desk.show_found(&window.global::<Rules>(), found);
                }
            },
        );
    }

    /// What follows from a callback of the screen: the settings are saved, and with that the
    /// recording goes by the new rules before the next copy is read.
    fn after(view: &Rc<View>, desk: &Rc<RefCell<Desk>>, tested: &Cell<u64>) {
        let (settings, goes_on, tests) = {
            let desk = desk.borrow();
            let settings = desk.loaded.settings.clone();
            (settings, !desk.loaded.pause_recording, desk.tests)
        };
        if settings != view.settings() {
            view.change_settings(settings);
        }
        if goes_on && view.is_without_settings() {
            view.record_anyway();
        }
        if tested.replace(tests) != tests {
            RulesPage::test(view, desk);
        }
    }

    /// The clip that the test is about.
    fn look_at_the_clip(&self, view: &Rc<View>) {
        let Some(row) = self
            .about
            .take()
            .and_then(|here| here.clips.into_iter().next())
        else {
            return;
        };
        let Some(desk) = self.desk() else {
            return;
        };
        desk.borrow_mut().loading = true;
        let (id, source) = (row.id, row.source_app);
        view.ask(
            self,
            move |store| store.formats(id),
            move |view, page: &RulesPage, found| {
                let (Some(desk), Some(window)) = (page.desk(), view.window()) else {
                    return;
                };
                let Some(Ok(formats)) = found else { return };
                let rules = window.global::<Rules>();
                {
                    let mut desk = desk.borrow_mut();
                    desk.loading = false;
                    desk.clip = Some(Tested {
                        capture: Capture {
                            formats,
                            source_app: source.clone(),
                            at: 0,
                            origin: Default::default(),
                        },
                        source: Source {
                            program: source,
                            ..Source::default()
                        },
                    });
                    if rules.get_kind() != TEST as i32 {
                        return;
                    }
                    desk.start_test(&rules);
                }
                RulesPage::test(view, &desk);
            },
        );
    }
}

impl Page for RulesPage {
    fn head(&self, lang: &Lang) -> Head {
        Head::Title(lang.say("screens.rules", &[]))
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, at: &str) {
        let (loaded, lang) = (view.loaded(), view.lang());
        let desk = match self.desk() {
            Some(desk) => {
                let mut kept = desk.borrow_mut();
                kept.lang = lang;
                kept.loaded = loaded.clone();
                kept.take_settings(loaded.settings);
                drop(kept);
                desk
            }
            None => Rc::new(RefCell::new(Desk::new(loaded, lang))),
        };
        {
            let mut desk = desk.borrow_mut();
            desk.slow = true;
            desk.clip = None;
            desk.loading = false;
            desk.kinds = Rc::default();
        }
        self.desk.replace(Some(desk.clone()));
        let rules = window.global::<Rules>();
        let test = at == "test" || self.about.borrow().is_some();
        rules.set_kind(if test { TEST as i32 } else { 0 });
        let tested = Rc::new(Cell::new(desk.borrow().tests));
        let (weak, held) = (Rc::downgrade(view), Rc::downgrade(&desk));
        connect(
            window,
            &desk,
            Rc::new(move || {
                if let (Some(view), Some(desk)) = (weak.upgrade(), held.upgrade()) {
                    RulesPage::after(&view, &desk, &tested);
                }
            }),
        );
        let weak = Rc::downgrade(view);
        rules.on_spot_changed(move || {
            if let Some(view) = weak.upgrade() {
                view.keys_changed();
            }
        });
        window.global::<Describe>().set_in_place(true);
        self.look_at_the_clip(view);
    }

    fn hide(&self, _: &Rc<View>, window: &MainWindow) {
        window.global::<Rules>().invoke_leave();
    }

    fn leave(&self, view: &Rc<View>, window: &MainWindow) {
        self.hide(view, window);
        // Rules can hold passwords.
        let rules = window.global::<Rules>();
        rules.set_kinds(ModelRc::default());
        rules.set_switches(ModelRc::default());
        rules.set_lists(ModelRc::default());
        rules.set_fields(ModelRc::default());
        rules.set_parts(ModelRc::default());
        rules.set_steps(ModelRc::default());
        rules.set_notes(ModelRc::default());
        rules.set_verdict("".into());
        rules.set_tested("".into());
        rules.set_result("".into());
        rules.set_refusal("".into());
        if let Some(desk) = self.desk() {
            let mut desk = desk.borrow_mut();
            desk.clip = None;
            desk.shown.clear();
            desk.lists = Rc::default();
            desk.fields = Rc::default();
            desk.parts = Rc::default();
            desk.switches = Rc::default();
            desk.open = 0;
        }
    }

    fn stays(&self) -> bool {
        let Some(desk) = self.desk() else {
            return false;
        };
        let desk = desk.borrow();
        let waits = |kept: &Kept| kept.waits() || kept.typed.is_some();
        desk.rules.values().flatten().any(waits)
    }

    fn follow(&self, view: &Rc<View>, window: &MainWindow, news: News) {
        let (News::Settings, Some(desk)) = (news, self.desk()) else {
            return;
        };
        let rules = window.global::<Rules>();
        let gone = {
            let mut desk = desk.borrow_mut();
            let settings = view.settings();
            // Its own change is on the screen already, with what can be put back.
            if settings == desk.loaded.settings {
                return;
            }
            let gone = desk.take_settings(settings);
            desk.draw(&rules);
            gone
        };
        if gone {
            rules.set_reopens(rules.get_reopens() + 1);
        }
    }

    fn keys(&self, view: &View, window: &MainWindow) -> Vec<KeyHint> {
        let lang = view.lang();
        let hint = |key: &str, does: &str| KeyHint {
            id: SharedString::new(),
            key: readable(key).into(),
            action: lang.say(&format!("rules-screen.key.{does}"), &[]).into(),
            ..KeyHint::default()
        };
        match window.global::<Rules>().get_spot() {
            RuleSpot::Kind => vec![hint("Return", "open")],
            RuleSpot::Notice => vec![hint("Return", "go-on")],
            RuleSpot::Rule => vec![hint("Return", "change"), hint("Delete", "remove")],
            RuleSpot::Add | RuleSpot::Ready => vec![hint("Return", "add")],
            RuleSpot::Undo => vec![hint("Return", "undo")],
            RuleSpot::Inside => vec![hint("Return", "next")],
            RuleSpot::Draft => vec![hint("Return", "keep")],
            RuleSpot::Part | RuleSpot::Switch => vec![hint("Return", "switch")],
            RuleSpot::Remove => vec![hint("Return", "remove")],
            RuleSpot::Step => vec![hint("Return", "show")],
            RuleSpot::Elsewhere => Vec::new(),
        }
    }
}
