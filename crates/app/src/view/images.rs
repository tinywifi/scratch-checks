//! The picture of a clip: the text in it, and a file of it.

use super::{Call, View, sentence};
use crate::commands::Here;
use crate::images::{self, Finished, Outcome, Reading, SaveError};
use crate::notice_queue::Cause;
use crate::recording::Recording;
use crate::screens::News;
use crate::worker::{Job, now_ms};
use hoardling_core::{Added, ClipId, Format, Incoming, Store};
use hoardling_sys::ocr::OcrError;
use hoardling_sys::{Chosen, Error, utc_offset_minutes};
use std::cell::{Cell, RefCell};
use std::fmt::Display;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::{io, mem};

#[derive(Default)]
pub(super) struct Images {
    reading: RefCell<Reading>,
    /// The person is being asked for a file.
    choosing: Cell<bool>,
    pub(super) under_way: UnderWay,
}

impl Images {
    /// `false` when no picture is being read. Borrows nothing for long, since it can be the end of the
    /// session in the middle of anything.
    pub(super) fn cancel_reading(&self) -> bool {
        let reading = self.reading.try_borrow();
        reading.is_ok_and(|reading| reading.cancel())
    }
}

/// Threads that Hoardling does not end without.
#[derive(Clone, Default)]
pub(super) struct UnderWay(Arc<Mutex<Vec<JoinHandle<()>>>>);

impl UnderWay {
    fn start(&self, name: &str, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let thread = thread::Builder::new().name(name.into()).spawn(work)?;
        let mut threads = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        threads.retain(|thread| !thread.is_finished());
        threads.push(thread);
        Ok(())
    }

    pub(super) fn is_empty(&self) -> bool {
        let threads = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        threads.iter().all(JoinHandle::is_finished)
    }

    /// Never on the UI thread, since a drive can be slow.
    pub(super) fn wait(&self) {
        let threads = mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        for thread in threads {
            let _ = thread.join();
        }
    }
}

/// Whether text that was not copied may be saved, or the reason why not.
fn judge_text(view: &View, text: &str) -> Result<(), Option<String>> {
    Recording::new(&view.loaded.borrow(), view.lang()).judge_text(text)
}

impl View {
    /// The system asks for a new file with this name. When this fails, `then` never runs.
    pub(crate) fn choose_file(&self, new_name: &str, then: Chosen) -> Result<(), Error> {
        self.platform.choose_file(Some(new_name), then)
    }

    /// `read` is `reader::read_text`.
    pub fn read_picture(
        &self,
        here: &Here,
        read: impl FnOnce(&[u8], &AtomicBool) -> Result<String, OcrError> + Send + 'static,
    ) {
        let [row] = &here.clips[..] else { return };
        let (clip, history) = (row.id, self.history_number.get());
        self.with_formats(clip, move |view, formats| {
            let started = view.images.reading.borrow_mut().start(clip, formats);
            let job = match started {
                Ok(job) => job,
                Err(refused) => {
                    return view.tell(Cause::CommandRefused, &refused.said(&view.lang()));
                }
            };
            let post = view.post.clone();
            let work = move || {
                let finished = job.run(read);
                post(Box::new(move |view| {
                    view.on_picture_read(finished, history)
                }));
            };
            match view.images.under_way.start("picture text", work) {
                Ok(()) => view.tell_of_reading(),
                Err(e) => view.tell_why("images.not-read", &e),
            }
        });
    }

    fn with_formats(
        &self,
        clip: ClipId,
        then: impl FnOnce(&Rc<View>, Vec<Format>) + Send + 'static,
    ) {
        self.send(Job::Read(Box::new(move |store| {
            let Some(store) = store else {
                return Box::new(|_| {});
            };
            let formats = store.formats(clip);
            Box::new(move |view| match formats {
                Ok(formats) => then(view, formats),
                Err(e) => view.tell_why("images.not-fetched", &e),
            })
        })));
    }

    fn tell_why(&self, key: &str, why: &dyn Display) {
        let (lang, why) = (self.lang(), why.to_string());
        let reason = lang.english(&why);
        self.tell(Cause::NotDone, &lang.say(key, &[("reason", &reason)]));
    }

    fn tell_of_reading(&self) {
        if self.images.reading.borrow().working().is_some() {
            self.tell(Cause::Reading, &self.lang().say("images.reading", &[]));
        }
    }

    /// `false` when no picture is being read.
    pub(super) fn stop_reading(&self) -> bool {
        let stopped = self.images.cancel_reading();
        if stopped {
            self.end_notice(Cause::Reading);
        }
        stopped
    }

    pub(super) fn stop_reading_of(&self, clips: &[ClipId]) {
        let working = self.images.reading.borrow().working();
        if working.is_some_and(|clip| clips.contains(&clip)) {
            self.stop_reading();
        }
    }

    fn on_picture_read(&self, finished: Finished, history: u64) {
        let lang = self.lang();
        self.end_notice(Cause::Reading);
        // The picture can have been on its way when that history was closed, too early to cancel.
        if history != self.history_number.get() {
            return;
        }
        match finished.outcome(now_ms(), &lang) {
            Outcome::Clip { picture, clip } => self.keep_text(picture, clip),
            Outcome::NoText => self.tell(Cause::Done, &lang.say("images.no-text", &[])),
            Outcome::Cancelled => {}
            Outcome::Failed(why) => self.tell(Cause::NotDone, &why),
        }
    }

    fn keep_text(&self, picture: ClipId, clip: Incoming) {
        let not_saved = self.lang().say("images.text-not-saved", &[]);
        if let Err(why) = judge_text(self, clip.capture.text().unwrap_or_default()) {
            return self.tell(Cause::NotDone, &why.unwrap_or(not_saved));
        }
        self.send(Job::With(Box::new(move |store| {
            let added = add_text(store, picture, &clip);
            Box::new(move |view| {
                match added {
                    Ok(Some(Added::New(_) | Added::Moved(_) | Added::Restored(_))) => {
                        view.tell(Cause::Done, &view.lang().say("images.text-saved", &[]));
                    }
                    Ok(Some(Added::TooLarge)) => view.tell(Cause::NotDone, &not_saved),
                    Ok(None) => {}
                    Err(e) => {
                        let not_saved = not_saved.trim_end_matches('.');
                        view.tell(Cause::NotDone, &sentence(&format!("{not_saved}: {e}")));
                    }
                }
                view.follow(News::Clips);
            })
        })));
    }

    /// `choose` asks the person for a new file with this name.
    pub fn save_picture(
        &self,
        here: &Here,
        choose: impl FnOnce(&View, &str, Chosen) -> Result<(), Error> + Send + 'static,
    ) {
        let [row] = &here.clips[..] else { return };
        let name = images::suggested_name(row.used_at, utc_offset_minutes(row.used_at));
        // Before the person is asked, since the clip can be gone when they have answered.
        self.with_formats(row.id, move |view, formats| {
            if view.images.choosing.replace(true) {
                return;
            }
            let post = view.post.clone();
            let then = move |chosen| {
                post(Box::new(move |view: &Rc<View>| {
                    view.on_file_chosen(chosen, formats);
                }));
            };
            if let Err(e) = choose(view, &name, Box::new(then)) {
                view.on_file_chosen(Err(e), Vec::new());
            }
        });
    }

    fn on_file_chosen(&self, chosen: Result<Option<PathBuf>, Error>, formats: Vec<Format>) {
        self.images.choosing.set(false);
        match chosen {
            // The system has asked before it gave the name of a file that is there.
            Ok(Some(path)) => self.write_picture(move || images::save(&path, &formats, true)),
            Ok(None) => {}
            Err(e) => self.tell_why("images.not-chosen", &e),
        }
    }

    /// Hoardling does not end before `save` has.
    pub fn write_picture(&self, save: impl FnOnce() -> Result<(), SaveError> + Send + 'static) {
        let post = self.post.clone();
        let work = move || {
            let saved = save();
            let told: Call = Box::new(move |view| view.on_picture_saved(saved));
            post(told);
        };
        if let Err(e) = self.images.under_way.start("picture", work) {
            self.on_picture_saved(Err(SaveError::Failed(e)));
        }
    }

    fn on_picture_saved(&self, saved: Result<(), SaveError>) {
        let lang = self.lang();
        match saved {
            Ok(()) => self.tell(Cause::Done, &lang.say("images.saved", &[])),
            Err(e) => self.tell(Cause::NotDone, &e.said(&lang)),
        }
    }
}

/// `None` when the picture is gone, since its text must not outlive it.
fn add_text(
    store: &mut Store,
    picture: ClipId,
    clip: &Incoming,
) -> Result<Option<Added>, hoardling_core::Error> {
    if store.row(picture)?.is_none() {
        return Ok(None);
    }
    let added = store.add(&clip.capture)?;
    // A clip that was there already, or was deleted, keeps the title that the person knows.
    if let Added::New(id) = added {
        store.set_title(id, clip.title.as_deref())?;
    }
    Ok(Some(added))
}
