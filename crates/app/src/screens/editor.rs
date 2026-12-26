use super::{Head, News, Page};
use crate::cues::is_code;
use crate::direction::is_rtl;
use crate::draft::Draft;
use crate::edit_view::{self, Find, Save};
use crate::external::{self, Session, Status, left_sentence};
use crate::help::entry;
use crate::keymap::readable;
use crate::lang::Lang;
use crate::log;
use crate::notice_queue::Cause;
use crate::settings::Settings;
use crate::view::{Call, Gate, View, sentence};
use crate::worker::{Job, max_clip_bytes, now_ms};
use crate::{Editor, EditorAct, EditorPart, EditorWords, Frame, Help, KeyHint, MainWindow, Screen};
use hoardling_core::{Added, Capture, ClipId, Error, Format, Kind, Origin, Row, Store};
use slint::{ComponentHandle, SharedString, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::mem;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type EditorWindow = MainWindow;

include!("editor_desk.rs");

/// How often the file is looked at that another program has open.
const LOOK: Duration = Duration::from_secs(1);
/// For the log, once nobody can be told any more.
const LOST: &str = "A clip that was being edited could not be saved before Hoardling ended.";
const CTRL: &str = if cfg!(target_os = "macos") {
    "Cmd"
} else {
    "Ctrl"
};

/// What a clip is opened for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Way {
    Text,
    Find,
    /// In the other program at once.
    Outside,
}

/// The screen without a clip, such as when a question that was asked on it goes back to it.
pub struct NoClip;

impl Page for NoClip {
    fn head(&self, lang: &Lang) -> Head {
        Head::Title(lang.say("screens.editor", &[]))
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, _: &str) {
        let (lang, editor) = (view.lang(), window.global::<Editor>());
        editor.set_words(words(&lang, ""));
        // Nothing can be typed then.
        editor.set_outside(lang.say("editor.no-clip", &[]).into());
        let view = Rc::downgrade(view);
        editor.on_finished(move || {
            if let Some(view) = view.upgrade() {
                view.go(Screen::Clips, "");
            }
        });
    }

    fn leave(&self, _: &Rc<View>, window: &MainWindow) {
        wipe(&window.global::<Editor>());
    }

    fn keys(&self, _: &View, _: &MainWindow) -> Vec<KeyHint> {
        Vec::new()
    }
}

/// One clip in the editor. What was typed goes to the history when the page is left, also by hiding the
/// window. The page stays until all of it is there, and as long as another program has the clip.
pub struct EditorPage {
    /// The number of the clip, as far as the window knows.
    clip: Cell<ClipId>,
    known: Arc<Mutex<Known>>,
    edited: Rc<RefCell<Edited>>,
    /// Only for another program. There is no text then.
    picture: Option<Vec<u8>>,
    is_code: bool,
    is_rtl: bool,
    way: Cell<Way>,
    serial: Cell<u64>,
    is_open: Cell<bool>,
    /// The title that the history has, or will have once it has done what it was sent.
    old_title: RefCell<String>,
    /// How much of the history and the clipboard is still to come.
    waits: Cell<u32>,
    /// The number of the last save. The answer to an earlier one says nothing about the text any more.
    save: Cell<u32>,
    /// It failed, and this page is the only one that has the text.
    unsaved: Cell<bool>,
    is_opening: Cell<bool>,
    session: RefCell<Option<Session>>,
    /// The history has not answered yet to what the other program saved.
    takes_over: Cell<bool>,
    looks: Timer,
    /// Why the session ends by itself.
    ended: RefCell<Option<String>>,
}

/// What the history had when the clip was read or saved last. Only the thread of the history looks at it,
/// so every save goes on from the one before, whether or not the window has heard of that.
struct Known {
    id: ClipId,
    format: &'static str,
    content: blake3::Hash,
    title: String,
    source_app: Option<String>,
}

/// What a clip has for the editor.
pub(crate) struct Found {
    row: Row,
    data: Vec<u8>,
    /// Saving a text drops the other formats.
    formatted: bool,
}

/// The number of the clip now and what was saved. `None` if it could not be saved.
type Stored = Option<(ClipId, Option<Vec<u8>>)>;

/// Says in the log that an edit was not saved, if Hoardling is about to end. The job that has it may never
/// be done then.
struct Attempt {
    gate: Arc<Gate>,
    saved: bool,
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if !self.saved && self.gate.ending.load(Ordering::SeqCst) {
            log::note("history", LOST);
        }
    }
}

impl Found {
    /// `None` if the clip is gone or has nothing to edit.
    pub(crate) fn read(store: &Store, clip: ClipId) -> Result<Option<Found>, Error> {
        let Some(row) = store.row(clip)? else {
            return Ok(None);
        };
        let formats = store.formats(clip)?;
        let formatted = formats.len() > 1;
        let name = format_of(row.kind);
        let found = formats.into_iter().find(|format| format.name == name);
        Ok(found.map(|format| Found {
            row,
            data: format.data,
            formatted,
        }))
    }
}

fn format_of(kind: Kind) -> &'static str {
    match kind {
        Kind::Image => "image/png",
        _ => "text/plain",
    }
}

impl EditorPage {
    pub(crate) fn new(found: Found, lang: Arc<Lang>) -> EditorPage {
        let Found {
            row,
            data,
            formatted,
        } = found;
        let title = row.title.unwrap_or_default();
        let known = Known {
            id: row.id,
            format: format_of(row.kind),
            content: blake3::hash(&data),
            title: title.clone(),
            source_app: row.source_app,
        };
        let (text, picture) = match row.kind {
            Kind::Image => (String::new(), Some(data)),
            _ => (into_text(data), None),
        };
        let mut edited = Edited::new(&text, lang);
        edited.formatted = formatted;
        edited.title = title.clone();
        EditorPage {
            clip: Cell::new(row.id),
            known: Arc::new(Mutex::new(known)),
            edited: Rc::new(RefCell::new(edited)),
            picture,
            is_code: is_code(&row.preview),
            is_rtl: is_rtl(&row.preview),
            way: Cell::new(Way::Text),
            serial: Cell::default(),
            is_open: Cell::default(),
            old_title: RefCell::new(title),
            waits: Cell::default(),
            save: Cell::default(),
            unsaved: Cell::default(),
            is_opening: Cell::default(),
            session: RefCell::default(),
            takes_over: Cell::default(),
            looks: Timer::default(),
            ended: RefCell::default(),
        }
    }

    pub(crate) fn is_about(&self, clip: ClipId) -> bool {
        self.clip.get() == clip
    }

    pub(crate) fn is_unsaved(&self) -> bool {
        self.unsaved.get()
    }

    /// Whether it was made from what the history has. Another history can have another clip under the
    /// same number. Only for a page without a save under way, or this waits for the disk.
    pub(crate) fn holds(&self, found: &Found) -> bool {
        let known = self.known.lock().unwrap_or_else(|e| e.into_inner());
        known.content == blake3::hash(&found.data)
    }

    /// Whether the person can change the text now.
    pub(crate) fn is_editable(&self) -> bool {
        let is_outside = self.session.borrow().is_some() || self.is_opening.get();
        self.is_open.get() && self.picture.is_none() && !is_outside
    }

    pub(crate) fn open(self: Rc<Self>, view: &Rc<View>, way: Way) {
        self.way.set(way);
        view.go_with(Screen::Editor, self);
    }

    /// The window while this page is in it.
    fn window(&self, view: &View) -> Option<MainWindow> {
        view.window().filter(|_| self.is_open.get())
    }

    /// Sends what the history does not have yet. Also at the end, so it borrows nothing of the view.
    fn save(&self, view: &View) {
        // What the other program has saved takes the place of the text.
        if self.takes_over.get() || self.picture.is_some() {
            return;
        }
        let Ok(mut edited) = self.edited.try_borrow_mut() else {
            return log::note("history", LOST);
        };
        let text = edited.draft.saved();
        let is_titled = edited.title != *self.old_title.borrow();
        let data = match edit_view::save(&edited.original, &text, edited.formatted, edited.most) {
            Save::Nothing if !self.unsaved.get() && !is_titled => return,
            Save::TooLarge(_) => {
                self.save.set(self.save.get() + 1);
                self.unsaved.set(true);
                return if view.gate().ending.load(Ordering::SeqCst) {
                    log::note("history", LOST);
                } else {
                    self.tell_unsaved(view);
                };
            }
            // The clip keeps the text that it has.
            Save::Empty => None,
            // Also for a new title, in case the clip is gone.
            Save::Nothing => Some(text.into_bytes()),
            Save::Text | Save::LosesFormatting => {
                edited.original.clone_from(&text);
                edited.formatted = false;
                Some(text.into_bytes())
            }
        };
        let title = edited.title.clone();
        drop(edited);
        self.old_title.replace(title.clone());
        self.unsaved.set(false);
        self.save.set(self.save.get() + 1);
        if data.is_some() || is_titled {
            self.send(view, data, title, EditorPage::on_saved);
        }
    }

    fn send(
        &self,
        view: &View,
        data: Option<Vec<u8>>,
        title: String,
        then: fn(&EditorPage, &Rc<View>, u32, Stored),
    ) {
        self.waits.set(self.waits.get() + 1);
        let (serial, save) = (self.serial.get(), self.save.get());
        let answer = move |view: &Rc<View>, stored| {
            if let Some(page) = view.still_open::<EditorPage>(serial) {
                page.waits.set(page.waits.get() - 1);
                then(&page, view, save, stored);
                view.let_go();
            }
        };
        let known = self.known.clone();
        let attempt = Attempt {
            gate: view.gate(),
            saved: false,
        };
        let work = Job::With(Box::new(move |store| {
            // All of it, or the closure would only take a copy of `saved`.
            let mut attempt = attempt;
            let mut known = known.lock().unwrap_or_else(|e| e.into_inner());
            attempt.saved = put(store, &mut known, data.as_deref(), &title).is_ok();
            let stored = attempt.saved.then_some((known.id, data));
            Box::new(move |view| answer(view, stored))
        }));
        view.send(Job::OrElse(
            Box::new(work),
            Box::new(move |view| answer(view, None)),
        ));
    }

    fn on_saved(&self, view: &Rc<View>, save: u32, stored: Stored) {
        let is_last = save == self.save.get();
        match stored {
            Some((clip, _)) => {
                self.clip.set(clip);
                if is_last {
                    view.end_notice(Cause::EditNotSaved);
                }
                view.follow(News::Clips);
            }
            None if is_last => {
                self.unsaved.set(true);
                self.tell_unsaved(view);
            }
            None => {}
        }
    }

    fn tell_unsaved(&self, view: &View) {
        view.tell(
            Cause::EditNotSaved,
            &view.lang().say("editor.not-saved", &[]),
        );
    }

    fn on_wish(&self, view: &Rc<View>, wish: Wish) {
        self.waits.set(self.waits.get() + 1);
        let serial = self.serial.get();
        let answer = move |what: &'static str, came: Result<_, hoardling_sys::Error>| -> Call {
            Box::new(move |view| {
                if let Some(page) = view.still_open::<EditorPage>(serial) {
                    page.waits.set(page.waits.get() - 1);
                    match came {
                        Ok(Some(came)) => page.on_answer(view, came),
                        Ok(None) => {}
                        Err(e) => view.tell(Cause::NotDone, &sentence(&format!("Not {what}: {e}"))),
                    }
                    view.let_go();
                }
            })
        };
        let clipboard = &view.clipboard;
        match wish {
            Wish::Copy(text) => {
                clipboard.copy(text, move |copied| answer("copied", copied.map(|()| None)));
            }
            Wish::Cut(text) => {
                let cut = Answer::Cut(text.clone());
                clipboard.copy(text, move |copied| {
                    answer("copied", copied.map(|()| Some(cut)))
                });
            }
            Wish::Paste => {
                let most = usize::try_from(self.edited.borrow().most).unwrap_or(usize::MAX);
                clipboard.text(most, move |text| {
                    answer("pasted", text.map(|text| text.map(Answer::Paste)))
                });
            }
        }
    }

    fn on_answer(&self, view: &View, came: Answer) {
        if let Some(window) = self.window(view) {
            return answer(&window, &self.edited, came);
        }
        // The page was left before the clipboard was ready.
        let mut edited = self.edited.borrow_mut();
        edited.answers.push(came);
        edited.take();
        drop(edited);
        self.save(view);
    }

    /// Hands the clip as it is now to the other program.
    pub(crate) fn go_outside(&self, view: &View) {
        if self.is_opening.get() || self.session.borrow().is_some() {
            return;
        }
        self.save(view);
        self.is_opening.set(true);
        let serial = self.serial.get();
        // Windows can run anything else here while it starts a program, so nothing may be in use.
        view.later(move |view| {
            if let Some(page) = view.still_open::<EditorPage>(serial) {
                page.start(view);
                page.is_opening.set(false);
                view.let_go();
            }
        });
    }

    fn start(&self, view: &Rc<View>) {
        let settings = view.settings();
        let (kind, bytes) = match &self.picture {
            Some(png) => (Kind::Image, png.clone()),
            None => (Kind::Text, self.edited.borrow().draft.saved().into_bytes()),
        };
        let folder = external::folder(&view.dir);
        let program = self.program(&settings).map(Path::new);
        let most = max_clip_bytes(&settings);
        match external::open(&folder, &bytes, kind, program, most) {
            Ok(session) => {
                self.session.replace(Some(session));
                let (post, serial) = (view.post.clone(), self.serial.get());
                self.looks.start(TimerMode::Repeated, LOOK, move || {
                    post(Box::new(move |view| {
                        if let Some(page) = view.still_open::<EditorPage>(serial) {
                            page.look(view);
                        }
                    }));
                });
                if let Some(window) = self.window(view) {
                    self.say_outside(view, &window.global::<Editor>());
                    view.keys_changed();
                }
            }
            Err(e) => {
                self.go_back(view);
                view.tell(Cause::NotDone, &e.sentence(&view.lang()));
            }
        }
    }

    fn program<'a>(&self, settings: &'a Settings) -> Option<&'a str> {
        let programs = &settings.outside_editor;
        let program = match self.picture {
            Some(_) => &programs.image,
            None => &programs.text,
        };
        program.as_deref()
    }

    fn program_name(&self, view: &View) -> String {
        let settings = view.settings();
        let name = self.program(&settings).map(Path::new);
        match name.and_then(Path::file_stem) {
            Some(name) => name.to_string_lossy().into(),
            None => view.lang().say("editor.other-program", &[]),
        }
    }

    fn say_outside(&self, view: &View, editor: &Editor) {
        let is_outside = self.session.borrow().is_some() || self.picture.is_some();
        let text = is_outside.then(|| {
            let program = self.program_name(view);
            view.lang().say("editor.outside", &[("program", &program)])
        });
        editor.set_outside(text.unwrap_or_default().into());
    }

    /// A picture has nothing to show here once the other program is done with it.
    fn go_back(&self, view: &Rc<View>) {
        if self.picture.is_some() && self.window(view).is_some() {
            view.go(Screen::Clips, "");
        }
    }

    /// Whether the other program has saved something or was closed.
    fn look(&self, view: &Rc<View>) {
        let Some(found) = self.session.borrow_mut().as_mut().map(Session::poll) else {
            return;
        };
        match found {
            Ok(Status::Unchanged) => {}
            Ok(Status::Saved(bytes)) => {
                self.takes_over.set(true);
                let title = self.edited.borrow().title.clone();
                self.send(view, Some(bytes), title, EditorPage::on_taken_over);
            }
            Ok(Status::Finished(files)) => self.finished(view, &files),
            Err(e @ (external::Error::Start(_) | external::Error::GivenUp)) => {
                self.ended.replace(Some(e.sentence(&view.lang())));
            }
            Err(e) => self.note(view, &e.sentence(&view.lang())),
        }
    }

    fn note(&self, view: &View, text: &str) {
        match self.window(view) {
            Some(window) => window.global::<Editor>().set_note(text.into()),
            None => view.tell(Cause::EditedFile, text),
        }
    }

    fn on_taken_over(&self, view: &Rc<View>, _: u32, stored: Stored) {
        self.takes_over.set(false);
        let Some((clip, data)) = stored else {
            let refused = self.session.borrow_mut().as_mut().map(Session::refused);
            if let Some(e) = refused {
                self.note(view, &e.sentence(&view.lang()));
            }
            return;
        };
        self.clip.set(clip);
        if let Some(session) = &mut *self.session.borrow_mut() {
            session.taken_over();
        }
        if self.picture.is_none() {
            let mut edited = self.edited.borrow_mut();
            edited.reload(&into_text(data.unwrap_or_default()));
            edited.formatted = false;
            self.unsaved.set(false);
            if let Some(window) = self.window(view) {
                let editor = window.global::<Editor>();
                edited.tell(&editor);
                editor.set_loads(editor.get_loads() + 1);
            }
        }
        view.follow(News::Clips);
    }

    fn finished(&self, view: &Rc<View>, files: &[std::path::PathBuf]) {
        self.session.take();
        self.looks.stop();
        self.go_back(view);
        if let Some(window) = self.window(view) {
            self.say_outside(view, &window.global::<Editor>());
            view.keys_changed();
        }
        let left = left_sentence(files, &view.lang());
        let said: Vec<String> = self.ended.take().into_iter().chain(left).collect();
        if !said.is_empty() {
            view.tell(Cause::EditedFile, &said.join(" "));
        }
        view.let_go();
    }
}

impl Page for EditorPage {
    fn head(&self, lang: &Lang) -> Head {
        Head::Title(lang.say("screens.editor", &[]))
    }

    fn show(self: Rc<Self>, view: &Rc<View>, window: &MainWindow, _: &str) {
        self.serial.set(view.serial(&*self).unwrap_or_default());
        self.is_open.set(true);
        let (lang, editor) = (view.lang(), window.global::<Editor>());
        editor.set_words(words(&lang, &self.program_name(view)));
        editor.set_code(self.is_code);
        editor.set_rtl(self.is_rtl);
        self.say_outside(view, &editor);
        let mut edited = self.edited.borrow_mut();
        edited.lang = lang;
        edited.most = max_clip_bytes(&view.settings());
        editor.set_title(edited.title.as_str().into());
        edited.tell(&editor);
        drop(edited);
        editor.set_loads(editor.get_loads() + 1);

        let (viewed, page) = (Rc::downgrade(view), Rc::downgrade(&self));
        let with = move |work: &dyn Fn(&EditorPage, &Rc<View>)| {
            if let Some((page, view)) = page.upgrade().zip(viewed.upgrade()) {
                work(&page, &view);
            }
        };
        let page = with.clone();
        editor.on_finished(move || {
            page(&|page, view| {
                if let Some(session) = &mut *page.session.borrow_mut() {
                    session.finish();
                }
                page.look(view);
            });
        });
        editor.on_footer_changed(move || {
            // Also comes while the screen is being built.
            with(&|_, view| view.later(|view| view.keys_changed()));
        });
        let (viewed, page) = (Rc::downgrade(view), Rc::downgrade(&self));
        connect(window, &self.edited, move |wish| {
            if let Some((page, view)) = page.upgrade().zip(viewed.upgrade()) {
                page.on_wish(&view, wish);
            }
        });

        match self.way.replace(Way::Text) {
            Way::Find if self.is_editable() => window.global::<Frame>().set_at("find".into()),
            Way::Outside => self.go_outside(view),
            Way::Text | Way::Find => {}
        }
    }

    fn leave(&self, view: &Rc<View>, window: &MainWindow) {
        self.is_open.set(false);
        self.save(view);
        wipe(&window.global::<Editor>());
    }

    fn keys(&self, view: &View, window: &MainWindow) -> Vec<KeyHint> {
        if self.session.borrow().is_some() || self.picture.is_some() {
            return Vec::new();
        }
        let (lang, editor) = (view.lang(), window.global::<Editor>());
        let words = editor.get_words();
        let hint = |key: &str, action: &str, help: Help| KeyHint {
            id: SharedString::new(),
            key: readable(key).into(),
            action: lang.say(&format!("editor.key.{action}"), &[]).into(),
            label: help.label,
            description: help.description,
        };
        if editor.get_searching() {
            return vec![
                hint("Enter", "next", words.next),
                hint("Shift+Enter", "previous", words.previous),
            ];
        }
        let undo = Help {
            label: lang.say("editor.undo", &[]).into(),
            description: lang.say("editor.undo-text", &[]).into(),
            ..Help::default()
        };
        vec![
            hint(&format!("{CTRL}+F"), "find", words.find),
            hint(&format!("{CTRL}+Z"), "undo", undo),
        ]
    }

    fn stays(&self) -> bool {
        self.waits.get() > 0
            || self.unsaved.get()
            || self.is_opening.get()
            || self.session.borrow().is_some()
    }

    fn end(&self, view: &View) {
        self.save(view);
    }
}

/// Puts the text in the place of the one that the clip had. A clip that is gone or has another text by now
/// is left alone, and the text becomes a new one. The same save can come twice.
fn put(
    store: &mut Store,
    known: &mut Known,
    data: Option<&[u8]>,
    title: &str,
) -> Result<(), Error> {
    if let Some(data) = data {
        let formats = store.formats(known.id)?;
        let content = blake3::hash(data);
        let is_new = content != known.content;
        let is_there = |format: &Format| {
            format.name == known.format && blake3::hash(&format.data) == known.content
        };
        if is_new && formats.iter().any(is_there) {
            let id = match known.format {
                "image/png" => store.set_image(known.id, data)?,
                _ => store.set_text(known.id, &String::from_utf8_lossy(data))?,
            };
            // The other clip with this content has not got the title.
            if mem::replace(&mut known.id, id) != id {
                known.title.clear();
            }
        } else if is_new || formats.is_empty() {
            let clip = Capture {
                formats: vec![Format {
                    name: known.format.into(),
                    data: data.into(),
                }],
                source_app: known.source_app.clone(),
                at: now_ms(),
                origin: Origin::default(),
            };
            known.id = match store.add(&clip)? {
                Added::New(id) | Added::Moved(id) | Added::Restored(id) => id,
                Added::TooLarge => return Err(Error::TooLarge),
            };
            known.title.clear();
        }
        known.content = content;
    }
    if title != known.title {
        match store.set_title(known.id, Some(title)) {
            // Neither the clip nor a text for a new one is there.
            Err(Error::Missing) if data.is_none() => {}
            done => done?,
        }
        known.title = title.into();
    }
    Ok(())
}

pub(crate) fn into_text(data: Vec<u8>) -> String {
    String::from_utf8(data).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into())
}

/// Not `outside`: the screen is still there, and the text would take the focus from the next one.
fn wipe(editor: &Editor) {
    editor.set_title("".into());
    editor.set_counts("".into());
    editor.set_note("".into());
    editor.set_status("".into());
    editor.set_wanted("".into());
    editor.set_replacement("".into());
    editor.set_match_case(false);
    editor.set_finding(false);
    editor.set_searching(false);
}

/// Comes once at the start. What an earlier run left of clips in other programs is removed, except for
/// changes that it did not take over.
pub fn sweep(view: &View) {
    let most = max_clip_bytes(&view.settings());
    match external::sweep(&external::folder(&view.dir), most) {
        Ok(files) => {
            if let Some(left) = left_sentence(&files, &view.lang()) {
                view.tell(Cause::EditedFile, &left);
            }
        }
        Err(e) => log::note("editor", &format!("old files were not removed: {e}")),
    }
}
