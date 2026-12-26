//! What has to do with the program as a whole: administrator rights, the icon in the tray and newer
//! versions.

use super::{View, sentence};
use crate::instance::elevated;
use crate::lang::Lang;
use crate::log;
use crate::notice_queue::Cause;
use crate::settings::Settings;
use crate::startup::{
    Checked, ELEVATED_UNTIL_QUIT, Elevation, Prompt, Rights, WATCH_NEW, after_prompt,
    ask_with_args, check_for_update, elevation, has_ended, is_portable,
};
use crate::update::{self, Fetch, Update, UpdateError};
use slint::{Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, SystemTime};

/// Not while the computer is still busy with its own start.
const FIRST_LOOK: Duration = Duration::from_secs(60);
/// `check_for_update` knows by itself that it is not due yet.
const LOOK_AGAIN: Duration = Duration::from_secs(60 * 60);

#[derive(Default)]
pub(super) struct System {
    rights: Cell<Rights>,
    /// The person is being asked for them, or the new copy is being watched.
    asking: Cell<bool>,
    look: Timer,
    /// The server may take a while.
    looking: Cell<bool>,
    checked: RefCell<Option<Checked>>,
    newer: RefCell<Option<Update>>,
    downloading: Cell<bool>,
}

impl View {
    /// For the status screen. With `Prompt::Running` this copy ends for the one that has the rights.
    pub fn rights(&self) -> Rights {
        self.system.rights.get()
    }

    /// What `startup::ask_for_rights` came to.
    pub fn on_rights(&self, rights: Rights) {
        self.system.rights.set(rights);
        if let Some(note) = rights.note() {
            self.tell(Cause::Rights, note);
        }
    }

    /// `saved` is whether another copy would find the new settings in the file.
    pub(super) fn follow_system(self: &Rc<Self>, old: &Settings, new: &Settings, saved: bool) {
        if new.tray_icon != old.tray_icon {
            self.show_tray_icon(new.tray_icon);
        }
        if saved && new.elevated_mode != old.elevated_mode {
            self.later(|view| view.follow_elevated_mode());
        }
    }

    pub(super) fn show_tray_icon(&self, on: bool) {
        if let Err(e) = self.platform.set_tray_visible(on) {
            let key = if on {
                "system.icon-not-shown"
            } else {
                "system.icon-not-hidden"
            };
            let (lang, why) = (self.lang(), sentence(&e.to_string()));
            let reason = lang.english(&why);
            self.tell(Cause::NotDone, &lang.say(key, &[("reason", &reason)]));
        }
    }

    fn follow_elevated_mode(self: &Rc<Self>) {
        // The start went by the old setting, so what came of it counts no more.
        self.system.rights.take();
        let wanted = self.loaded.borrow().settings.elevated_mode;
        if !wanted {
            if elevated() {
                self.tell(Cause::Rights, ELEVATED_UNTIL_QUIT);
            }
            return;
        }
        let answer = elevation(true, elevated(), false, self.platform.can_elevate(), false);
        match answer {
            Elevation::Restart => self.restart_elevated(),
            Elevation::NotOffered => self.go_on_without_rights(answer.note()),
            Elevation::GoOn | Elevation::NotAtLogin => {}
        }
    }

    /// The history is open here, so the new copy gets it only after this one has ended.
    fn restart_elevated(self: &Rc<Self>) {
        if self.system.asking.replace(true) {
            return;
        }
        match ask_with_args(&self.dir, |args| self.platform.start_elevated(args)) {
            Err(prompt) => self.on_prompt(prompt),
            Ok(ended) => {
                let view = self.clone();
                Timer::single_shot(WATCH_NEW, move || {
                    let gone = has_ended(&ended);
                    view.on_prompt(if gone { Prompt::Ended } else { Prompt::Running });
                });
            }
        }
    }

    fn on_prompt(self: &Rc<Self>, prompt: Prompt) {
        self.system.asking.set(false);
        let after = after_prompt(prompt, true);
        if after.quit {
            // Hoardling goes on in the new copy, so this is not the end of anything for the person.
            self.system.rights.set(Rights {
                elevation: Some(Elevation::Restart),
                prompt: Some(prompt),
            });
            self.make_way();
        } else {
            self.go_on_without_rights(after.note);
        }
    }

    /// The setting says what is so.
    fn go_on_without_rights(self: &Rc<Self>, note: Option<&str>) {
        let mut settings = self.settings();
        settings.elevated_mode = false;
        self.change_settings(settings);
        if let Some(note) = note {
            self.tell(Cause::Rights, note);
        }
    }

    /// What the last look for a newer version found, for the status screen.
    pub fn checked(&self) -> Option<Checked> {
        self.system.checked.borrow().clone()
    }

    /// For the status screen too. It stays when a later look fails.
    pub fn newer(&self) -> Option<Update> {
        self.system.newer.borrow().clone()
    }

    /// Looks for newer versions from now on, as long as the person wants that. `key` is
    /// `update::build_key`.
    pub fn watch_for_updates(
        self: &Rc<Self>,
        fetch: impl Fetch + Clone + Send + 'static,
        key: &'static str,
    ) {
        let view = Rc::downgrade(self);
        let look = move || {
            if let Some(view) = view.upgrade() {
                view.system.look.set_interval(LOOK_AGAIN);
                view.look_for_updates(fetch.clone(), key);
            }
        };
        self.system
            .look
            .start(TimerMode::Repeated, FIRST_LOOK, look);
    }

    /// On a thread of its own: the window and the history cannot wait for a server.
    fn look_for_updates(&self, fetch: impl Fetch + Send + 'static, key: &'static str) {
        if !self.loaded.borrow().settings.update_check || self.system.looking.replace(true) {
            return;
        }
        let (dir, post) = (self.dir.clone(), self.post.clone());
        let look = move || {
            let now = SystemTime::now();
            let checked = check_for_update(true, &dir, now, &fetch, key, env!("CARGO_PKG_VERSION"));
            post(Box::new(move |view| view.on_checked(checked)));
        };
        let started = thread::Builder::new().name("updates".into()).spawn(look);
        if started.is_err() {
            self.system.looking.set(false);
        }
    }

    /// `None` when no look was due.
    fn on_checked(&self, checked: Option<Checked>) {
        self.system.looking.set(false);
        let Some(checked) = checked else { return };
        let is_new = self.system.checked.borrow().as_ref() != Some(&checked);
        match &checked {
            Checked::UpToDate => drop(self.system.newer.take()),
            Checked::Newer(update) => {
                let known = self.system.newer.replace(Some(update.clone()));
                if known.is_none_or(|known| known.version != update.version) {
                    self.tell(
                        Cause::Update,
                        &newer(&self.lang(), &update.version, is_portable()),
                    );
                }
            }
            Checked::Older if is_new => {
                let say = |part| self.lang().say(part, &[]);
                let (what, todo) = ("status.what.update-older", "status.todo.update-older");
                self.tell(Cause::Update, &format!("{} {}", say(what), say(todo)));
            }
            Checked::Failed(why) if is_new => log::note("updates", why),
            Checked::Older | Checked::Failed(_) => {}
        }
        self.system.checked.replace(Some(checked));
        self.show_status();
    }

    /// Downloads the newer version for the person, who opens it. `false` when there is nothing to do.
    #[cfg(any(windows, target_os = "macos"))]
    pub fn download_update(&self) -> bool {
        let Some(newer) = self.newer() else {
            return false;
        };
        match hoardling_sys::open::downloads() {
            Ok(dir) => self.save_update(update::System, dir),
            Err(e) => {
                self.tell_not_downloaded(&newer, &e.to_string());
                true
            }
        }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn download_update(&self) -> bool {
        false
    }

    /// `dir` is the folder for downloads.
    pub fn save_update(&self, fetch: impl Fetch + Send + 'static, dir: PathBuf) -> bool {
        let Some(newer) = self.newer().filter(|_| !is_portable()) else {
            return false;
        };
        if self.system.downloading.replace(true) {
            return true;
        }
        let post = self.post.clone();
        let save = move || {
            let saved = update::download(&fetch, &newer, &dir).map(|_| ());
            post(Box::new(move |view| view.on_downloaded(&newer, saved)));
        };
        let started = thread::Builder::new().name("download".into()).spawn(save);
        if started.is_err() {
            self.system.downloading.set(false);
        }
        started.is_ok()
    }

    fn on_downloaded(&self, newer: &Update, saved: Result<(), UpdateError>) {
        self.system.downloading.set(false);
        match saved {
            Ok(()) => {
                let values = [("version", &*newer.version), ("file", newer.file())];
                self.tell(Cause::Done, &self.lang().say("system.downloaded", &values));
            }
            Err(e) => self.tell_not_downloaded(newer, &e.to_string()),
        }
    }

    fn tell_not_downloaded(&self, newer: &Update, why: &str) {
        let (lang, why) = (self.lang(), sentence(why));
        let reason = lang.english(&why);
        let values = [("version", &*newer.version), ("reason", &*reason)];
        self.tell(Cause::NotDone, &lang.say("system.not-downloaded", &values));
    }
}

fn newer(lang: &Lang, version: &str, portable: bool) -> String {
    if portable {
        return lang.say("system.newer-portable", &[("version", version)]);
    }
    let screen = lang.say("screens.status", &[]);
    lang.say("system.newer", &[("version", version), ("screen", &screen)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_portable_copy_is_not_sent_to_the_download() {
        for code in ["en", "de"] {
            let lang = Lang::new(code, &[]);
            let portable = newer(&lang, "1.2.3", true);
            assert!(portable.contains("1.2.3"), "{portable}");
            assert!(portable.to_lowercase().contains("zip"), "{portable}");
            let status = lang.say("screens.status", &[]);
            assert!(!portable.contains(&status), "{portable}");
            assert!(newer(&lang, "1.2.3", false).contains(&status));
        }
    }
}
