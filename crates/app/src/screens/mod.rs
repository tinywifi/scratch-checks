//! What `View` needs to know of the screens that take the place of the clips. Each one fills a global
//! of the window and is gone, with everything it knew, once it is left.

pub mod commands;
pub mod compare;
pub mod editor;
pub mod groups;
pub mod keys;
pub mod qr;
pub mod rules;
pub mod scripts;
pub mod settings;
pub mod status;
pub mod sync;
pub mod text;
pub mod transfer;
pub mod unlock;

use crate::help;
use crate::keys::Stroke;
use crate::lang::Lang;
use crate::view::View;
use crate::{KeyHint, MainWindow, Screen};
use std::any::Any;
use std::rc::Rc;

/// What stands at the top of the window.
pub enum Head {
    Title(String),
    /// The field searches on this screen too. This is what it says while it is empty.
    Search(String),
}

/// Something changed that an open screen may show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum News {
    Settings,
    Clips,
    Hotkeys,
    /// Another app came to the front, or ours came back. Also comes right after the window has opened.
    Front,
}

/// One screen while it is open. Its callbacks hold it and the view only weakly.
pub trait Page: Any {
    fn head(&self, lang: &Lang) -> Head;

    /// Fills the whole global of the screen and sets its callbacks. The screen is drawn after it. `at`
    /// is what it opens at, or empty. The change of screens is still going on, so this must not call
    /// `View::go` or `View::choose`. Asking the history is fine.
    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, at: &str);

    /// The window is hidden, and the fields still hold what was typed. Wipe here what must not wait. `leave`
    /// follows.
    fn hide(&self, _: &Rc<View>, _: &MainWindow) {}

    /// Saves what was written, wipes passwords, ends the recorder and empties the models. Fields have
    /// handed over what was typed by now. The window can be hidden. The page is not in its place any more
    /// and another one is on its way: this must not call `View::go` or `View::choose`, and `View::ask` does
    /// nothing in it. A change goes through `View::send`.
    fn leave(&self, view: &Rc<View>, window: &MainWindow);

    /// For the footer, the most important first. Esc comes behind them by itself.
    fn keys(&self, view: &View, window: &MainWindow) -> Vec<KeyHint>;

    /// Esc. `false` when there is nothing to step back from.
    fn escape(&self, _: &MainWindow) -> bool {
        false
    }

    /// Its work goes on after it was left, so it is kept and comes back when the screen opens again.
    /// It calls `View::let_go` when the work is done.
    fn stays(&self) -> bool {
        false
    }

    /// Hoardling ends. Comes for the pages that were kept, and at the end of the session also for the one
    /// that is open, in place of `leave`. What has to be saved goes through `View::send`, and nobody can
    /// be told any more. It can come in the middle of anything else, so borrow with `try_borrow` only.
    fn end(&self, _: &View) {}

    fn typed(&self, _: &Rc<View>, _: &MainWindow, _: &str) {}

    /// A command of the key map. `false` when it has no place here.
    fn run(&self, _: &MainWindow, _id: &str, _held: bool) -> bool {
        false
    }

    /// Every key while this page records one, before anything else gets it. Modifiers come too, and a
    /// hotkey of ours as a press and a release. `false` when it records none.
    fn record(&self, _: &Rc<View>, _: &MainWindow, _: Stroke) -> bool {
        false
    }

    fn follow(&self, _: &Rc<View>, _: &MainWindow, _: News) {}
}

/// The page of something that this version does not offer yet.
pub(crate) fn is_later(screen: Screen) -> bool {
    help::is_later(match screen {
        Screen::Scripts => "scripts",
        Screen::Sync => "sync",
        Screen::Unlock => "encrypted-database",
        _ => return false,
    })
}

/// The clips have none, since they are always there.
pub(crate) fn page(screen: Screen) -> Option<Rc<dyn Page>> {
    Some(match screen {
        Screen::Clips => return None,
        Screen::Commands => Rc::new(commands::Commands::default()),
        Screen::Groups => Rc::new(groups::Groups::default()),
        Screen::Text => Rc::new(text::TextPage::default()),
        Screen::Settings => Rc::new(settings::Settings::default()),
        Screen::Rules => Rc::new(rules::RulesPage::default()),
        Screen::Start | Screen::Look => Rc::new(crate::view::first::Setup::default()),
        Screen::Keys => Rc::new(keys::Keys::default()),
        Screen::Scripts => Rc::new(scripts::Scripts),
        Screen::Editor => Rc::new(editor::NoClip),
        Screen::Compare => Rc::new(compare::ComparePage::default()),
        Screen::Qr => Rc::new(qr::QrPage::default()),
        Screen::Status => Rc::new(status::Status::default()),
        Screen::Sync => Rc::new(sync::Sync),
        Screen::Transfer => Rc::new(transfer::Transfer::default()),
        Screen::Unlock => Rc::new(unlock::Unlock),
    })
}
