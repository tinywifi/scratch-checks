use super::paste::{self, Target};
use super::{autostart, choose, clipboard, keep, memory, win_v};
use crate::keystroke::Keystroke;
use crate::shell::Shell;
use crate::type_text::{Typed, type_text};
use crate::{Blocked, Chosen, Clipboard, Copied, Error, Event, Fields, Pasted, Platform};
use hoardling_core::{App, Format, Source, Wanted};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

struct Windows {
    shell: Shell,
    on_event: Rc<dyn Fn(Event)>,
    listener: RefCell<Option<clipboard::Listener>>,
}

/// Call on the UI thread once its event loop is running. `on_event` runs in the middle of system
/// calls, so it should only post the event.
pub fn start(on_event: impl Fn(Event) + 'static) -> Result<Box<dyn Platform>, Error> {
    let on_event: Rc<dyn Fn(Event)> = Rc::new(on_event);
    let shell = Shell::new(on_event.clone())?;
    let listener = listen(&on_event)?;
    Ok(Box::new(Windows {
        shell,
        on_event,
        listener: RefCell::new(Some(listener)),
    }))
}

fn listen(on_event: &Rc<dyn Fn(Event)>) -> Result<clipboard::Listener, Error> {
    let on_event = on_event.clone();
    clipboard::Listener::new(Box::new(move || on_event(Event::ClipboardChanged)))
}

impl Platform for Windows {
    fn clipboard(&self) -> Box<dyn Clipboard> {
        Box::new(System)
    }

    fn remember_target(&self) {
        paste::remember_target();
    }

    fn target(&self) -> Option<Target> {
        paste::target()
    }

    // Hiding the window is enough here.
    fn give_way(&self) {}

    fn come_forward(&self) {
        paste::come_forward();
    }

    fn ask_to_paste(&self) {}

    fn take_win_v(&self) -> Result<bool, Error> {
        Ok(win_v::take()? == win_v::Taken::Now)
    }

    fn give_back_win_v(&self) -> Result<(), Error> {
        win_v::give_back()
    }

    fn set_hotkey(&self, id: u32, keys: &str) -> Result<(), Error> {
        self.shell.set_hotkey(id, keys)
    }

    fn clear_hotkey(&self, id: u32) -> Result<(), Error> {
        self.shell.clear_hotkey(id)
    }

    fn register_again(&self) -> Vec<(u32, Error)> {
        self.shell.register_again()
    }

    // A listener that stays could tell of a change during the pause after its end: the message waits
    // until the event loop has a moment.
    // A new one knows only what comes after it.
    fn set_paused(&self, on: bool) -> Result<(), Error> {
        let listener = if on {
            None
        } else {
            Some(listen(&self.on_event)?)
        };
        self.listener.replace(listener);
        // The menu shows it in any case. The icon can stay behind while there is no taskbar.
        let _ = self.shell.set_paused(on);
        Ok(())
    }

    fn set_skipping(&self, text: Option<&str>) -> Result<(), Error> {
        self.shell.set_skipping(text)
    }

    fn set_tray_words(&self, words: [&str; 3]) {
        self.shell.set_words(words);
    }

    fn set_autostart(&self, on: bool) -> Result<(), Error> {
        autostart::set(on)
    }

    fn set_tray_visible(&self, on: bool) -> Result<(), Error> {
        self.shell.set_tray_visible(on)
    }

    fn choose_file(&self, new_name: Option<&str>, then: Chosen) -> Result<(), Error> {
        choose::file(new_name, then)
    }

    fn choose_folder(&self, then: Chosen) -> Result<(), Error> {
        choose::folder(then)
    }

    fn release_memory(&self) {
        memory::release();
    }
}

struct System;

impl Clipboard for System {
    fn read(
        &self,
        want: &dyn Fn(&Source) -> Wanted,
        with: Fields,
    ) -> Result<Option<Copied>, Error> {
        clipboard::read(want, with)
    }

    fn text(&self, most: usize) -> Result<Option<String>, Error> {
        clipboard::text(most)
    }

    fn may_be_unfinished(&self) -> bool {
        clipboard::may_be_unfinished()
    }

    fn delivered(&self) -> Option<(i64, i64)> {
        clipboard::delivered()
    }

    fn same_since(&self) -> i64 {
        clipboard::same_since()
    }

    fn write(&self, formats: &[Format]) -> Result<(), Error> {
        clipboard::write(formats)
    }

    fn write_private(&self, formats: &[Format]) -> Result<(), Error> {
        keep::write_private(formats).map(drop)
    }

    fn number(&self) -> i64 {
        clipboard::change_number()
    }

    fn clear(&self, number: i64) -> Result<bool, Error> {
        clipboard::clear_if_unchanged(number)
    }

    fn holds_own_copy(&self) -> bool {
        clipboard::holds_own_copy()
    }

    fn target(&self) -> Option<Target> {
        paste::target()
    }

    fn app_of(&self, target: &Target) -> Option<App> {
        paste::app_of(target)
    }

    fn bring_forward(&self, target: &Target) -> Result<(), Blocked> {
        paste::bring_forward(target)
    }

    fn paste_if_in_front(&self, target: &Target, keys: &[Keystroke]) -> Result<Pasted, Error> {
        paste::paste_if_in_front(target, keys)
    }

    fn type_text(
        &self,
        target: &Target,
        text: &str,
        delay: Duration,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Typed, Error> {
        type_text(target, text, delay, stop)
    }

    fn wait_for_modifiers_up(&self, limit: Duration) -> bool {
        paste::wait_for_modifiers_up(limit)
    }
}
