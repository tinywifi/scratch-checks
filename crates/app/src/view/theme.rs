//! The colour file and the words of the tray, which change while the program runs.

use std::rc::Rc;
use std::time::Duration;

use slint::{ComponentHandle, TimerMode};

use super::View;
use crate::notice_queue::Cause;
use crate::themes;

/// How soon a saved colour file is seen.
const LOOK_AGAIN: Duration = Duration::from_millis(500);

impl View {
    /// Tells about a colour file that cannot be used, and takes it back when that is over.
    pub(super) fn theme_fault(&self, fault: Option<String>) {
        match fault {
            Some(fault) => self.tell(Cause::ThemeFile, &fault),
            None => self.end_notice(Cause::ThemeFile),
        }
    }

    pub(super) fn colour_again(self: &Rc<Self>) {
        let window = self.window.borrow().as_ref().map(|w| w.clone_strong());
        if let Some(window) = window {
            let fault = themes::apply(&window, &self.settings(), &self.lang());
            self.theme_fault(fault);
        }
    }

    /// Looks at the colour file while the window is open, and at once when it opens. Without a
    /// file there is no timer.
    pub(super) fn follow_theme(self: &Rc<Self>) {
        if self
            .settings()
            .theme_file
            .is_none_or(|path| path.is_empty())
        {
            self.theme_timer.stop();
            return;
        }
        self.see_theme();
        let view = Rc::downgrade(self);
        self.theme_timer
            .start(TimerMode::Repeated, LOOK_AGAIN, move || {
                if let Some(view) = view.upgrade() {
                    if view.is_open() {
                        view.see_theme();
                    } else {
                        view.theme_timer.stop();
                    }
                }
            });
    }

    fn see_theme(self: &Rc<Self>) {
        let path = self.settings().theme_file.unwrap_or_default();
        let stamp = themes::stamp(&path);
        if self.theme_stamp.replace(stamp) != stamp {
            self.colour_again();
        }
    }

    pub(super) fn name_the_tray(&self) {
        let lang = self.lang();
        let words = ["Open", "Pause recording", "Quit"].map(|word| lang.english(word));
        let words = words.each_ref().map(|word| &**word);
        self.platform.set_tray_words(words);
    }
}
