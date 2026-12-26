use super::{Head, News, Page};
use crate::commands::{self, Here};
use crate::direction::is_rtl;
use crate::help::{self, Cost};
use crate::hotkeys::printed_in_window;
use crate::lang::Lang;
use crate::notice_queue::Cause;
use crate::palette::{self, Applies, Palette};
use crate::view::View;
use crate::{Hit, KeyHint, MainWindow, PickRow, Screen, cues};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::rc::Rc;

/// The list of all commands, which the search field narrows down.
#[derive(Default)]
pub struct Commands {
    /// What stood in the window when the list was asked for. The command is for that.
    here: Here,
    palette: RefCell<Option<Palette>>,
    typed: RefCell<String>,
    rows: Rc<VecModel<PickRow>>,
    filled: Cell<bool>,
}

impl Commands {
    pub fn on(here: Here) -> Commands {
        Commands {
            here,
            ..Commands::default()
        }
    }

    fn look_again(&self, view: &View) {
        let applies = |id: &str| match id {
            // The list is open, and what it is asked for goes on from there.
            "commands" | "search" => Applies::No,
            _ => commands::find(id).map_or(Applies::No, |c| (c.applies)(view, &self.here)),
        };
        let keys = view.settings().keys;
        let palette = Palette::new(&view.lang(), &keys, printed_in_window, applies);
        self.palette.replace(Some(palette));
    }

    /// Belongs after every change of what is typed and of the palette.
    fn fill(&self, view: &View, window: &MainWindow, typing: bool) {
        let screen = window.global::<crate::Commands>();
        let marked = screen.get_marked_id();
        // Nothing is marked yet when the list opens.
        let first = !self.filled.replace(true);
        let row = {
            let palette = self.palette.borrow();
            let Some(palette) = &*palette else { return };
            let (typed, recent) = (self.typed.borrow(), view.recent());
            let found = palette.list(&typed, &recent);
            let rows = pick_rows(&found, &typed, &recent, &view.lang());
            let row = rows.iter().position(|row| row.id == marked);
            self.rows.set_vec(rows);
            row.filter(|_| !first)
        };
        // Enter must not run another command than the one that was marked, so if that one is gone, none is.
        let best = if first || typing { 0 } else { -1 };
        // Not borrowed any more when the screen says where the mark went.
        screen.invoke_settle(row.map_or(-1, |row| row as i32), best, typing);
    }

    fn chosen(self: &Rc<Self>, view: &Rc<View>, id: &str, _: &str) {
        let Some(entry) = help::entry(id) else { return };
        if entry.control != help::Control::None {
            let page = match entry.id {
                "look" | "theme" | "paper-slips" | "accent" => Screen::Look,
                _ => Screen::Settings,
            };
            return view.go(page, entry.id);
        }
        view.used(entry.id);
        view.go(Screen::Clips, "");
        view.run_on(entry.id, &self.here);
    }
}

impl Page for Commands {
    fn head(&self, lang: &Lang) -> Head {
        Head::Search(lang.say("screens.commands", &[]))
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, _: &str) {
        let screen = window.global::<crate::Commands>();
        screen.set_name(view.lang().say("commands.name", &[]).into());
        screen.set_nothing(view.lang().say("commands.nothing", &[]).into());
        screen.set_rows(self.rows.clone().into());
        when_chosen(view, &self, &screen, Commands::chosen);
        show_keys_when_moved(view, &screen);
        let mut typed = window.get_query();
        if !typed.starts_with('>') {
            typed = ">".into();
            window.invoke_write_query(typed.clone());
        }
        self.typed.replace(typed[1..].into());
        self.look_again(view);
        self.fill(view, window, false);
    }

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        self.rows.clear();
        window
            .global::<crate::Commands>()
            .set_rows(ModelRc::default());
    }

    fn keys(&self, view: &View, window: &MainWindow) -> Vec<KeyHint> {
        let screen = window.global::<crate::Commands>();
        let Some(entry) = help::entry(&screen.get_marked_id()) else {
            return Vec::new();
        };
        let does = if entry.control != help::Control::None {
            "setting"
        } else if palette::asks_more(entry.id) {
            "next"
        } else {
            "run"
        };
        let does = view.lang().say(&format!("commands.key.{does}"), &[]);
        vec![cues::key_hint("paste", &does, &view.settings().keys)]
    }

    fn typed(&self, view: &Rc<View>, window: &MainWindow, text: &str) {
        let Some(typed) = text.strip_prefix('>') else {
            return view.search_clips(text);
        };
        self.typed.replace(typed.into());
        self.fill(view, window, true);
    }

    fn run(&self, window: &MainWindow, id: &str, held: bool) -> bool {
        window
            .global::<crate::Commands>()
            .invoke_run(id.into(), held)
    }

    fn follow(&self, view: &Rc<View>, window: &MainWindow, _: News) {
        self.look_again(view);
        self.fill(view, window, false);
    }
}

/// What was chosen can open the next question, which sets the same callback. Slint ends the app if that
/// happens while the callback runs.
fn when_chosen<P: Page>(
    view: &Rc<View>,
    page: &Rc<P>,
    screen: &crate::Commands,
    chosen: fn(&Rc<P>, &Rc<View>, &str, &str),
) {
    let (view, page) = (Rc::downgrade(view), Rc::downgrade(page));
    screen.on_chosen(move |id| {
        let (Some(view), Some(page)) = (view.upgrade(), page.upgrade()) else {
            return;
        };
        let (Some(serial), Some(window)) = (view.serial(&*page), view.window()) else {
            return;
        };
        let typed = window.get_query();
        view.later(move |view| {
            // A second Enter has no answer of its own once the first one has led away.
            if let Some(page) = view.still_open(serial).filter(|_| !view.is_too_soon()) {
                chosen(&page, view, &id, &typed);
            }
        });
    });
}

fn show_keys_when_moved(view: &Rc<View>, screen: &crate::Commands) {
    let weak = Rc::downgrade(view);
    screen.on_moved(move |_| {
        if let Some(view) = weak.upgrade() {
            view.keys_changed();
        }
    });
}

type Answers = dyn Fn(&str) -> Vec<PickRow>;
type Then = dyn Fn(&Rc<View>, &str, &str) -> Result<(), String>;

/// A question in the place of the command list, see `View::choose`.
pub(crate) struct Choice {
    hint: String,
    rows_for: Box<Answers>,
    then: Box<Then>,
    typed: RefCell<String>,
    rows: Rc<VecModel<PickRow>>,
}

impl Choice {
    pub(crate) fn new(
        hint: &str,
        rows_for: impl Fn(&str) -> Vec<PickRow> + 'static,
        then: impl Fn(&Rc<View>, &str, &str) -> Result<(), String> + 'static,
    ) -> Choice {
        Choice {
            hint: hint.into(),
            rows_for: Box::new(rows_for),
            then: Box::new(then),
            typed: RefCell::default(),
            rows: Rc::default(),
        }
    }

    fn fill(&self, window: &MainWindow) {
        self.rows.set_vec((self.rows_for)(&self.typed.borrow()));
        window
            .global::<crate::Commands>()
            .invoke_settle(-1, 0, true);
    }

    fn chosen(self: &Rc<Self>, view: &Rc<View>, id: &str, typed: &str) {
        // Only what this answer tells is still there after it, and not why an earlier one was refused.
        view.end_notice(Cause::CommandRefused);
        match (self.then)(view, id, typed) {
            Ok(()) => view.done_with(self),
            Err(why) => view.tell(Cause::CommandRefused, &why),
        }
    }
}

impl Page for Choice {
    fn head(&self, _: &Lang) -> Head {
        Head::Search(self.hint.clone())
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, _: &str) {
        let screen = window.global::<crate::Commands>();
        screen.set_name(self.hint.as_str().into());
        screen.set_nothing(view.lang().say("screens.nothing-fits", &[]).into());
        screen.set_rows(self.rows.clone().into());
        when_chosen(view, &self, &screen, Choice::chosen);
        show_keys_when_moved(view, &screen);
        window.invoke_write_query("".into());
        self.fill(window);
    }

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        self.rows.clear();
        let screen = window.global::<crate::Commands>();
        screen.set_rows(ModelRc::default());
        screen.set_name("".into());
    }

    fn keys(&self, view: &View, _: &MainWindow) -> Vec<KeyHint> {
        if self.rows.row_count() == 0 {
            return Vec::new();
        }
        let choose = view.lang().say("screens.choose", &[]);
        vec![cues::key_hint("paste", &choose, &view.settings().keys)]
    }

    fn typed(&self, _: &Rc<View>, window: &MainWindow, text: &str) {
        self.typed.replace(text.into());
        self.fill(window);
    }

    fn run(&self, window: &MainWindow, id: &str, held: bool) -> bool {
        window
            .global::<crate::Commands>()
            .invoke_run(id.into(), held)
    }
}

/// The rows whose label has every word that was typed, for a choice among many.
pub fn fitting(rows: &[PickRow], typed: &str) -> Vec<PickRow> {
    let words: Vec<String> = typed.split_whitespace().map(str::to_lowercase).collect();
    let fits = |row: &&PickRow| {
        let label = row.label.to_lowercase();
        words.iter().all(|word| label.contains(word))
    };
    rows.iter().filter(fits).cloned().collect()
}

/// A row of a question, with what choosing it does.
pub fn answer(id: &str, label: &str, text: &str) -> PickRow {
    PickRow {
        id: id.into(),
        label: label.into(),
        rtl: is_rtl(label),
        spoken: label.into(),
        text: text.into(),
        ..PickRow::default()
    }
}

/// The letters of the label that were typed, as the screen takes them.
fn hits(label: &str, marks: &[Range<usize>]) -> ModelRc<Hit> {
    let part =
        |from: usize, to: usize| label.chars().skip(from).take(to - from).collect::<String>();
    let hits = marks.iter().map(|mark| Hit {
        upto: part(0, mark.end).into(),
        text: part(mark.start, mark.end).into(),
    });
    ModelRc::new(VecModel::from(hits.collect::<Vec<_>>()))
}

fn pick_row(found: &palette::Hit, heading: String, lang: &Lang) -> PickRow {
    let row = found.row;
    let note = if row.setting {
        lang.say("commands.setting", &[])
    } else {
        row.key.clone()
    };
    let spoken = if note.is_empty() {
        row.label.clone()
    } else {
        format!("{}, {note}", row.label)
    };
    PickRow {
        id: row.entry.id.into(),
        heading: heading.into(),
        label: row.label.as_str().into(),
        rtl: is_rtl(&row.label),
        hits: hits(&row.label, &found.marks),
        note: note.into(),
        spoken: spoken.into(),
        text: row.text.as_str().into(),
        aside: match row.entry.cost {
            Cost::None | Cost::NotMeasured => SharedString::new(),
            Cost::Measured(cost) => cost.into(),
        },
        ..PickRow::default()
    }
}

/// With nothing typed, the commands used last stand on top and the others by area. Otherwise a
/// heading stands above what was found only in a description.
pub fn pick_rows(
    found: &[palette::Hit],
    typed: &str,
    recent: &[&str],
    lang: &Lang,
) -> Vec<PickRow> {
    let nothing_typed = typed.trim().is_empty();
    let is_recent = |hit: &&palette::Hit| recent.contains(&hit.row.entry.id);
    let on_top = found.iter().take(palette::MOST_RECENT);
    let on_top = on_top.take_while(is_recent).count();
    let only_about = found.iter().position(|hit| hit.marks.is_empty());
    let heading = |at: usize| {
        if !nothing_typed {
            let first = only_about == Some(at);
            return first.then(|| lang.say("commands.about", &[]));
        }
        if at < on_top {
            return (at == 0).then(|| lang.say("commands.recent", &[]));
        }
        let area = &found[at].row.area;
        (at == on_top || found[at - 1].row.area != *area).then(|| area.clone())
    };
    let rows = found.iter().enumerate();
    rows.map(|(at, hit)| pick_row(hit, heading(at).unwrap_or_default(), lang))
        .collect()
}
