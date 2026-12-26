use crate::backups::{self, Backups};
use crate::cli::Command;
use crate::clipboard::{self, Aim, Chosen, Done, Order, Requests, is_late};
use crate::commands::paste::{Pastes, copy_and_stay, takes_found};
use crate::commands::{self, Here};
use crate::cues;
use crate::direction::is_rtl;
use crate::groups_view::{self, Groups, Pick};
use crate::hands;
use crate::health::{self, Action, Health, ListenerFault, NotSaved, OpenFolder, Problem};
use crate::help;
use crate::hotkeys::Press;
use crate::instance::{Answer, wait_for_the_end};
use crate::keymap::readable;
use crate::keys::{self, Pressed, Stroke};
use crate::lang::Lang;
use crate::limits;
use crate::listing::{self, Listing, MOST_ROWS, Wanted};
use crate::log;
use crate::notice_queue::{Cause, Notice};
use crate::notice_view::{self, NoticeView};
use crate::palette::{Applies, MOST_RECENT};
use crate::pictures::Pictures;
use crate::preview::{Content, Picture, Preview, Size};
use crate::recording::Recording;
use crate::rows::{Rows, Shows, Style, app_name, pixels, source_name, when};
use crate::screens::commands::Choice;
use crate::screens::groups;
use crate::screens::settings::{Lasting, count as count_limits, refresh as refresh_settings};
use crate::screens::status::{Held, Status, ended_early, recovery};
use crate::screens::{self, Head, News, Page};
use crate::settings::{self, ClickDoes, Loaded, OpenOn, Settings};
use crate::settings_view::{State, Unsaved, keep_old_limits, section_of, sections};
use crate::shape;
use crate::startup::{LoginEntry, check_login_entry, is_portable};
use crate::timers::{Due, SKIP_FOR, Timers};
use crate::worker::{self, ENDED_EARLY, Job, Reply, now_ms};
use crate::{
    Clips, Describe, Frame, KeyHint, MainWindow, PickRow, Place, PreviewData, PreviewFile,
    PreviewKind, Screen, Theme,
};
use hoardling_core::{ClipId, Group, GroupId, Kind, Row, Store};
use hoardling_sys::autostart;
use hoardling_sys::language::ui_languages;
use hoardling_sys::session_end::End;
use hoardling_sys::{
    Blocked, Error, Event, Pasted, Platform, Target, double_click_time, front, notice, session_end,
    utc_offset_minutes, wake,
};
use images::Images;
use slint::language::{ColorScheme, KeyboardModifiers};
use slint::platform::{Key, WindowEvent};
use slint::{
    CloseRequestResponse, Color, ComponentHandle, Image, Model, ModelRc, PhysicalSize,
    PlatformError, SharedString, Timer, TimerMode, VecModel,
};
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime};
use std::{io, mem, thread};
use system::System;

mod images;
mod system;

mod system_keys;
pub(crate) use system_keys::Owner;

/// The hotkeys that open and close the window.
const WINDOW_KEY: u32 = 1;
const WIN_V: u32 = 2;
/// These go on while their key is held.
const MOVES: [&str; 12] = [
    "up",
    "down",
    "page-up",
    "page-down",
    "first",
    "last",
    "extend-up",
    "extend-down",
    "scroll-up",
    "scroll-down",
    "scroll-page-up",
    "scroll-page-down",
];
const CUT_SHORT: &str = "Not everything was searched, so a clip may be missing.";
/// An import or a program that holds the clipboard does not keep Hoardling from ending.
const QUIT_WAIT: Duration = Duration::from_secs(5);
/// The same while a picture is being saved, which takes long on a slow drive. A new copy of Hoardling
/// waits longer than this for the old one.
const PICTURE_WAIT: Duration = Duration::from_secs(30);
/// Windows ends a program that keeps the end of the session waiting for 5 seconds, and `finish`
/// waits up to twice as long as this.
const FINISH_WAIT: Duration = Duration::from_secs(2);

/// Less than the client on the other side waits for its answer.
const OBEY_WAIT: Duration = Duration::from_secs(5);

/// A screen reader hears the number of matches this long after the last rows of a search. Sooner it
/// would break off after every key.
const SAY_MATCHES: Duration = Duration::from_millis(500);

/// At least so long a second Enter or click can still be meant for what stood there before.
const SETTLING: Duration = Duration::from_millis(500);

/// Until then a window that was closed opens again at once. After it the memory counts for more.
const PUT_AWAY: Duration = Duration::from_secs(60);

/// Something to do on the UI thread, in turn with everything else there.
pub type Call = Box<dyn FnOnce(&Rc<View>) + Send>;
type Wish = Box<dyn FnOnce(&Rc<View>)>;

thread_local! {
    static VIEW: RefCell<Option<Rc<View>>> = const { RefCell::new(None) };
}

/// Works from any thread. Does nothing when the app is not running.
pub fn post(call: Call) {
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(view) = VIEW.with_borrow(Clone::clone) {
            call(&view);
        }
    });
}

/// Hands a command from the command line to `post`. Runs on the thread of the channel, which must not
/// panic and answers nobody else in the meantime, so long work belongs to the worker. Does not come
/// back from `quit`, nor from anything else once Hoardling is ending: a start that hears the end of
/// it takes the place itself.
pub fn obey(command: Command, gate: &Gate, post: impl FnOnce(Call)) -> Answer {
    if gate.ending.load(Ordering::SeqCst) {
        wait_for_the_end();
    }
    let quits = command.quits();
    let call: Call = match command {
        Command::Start { hidden: true } => return Ok(Vec::new()),
        Command::Start { hidden: false } | Command::Show => Box::new(|view| view.open()),
        Command::Hide => Box::new(|view| view.close()),
        Command::Pause => {
            return obey_in_turn(post, |view, tell| {
                view.pause(true);
                let _ = tell.send(Ok(Vec::new()));
            });
        }
        Command::Resume => {
            return obey_in_turn(post, |view, tell| {
                view.pause(false);
                // Behind the call that ends the pause.
                (view.post)(Box::new(move |view| {
                    let _ = tell.send(if view.is_paused() {
                        Err("Hoardling still records nothing, and its window says why".into())
                    } else {
                        Ok(Vec::new())
                    });
                }));
            });
        }
        Command::Quit => Box::new(|view| view.quit()),
        Command::QuitForUpdate => Box::new(|view| view.make_way()),
        _ => return Err("this version of Hoardling cannot do that yet".into()),
    };
    post(call);
    if quits {
        wait_for_the_end();
    }
    Ok(Vec::new())
}

/// For what somebody relies on as soon as they hear "ok".
fn obey_in_turn(
    post: impl FnOnce(Call),
    work: impl FnOnce(&Rc<View>, Sender<Answer>) + Send + 'static,
) -> Answer {
    let (tell, told) = mpsc::channel();
    post(Box::new(move |view| work(view, tell)));
    told.recv_timeout(OBEY_WAIT).unwrap_or_else(|_| {
        Err("Hoardling has not done this yet, because it is busy or about to end".into())
    })
}

/// Says why Hoardling cannot run. Closing that window or Esc calls `quit`, and leaving it for another
/// one does nothing, since there is no icon in the tray to come back with.
pub fn give_up(why: &str, quit: impl Fn() + Clone + 'static) -> Option<MainWindow> {
    let Ok(window) = MainWindow::new() else {
        quit();
        return None;
    };
    window.set_loading(true);
    let lang = Lang::new("system", &ui_languages());
    let _ = slint::select_bundled_translation(lang.code());
    window.set_notice(lang.english(&sentence(why)).as_ref().into());
    let on_escape = quit.clone();
    window.on_key(move |text, _, _| {
        let is_escape = text == SharedString::from(Key::Escape);
        if is_escape {
            on_escape();
        }
        is_escape
    });
    let on_close = quit.clone();
    window.window().on_close_requested(move || {
        on_close();
        CloseRequestResponse::HideWindow
    });
    if window.show().is_err() {
        quit();
    }
    Some(window)
}

fn takes_commands(settings: &Settings) -> bool {
    settings.command_line && !help::is_later("command-line")
}

/// What the thread of the command line has to know of the view.
#[derive(Default)]
pub struct Gate {
    /// Whether the command line may do more than open the window.
    pub control_on: AtomicBool,
    /// Hoardling is about to end, whoever asked for it.
    pub(crate) ending: AtomicBool,
}

/// Connects the window, the worker and the system. It belongs to the UI thread, and nothing in
/// it waits: long work goes to one of the other two threads and comes back through a `Call`.
pub struct View {
    first: Cell<bool>,
    pub(crate) platform: Box<dyn Platform>,
    system: System,
    images: Images,
    pub(crate) post: Arc<dyn Fn(Call) + Send + Sync>,
    /// Where the settings are saved.
    pub(crate) dir: PathBuf,
    pub(crate) loaded: RefCell<Loaded>,
    unsaved: Cell<Unsaved>,
    pub(crate) settings_screen: Lasting,
    lang: RefCell<Arc<Lang>>,
    gate: Arc<Gate>,
    jobs: Sender<Job>,
    pub(crate) clipboard: Requests,
    /// Gets something once the history is closed.
    ended: Receiver<()>,
    appearance: RefCell<Option<hoardling_sys::contrast::Watch>>,
    timers: RefCell<Timers>,
    /// The one timer for all of them.
    due: Timer,
    watches: RefCell<Option<(session_end::Watch, wake::Watch)>>,
    front: RefCell<Option<front::Watch>>,
    /// It stays for a while after it was closed.
    window: RefCell<Option<MainWindow>>,
    put_away: Timer,
    theme_timer: Timer,
    theme_stamp: Cell<Option<(SystemTime, u64)>>,
    size: Cell<Option<PhysicalSize>>,
    /// The window is open and another app has the focus.
    behind: Cell<bool>,
    /// The screen in the place of the clips. This decides what is shown, and the window follows it.
    page: RefCell<Option<Open>>,
    /// Pages that were left and still have work.
    kept: RefCell<Vec<Open>>,
    /// Where the window is about to go.
    going: RefCell<Option<Going>>,
    /// The number of the last change of screens.
    turns: Cell<u64>,
    /// What is to happen once a closed window has left its page.
    wishes: RefCell<Vec<Wish>>,
    /// Runs right after a change of screens.
    settling: Timer,
    /// The search in the list of clips while another screen has the field.
    searched: RefCell<String>,
    /// The screens that Esc goes back to before the clips, the next one last, and what each opens at.
    way_back: RefCell<Vec<(Screen, String)>>,
    /// There are no clips to go back to: the history is locked or cannot be opened.
    pub(crate) no_history: Cell<bool>,
    /// The commands used last in the command list, newest first.
    recent: RefCell<Vec<&'static str>>,
    /// The clips in the window.
    rows: RefCell<Option<Rc<Rows>>>,
    pictures: Rc<Pictures>,
    /// Texts get a small picture of their first lines, in the look that draws them.
    slips: Cell<bool>,
    /// The clip that Shift stretches the selection from.
    anchor: Cell<Option<ClipId>>,
    /// The name of the program that gets the next paste.
    receiver: RefCell<Option<String>>,
    /// With the time that its preview tells and the search that is marked in it.
    previewed: Cell<Option<(ClipId, i64, u64)>>,
    /// The ticket of the list that began the search.
    searched_at: Cell<u64>,
    pub(crate) groups: groups::Shown,
    pub(crate) history: commands::history::Memory,
    /// The last list that was asked for. Answers with another number are too late.
    ticket: Cell<u64>,
    search: Cell<Search>,
    /// Which history is open. Another one can have other clips under the same ids.
    pub(crate) history_number: Cell<u64>,
    /// The moves, the paste and the command list since the search began, each with the time of its key.
    /// They are meant for its rows, not for the ones that happen to be there still.
    waiting: RefCell<Vec<(SharedString, Instant)>>,
    /// What would move the rows while a hand is on them, such as a new clip.
    held_back: RefCell<Vec<Call>>,
    /// The key that is on its way through the window.
    pressed: RefCell<Option<Pressed>>,
    /// The person has clicked a row since the search began, so the keys are for the rows they see.
    clicked: Cell<bool>,
    /// The command that the window itself is doing, with the time of its key. The window reports a move
    /// by key like a click, and Enter and the number of a row like a double click.
    in_window: RefCell<Option<(String, Instant)>>,
    pub(crate) pastes: Pastes,
    saying: Timer,
    /// What there is to say, and what of it is in the window.
    notices: NoticeView,
    /// While an answered question leaves its screen.
    answering: Cell<bool>,
    /// What the status screen shows.
    pub health: RefCell<Health>,
    /// The backups that are made without anybody asking.
    pub backups: Backups,
    pub(crate) held: RefCell<Held>,
    system_keys: system_keys::SystemKeys,
    paused: Cell<bool>,
    /// What was said about the rule that cannot be used, if nothing but that rule keeps the recording
    /// from going on.
    broken_rule: RefCell<Option<String>>,
    /// The end of the pause is on its way.
    resuming: Cell<bool>,
    permission: Cell<Permission>,
}

struct Open {
    screen: Screen,
    serial: u64,
    page: Rc<dyn Page>,
}

struct Going {
    to: Screen,
    at: String,
    /// Or a new one.
    page: Option<Rc<dyn Page>>,
}

/// How far the search is that is in the field. Until it is done the window has the rows of an
/// earlier one, and the next rows start at the top.
#[derive(Clone, Copy, Default, PartialEq)]
enum Search {
    #[default]
    UnderWay,
    Failed,
    Done,
}

#[derive(Clone, Copy, PartialEq)]
enum Permission {
    NotNeeded,
    /// Our own sentence is in the window. The system's question follows when that closes, since
    /// it would take the focus away and close it at once.
    AskNext,
    Asked,
}

impl View {
    /// `dir` is where `loaded` comes from. `post` gets the answers of the other threads to the UI
    /// thread.
    pub fn new(
        dir: &Path,
        store: Store,
        mut loaded: Loaded,
        platform: Box<dyn Platform>,
        post: impl Fn(Call) + Clone + Send + Sync + 'static,
    ) -> io::Result<Rc<View>> {
        let lang = language(&loaded.settings);
        let held = limits::check(dir, &mut loaded.settings, &lang);
        limits::keep(dir, &loaded.settings);
        let recording = Arc::new(Recording::new(&loaded, lang.clone()));
        let problem = recording.problem();
        let (answer, later) = (post.clone(), post.clone());
        let (end, ended) = mpsc::channel();
        let images = Images::default();
        let under_way = images.under_way.clone();
        let jobs = worker::spawn(store, &loaded.settings, move |reply| {
            if matches!(reply, Reply::Stopped) {
                // The history is closed by now, so a slow drive holds up nothing but the end.
                under_way.wait();
                let _ = end.send(());
            }
            answer(Box::new(move |view| view.on_reply(reply)));
        })?;
        let done = move |done| post(Box::new(move |view| view.on_clipboard(done)));
        let clipboard = clipboard::spawn(platform.clipboard(), recording, jobs.clone(), done)?;
        let pictures = Rc::new(Pictures::new(jobs.clone()));
        let view = Rc::new(View {
            platform,
            system: System::default(),
            images,
            post: Arc::new(later),
            dir: dir.to_path_buf(),
            gate: Arc::new(Gate {
                control_on: AtomicBool::new(takes_commands(&loaded.settings)),
                ending: AtomicBool::default(),
            }),
            first: Cell::new(false),
            loaded: RefCell::new(loaded),
            unsaved: Cell::default(),
            settings_screen: Lasting::with(held),
            lang: RefCell::new(lang),
            jobs,
            clipboard,
            ended,
            appearance: RefCell::default(),
            timers: RefCell::default(),
            due: Timer::default(),
            watches: RefCell::default(),
            front: RefCell::default(),
            window: RefCell::default(),
            put_away: Timer::default(),
            theme_timer: Timer::default(),
            theme_stamp: Cell::default(),
            size: Cell::default(),
            behind: Cell::default(),
            page: RefCell::default(),
            kept: RefCell::default(),
            going: RefCell::default(),
            turns: Cell::default(),
            wishes: RefCell::default(),
            settling: Timer::default(),
            searched: RefCell::default(),
            way_back: RefCell::default(),
            no_history: Cell::default(),
            recent: RefCell::default(),
            rows: RefCell::default(),
            pictures,
            slips: Cell::default(),
            anchor: Cell::default(),
            receiver: RefCell::default(),
            groups: groups::Shown::default(),
            history: Default::default(),
            previewed: Cell::default(),
            searched_at: Cell::default(),
            ticket: Cell::default(),
            search: Cell::default(),
            history_number: Cell::default(),
            waiting: RefCell::default(),
            held_back: RefCell::default(),
            pressed: RefCell::default(),
            clicked: Cell::default(),
            in_window: RefCell::default(),
            pastes: Pastes::default(),
            saying: Timer::default(),
            notices: NoticeView::default(),
            answering: Cell::default(),
            health: RefCell::default(),
            backups: Backups::default(),
            held: RefCell::default(),
            system_keys: system_keys::SystemKeys::default(),
            paused: Cell::default(),
            broken_rule: RefCell::default(),
            resuming: Cell::default(),
            permission: Cell::new(Permission::NotNeeded),
        });
        view.slips.set(view.loaded.borrow().settings.paper_slips);
        view.start(problem);
        count_limits(&view);
        Ok(view)
    }

    /// From now on `post` finds this view.
    pub fn install(self: &Rc<Self>) {
        VIEW.set(Some(self.clone()));
    }

    /// Lets go of the tray icon and the hotkeys. Comes after the event loop has ended.
    pub fn uninstall() {
        VIEW.take();
    }

    /// With what keeps the recording from starting.
    fn start(&self, rule_problem: Option<String>) {
        let loaded = self.loaded.borrow();
        if let Some(problem) = &loaded.problem {
            let lang = self.lang();
            let problems: Vec<_> = problem.split("; ").map(|one| lang.english(one)).collect();
            let said = format!("About the settings: {}", problems.join("; "));
            self.tell(Cause::SettingsProblem, &sentence(&said));
        }
        if loaded.pause_recording {
            let why = self.lang().say("screens.unread-settings", &[]);
            self.tell(Cause::UnreadSettings, &why);
        }
        if let Some(problem) = &rule_problem {
            self.tell(Cause::BrokenRule, problem);
        }
        if loaded.pause_recording || rule_problem.is_some() {
            self.stop_recording();
        }
        if loaded.pause_recording {
            self.held.borrow_mut().unread = Some(loaded.unread.clone());
        } else {
            self.broken_rule.replace(rule_problem);
        }
        if !loaded.settings.tray_icon {
            self.show_tray_icon(false);
        }
        let collects = !loaded.settings.active_group.is_empty();
        drop(loaded);
        self.tell_recording();
        // It is there before the view, also if it has just been stopped.
        self.heard(health::Event::ListenerStarted);
        self.fill_keys();
        self.look_up_owners();
        // Also says that the group is not there any more.
        if collects {
            groups::check(self);
        }
        let change = self.platform.clipboard().number();
        self.heard(health::Event::Seen { change });
    }

    /// What the start has met before there was a view: how open the data folder was, and
    /// `Opened::recovered_from`. `began` is when it went to the history.
    pub fn on_start(
        self: &Rc<Self>,
        folder: Option<OpenFolder>,
        old: Option<PathBuf>,
        began: SystemTime,
    ) {
        if ended_early(&self.dir) {
            self.held.borrow_mut().ended_early = true;
            let lang = self.lang();
            let part = |key: &str| lang.say(&format!("status.{key}.ended-early"), &[]);
            let said = format!("{} {}", part("choice"), part("choice-todo"));
            self.tell(Cause::Started, &said);
        }
        if let Some(folder) = &folder {
            let lang = self.lang();
            let (said, why) = (folder.sentence(&lang), folder.reason());
            let mut said = format!("{said} {}", folder.todo(&lang, is_portable()));
            if !why.is_empty() {
                let why = lang.say("status.reason", &[("reason", &lang.english(why))]);
                said = format!("{said} {why}");
            }
            self.tell(Cause::OpenFolder, &said);
        }
        self.held.borrow_mut().folder = folder;
        if let Some(old) = old {
            recovery::at_start(self, old, began);
        }
    }

    /// The only way into `health`, so that the status screen shows what comes of it.
    pub(crate) fn heard(&self, event: health::Event) -> Action {
        let action = self.health.borrow_mut().handle(event);
        self.show_status();
        action
    }

    /// Fills the status screen again if it is open, once what runs now is done.
    pub(crate) fn show_status(&self) {
        let page = |view: &View| view.find_page::<Status>(|_| true);
        if page(self).is_some() {
            (self.post)(Box::new(move |view| {
                if let Some(page) = page(view) {
                    page.fill(view);
                }
            }));
        }
    }

    /// Belongs behind everything that can change what is recorded, whether it worked or not.
    fn tell_recording(&self) {
        let state = if self.no_history.get() {
            health::Recording::NoHistory
        } else {
            let held = self.held.borrow();
            let anyway = held.unread.is_some() && !self.loaded.borrow().pause_recording;
            let recording = self.clipboard.recording();
            recording.now(held.paused, held.unread.as_deref(), anyway)
        };
        self.heard(health::Event::Recording(state));
    }

    /// A copy. Whoever changes something in it hands it to `change_settings` right away, or it takes
    /// back what somebody else has changed since.
    pub fn settings(&self) -> Settings {
        self.loaded.borrow().settings.clone()
    }

    /// A copy of the settings with what the app knows of the file that they came from.
    pub(crate) fn loaded(&self) -> Loaded {
        self.loaded.borrow().clone()
    }

    /// The settings could not be read whole, and nobody has said to go on without them.
    pub(crate) fn is_without_settings(&self) -> bool {
        self.loaded.borrow().pause_recording
    }

    /// What the last change left unsaved, for the notice on the settings screen.
    pub fn unsaved(&self) -> Unsaved {
        self.unsaved.get()
    }

    pub fn lang(&self) -> Arc<Lang> {
        self.lang.borrow().clone()
    }

    /// The way in for every change that the person makes to the settings. It is saved, and
    /// everything that has read them at the start goes by the new ones from now on. `false` when they
    /// could not be saved, which is told here. Then the old limits stay in the place of stricter ones.
    pub fn change_settings(self: &Rc<Self>, settings: Settings) -> bool {
        !self.first.get() && self.save_settings(settings)
    }

    fn save_settings(self: &Rc<Self>, mut settings: Settings) -> bool {
        let mut unsaved = Unsaved::default();
        let (old, saved) = {
            let mut loaded = self.loaded.borrow_mut();
            let old = mem::replace(&mut loaded.settings, settings.clone());
            let saved = if self.first.get() {
                loaded.write(&self.dir)
            } else {
                loaded.save(&self.dir)
            };
            if saved.is_err() {
                unsaved = keep_old_limits(&old, &mut settings);
                loaded.settings = settings.clone();
                unsaved.others = !loaded.is_saved();
            }
            (old, saved)
        };
        if self.first.get() && saved.is_err() {
            self.loaded.borrow_mut().settings = old;
            if let Some(w) = self.window() {
                w.global::<crate::Start>()
                    .set_error(self.lang().say("setup.save", &[]).into());
            }
            return false;
        }
        self.unsaved.set(unsaved);
        limits::keep(&self.dir, &settings);
        if let Err(e) = &saved {
            let said = unsaved.sentence(&self.lang()).unwrap_or_default();
            self.tell(
                Cause::SettingsNotSaved,
                &format!("{said} {}", sentence(&e.to_string())),
            );
        } else {
            self.end_notice(Cause::SettingsNotSaved);
        }
        self.heard(match &saved {
            Ok(damaged_one_is_aside) => {
                if *damaged_one_is_aside {
                    self.held.borrow_mut().unread = None;
                }
                health::Event::SettingsSaved
            }
            Err(e) => health::Event::SettingsNotSaved(e.into()),
        });
        if settings.skip_windows != old.skip_windows || settings.skip_pages != old.skip_pages {
            // The next copy says it anew.
            self.heard(health::Event::RulesNotAllowed(Vec::new()));
        }
        if settings.language != old.language {
            self.lang.replace(language(&settings));
            self.name_the_tray();
        }
        self.gate
            .control_on
            .store(takes_commands(&settings), Ordering::SeqCst);
        self.follow_rules();
        // Setup already owns the exact registration it is committing.
        if !self.first.get() {
            self.follow_keys(&old, &settings);
        }
        self.set_slips(settings.paper_slips);
        if settings.autostart != old.autostart {
            self.switch_login_entry(settings.autostart);
        }
        let mut fault = None;
        if let Some(window) = &*self.window.borrow() {
            let look = window.global::<Theme>().get_look();
            if settings.look != old.look {
                shape::fold(window);
                window.global::<Clips>().invoke_forget();
            }
            fault = Some(dress(window, &settings, &self.lang()));
            if settings.look != old.look {
                shape::change_look(window, look);
            }
        }
        // Before the window asks for anything again, since it decides how much of a clip is shown.
        self.send(Job::Settings(Box::new(settings.clone())));
        if settings.hide_text != old.hide_text {
            if settings.hide_text {
                self.take_text_away();
            }
            self.name_owners_again();
        }
        if let Some(window) = self.window() {
            self.show_keys(&window);
            self.previewed.take();
            self.preview();
            // Another look or language has other rows, and other names for the places.
            let clips = window.global::<Clips>();
            clips.set_places(ModelRc::default());
            // The old look went away with all it showed. The window is still open, for the new one.
            clips.set_away(false);
            if self.page().is_none() {
                self.refresh();
            }
        }
        if settings.clear_clipboard_after.is_none() {
            self.timers.borrow_mut().drop_clearing();
            self.set_timer();
        }
        let follows_backups = settings.scheduled_backup != old.scheduled_backup;
        self.follow_system(&old, &settings, saved.is_ok());
        if follows_backups {
            backups::look(self);
        }
        self.follow(News::Settings);
        if let Some(fault) = fault {
            self.theme_fault(fault);
            self.follow_theme();
        }
        saved.is_ok()
    }

    /// A rule that was mended ends the pause that it caused, and no other one.
    fn follow_rules(&self) {
        let recording = Recording::new(&self.loaded.borrow(), self.lang.borrow().clone());
        let problem = recording.problem();
        self.clipboard.set_recording(Arc::new(recording));
        let old = self.broken_rule.take();
        if old.is_some() {
            self.end_notice(Cause::BrokenRule);
        }
        match problem {
            Some(problem) if old.is_some() || !self.paused.get() => {
                self.stop_recording();
                self.tell(Cause::BrokenRule, &problem);
                self.broken_rule.replace(Some(problem));
            }
            None if old.is_some() => self.pause(false),
            _ => {}
        }
        self.tell_recording();
    }

    /// The system may have dropped the hotkeys while the computer slept, and on a Mac the worker and
    /// the timers did not see the time go by.
    pub fn on_woke(self: &Rc<Self>) {
        self.notices.woke();
        self.draw_notice();
        self.send(Job::Purge);
        self.do_what_is_due();
        backups::look(self);
        self.register_keys_again();
        self.look_for_missed(|change| health::Event::Woke { change });
    }

    /// Comes after each change of `timers`. Nothing runs while nothing is due later.
    fn set_timer(&self) {
        let Some(wait) = self.timers.borrow_mut().next(SystemTime::now()) else {
            return self.due.stop();
        };
        let post = self.post.clone();
        self.due.start(TimerMode::SingleShot, wait, move || {
            post(Box::new(|view| view.do_what_is_due()));
        });
    }

    fn do_what_is_due(&self) {
        let due = self.timers.borrow_mut().take(SystemTime::now());
        for what in due {
            match what {
                Due::ClearClipboard(number) => self.clipboard.clear(number),
                Due::SkipEnded => {
                    self.end_skip();
                    self.tell(Cause::Done, &self.lang().say("privacy.skip-ended", &[]));
                }
                Due::Release(_) => {}
            }
        }
        self.set_timer();
    }

    /// Leaves out the next copy, if it comes within a minute from now.
    pub fn skip_next(&self) {
        let now = SystemTime::now();
        let before = self.platform.clipboard().number();
        self.clipboard.skip_next(before, now + SKIP_FOR);
        self.timers.borrow_mut().skip_next(now);
        self.set_timer();
        let lang = self.lang();
        // Without a taskbar there is no icon, and the window says it too.
        let _ = self
            .platform
            .set_skipping(Some(&lang.say("privacy.skip-tray", &[])));
        self.tell(Cause::Skipping, &lang.say("privacy.skip-on", &[]));
    }

    fn end_skip(&self) {
        self.clipboard.stop_skipping();
        self.timers.borrow_mut().drop_skip();
        self.set_timer();
        let _ = self.platform.set_skipping(None);
        self.end_notice(Cause::Skipping);
    }

    fn on_skipped(&self) {
        // The person can have asked again since.
        if !self.clipboard.is_skipping() {
            self.end_skip();
        }
        self.tell(Cause::CopyLeftOut, &self.lang().say("privacy.skipped", &[]));
    }

    /// Something new is on the clipboard, so what was to go before it is gone already.
    fn clear_later(&self, number: i64) {
        let after = self.loaded.borrow().settings.clear_clipboard_after;
        let Some(seconds) = after else { return };
        let after = Duration::from_secs(seconds.into());
        let mut timers = self.timers.borrow_mut();
        timers.clear_clipboard(number, after, SystemTime::now());
        drop(timers);
        self.set_timer();
    }

    /// A clipboard whose number has changed without an event means that nobody listens any more.
    fn look_for_missed(&self, look: fn(i64) -> health::Event) {
        if self.paused.get() {
            return;
        }
        let change = self.platform.clipboard().number();
        if self.heard(look(change)) == Action::RestartListener && !self.listen_again() {
            let missing = self.health.borrow().status().listener.clone();
            if let Some(problem) = missing {
                self.tell(Cause::RecordingNotResumed, &problem.sentence(&self.lang()));
            }
        }
    }

    /// Starts the listener anew and reads what it may have missed. `false` when it does not start. A
    /// pause ends only with `end_pause`.
    pub(crate) fn listen_again(&self) -> bool {
        if self.paused.get() {
            return false;
        }
        let listens = self.platform.set_paused(false).is_ok();
        if listens {
            self.end_notice(Cause::RecordingNotResumed);
        }
        self.heard(if listens {
            self.clipboard.read();
            health::Event::ListenerStarted
        } else {
            health::Event::ListenerFailed(ListenerFault::NotStarted)
        });
        listens
    }

    /// Asks the system whether Hoardling may use other apps, where that takes a permission.
    pub(crate) fn look_at_permission(&self) {
        if let Some(may) = self.platform.may_use_apps() {
            self.heard(health::Event::MayUseApps(may));
        }
    }

    pub(crate) fn ask_for_permission(&self) {
        self.permission.set(Permission::Asked);
        self.platform.ask_to_paste();
    }

    /// Asks the system to tell when the session ends and when the computer wakes up. Belongs to the main thread, and nothing is
    /// told any more once the view is gone.
    pub fn watch_the_session(self: &Rc<Self>) {
        self.name_the_tray();
        let weak = Rc::downgrade(self);
        let changed = move |_| {
            if let Some(view) = weak.upgrade() {
                (view.post)(Box::new(|view| {
                    view.colour_again();
                }));
            }
        };
        self.appearance
            .replace(hoardling_sys::contrast::watch(Box::new(changed)).ok());
        let view = Rc::downgrade(self);
        let finish = move |end| {
            if let Some(view) = view.upgrade() {
                match end {
                    End::ForGood => view.finish(),
                    End::ForAnotherProgram => view.make_way_at_once(),
                }
            }
        };
        let woken = Rc::downgrade(self);
        let woke = move || {
            // It runs in the middle of a system call.
            if let Some(view) = woken.upgrade() {
                (view.post)(Box::new(|view| view.on_woke()));
            }
        };
        let watches = wake::watch(Box::new(woke)).and_then(|wake| {
            let end = session_end::watch(&wake, Box::new(finish))?;
            Ok((end, wake))
        });
        match watches {
            Ok(watches) => drop(self.watches.replace(Some(watches))),
            Err(e) => self.tell(
                Cause::SessionNotWatched,
                &sentence(&format!(
                    "Hoardling cannot tell when the computer sleeps or shuts down, so hotkeys may stop working after sleep, and a copy made right before the end can be lost: {e}"
                )),
            ),
        }
    }

    /// Asks the system to tell which app is in front.
    pub fn watch_the_front(self: &Rc<Self>) {
        let view = Rc::downgrade(self);
        let changed = move |app| {
            if let Some(view) = view.upgrade() {
                (view.post)(Box::new(move |view| view.on_app_in_front(app)));
            }
        };
        match front::watch(Box::new(changed)) {
            Ok(watch) => drop(self.front.replace(Some(watch))),
            Err(e) => self.tell(
                Cause::FrontNotWatched,
                &sentence(&format!(
                    "Hoardling cannot tell which app is in front. After its settings were open, a clip can go into the app that was used before them: {e}"
                )),
            ),
        }
    }

    /// Another app came to the front, or ours came back. A screen stays open meanwhile, and the next clip is
    /// for the app that was used last.
    pub fn on_front(self: &Rc<Self>) {
        if self.is_open() {
            self.remember_target();
            self.follow(News::Front);
        }
    }

    /// The person has decided, so it does not matter what is there.
    pub(crate) fn switch_login_entry(self: &Rc<Self>, on: bool) {
        self.check_login(Ok(if on {
            LoginEntry::Missing
        } else {
            LoginEntry::Current
        }));
    }

    /// Puts the entry for the start at login right, once at each start and after it was switched on. Not
    /// for settings that could not be read.
    pub fn look_at_login_entry(&self) {
        let post = self.post.clone();
        // It can wait for a server that does not answer.
        let asked = thread::Builder::new()
            .name("login entry".into())
            .spawn(move || {
                let found = autostart::current();
                post(Box::new(|view| view.on_login_entry(found)));
            });
        if let Err(e) = asked {
            let why = format!("The start at login could not be checked: {e}.");
            self.tell(Cause::LoginNotChecked, &why);
        }
    }

    /// `found` is what `autostart::current` answers.
    pub fn on_login_entry(self: &Rc<Self>, found: Result<LoginEntry, Error>) {
        // The settings say it beneath the switch.
        if let Some(note) = self.check_login(found)
            && self.shown() != Screen::Settings
        {
            self.tell(Cause::LoginEntry, note);
        }
    }

    /// Gives what can be said of it although nothing failed.
    fn check_login(self: &Rc<Self>, found: Result<LoginEntry, Error>) -> Option<&'static str> {
        let wanted = self.loaded.borrow().settings.autostart;
        let checked = check_login_entry(wanted, found, |on| self.platform.set_autostart(on));
        if let Some((what, why)) = &checked.failed {
            self.tell(Cause::LoginEntry, &format!("{what} {}", sentence(why)));
        } else {
            self.end_notice(Cause::LoginEntry);
        }
        let note = checked.note;
        self.held.borrow_mut().login = Some(checked);
        self.show_status();
        refresh_settings(self);
        note
    }

    fn take_win_v(&self) -> Result<(), Error> {
        let is_ours = self.platform.take_win_v()?;
        self.heard(health::Event::WinVWaits(!is_ours));
        if is_ours {
            return self.platform.set_hotkey(WIN_V, "Win+V");
        }
        self.tell(Cause::WinV, &self.lang().say("note.win-v-waits", &[]));
        Ok(())
    }

    pub fn on_event(self: &Rc<Self>, event: Event) {
        match event {
            Event::ClipboardChanged if self.paused.get() => {}
            Event::ClipboardChanged => self.clipboard.read(),
            Event::Hotkey(WINDOW_KEY | WIN_V) if self.first.get() => {}
            Event::Hotkey(id) if self.record_hotkey(id) => {}
            Event::Hotkey(WINDOW_KEY | WIN_V) if self.is_open() && !self.behind.get() => {
                self.close();
            }
            // The icon has a mark then, and this screen says why.
            Event::TrayOpen if self.is_kept_from_recording() => {
                if self.is_open() {
                    // Another app can be in front of it.
                    self.open();
                }
                self.go(Screen::Status, "");
            }
            Event::Hotkey(WINDOW_KEY | WIN_V) | Event::TrayOpen => self.open(),
            Event::Hotkey(id) => self.on_hotkey(id),
            Event::TrayPause => self.switch_pause(),
            Event::TrayQuit => self.quit(),
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.get()
    }

    /// Something is wrong, and not because the person has paused it. A locked history has a screen of
    /// its own.
    fn is_kept_from_recording(&self) -> bool {
        let health = self.health.borrow();
        let waits = health.status().waits() && !health.status().paused;
        (waits || self.is_history_gone()) && !self.no_history.get()
    }

    pub fn gate(&self) -> Arc<Gate> {
        self.gate.clone()
    }

    pub fn is_open(&self) -> bool {
        self.window().is_some()
    }

    /// The window, if it is open.
    pub fn window(&self) -> Option<MainWindow> {
        let window = self.window.borrow();
        let open = window.as_ref().filter(|w| w.window().is_visible());
        open.map(MainWindow::clone_strong)
    }

    /// The window has got the focus or lost it.
    pub fn on_focus(&self, has: bool) {
        self.behind.set(!has);
        if !has {
            // The keys were meant for the app that was in front before.
            self.waiting.take();
        }
    }

    /// For the next paste, and its name for the window.
    fn remember_target(&self) {
        self.platform.remember_target();
        self.receiver.replace(receiver());
    }

    pub fn open(self: &Rc<Self>) {
        if !self.is_open() || self.behind.get() {
            self.remember_target();
        }
        if self.first.get() {
            self.go(Screen::Start, "");
        } else {
            self.once_left(|view| view.show());
        }
    }

    /// Now, or when the page of a window that was closed a moment ago has been left. A field in it hands
    /// over what was typed before that. Not at all if the window is to be closed again meanwhile.
    fn once_left(self: &Rc<Self>, call: impl FnOnce(&Rc<View>) + 'static) {
        let nothing_waits = self.going.borrow().is_none() && self.wishes.borrow().is_empty();
        if self.is_open() || nothing_waits {
            return call(self);
        }
        self.wishes.borrow_mut().push(Box::new(call));
        self.grant();
    }

    /// All wishes together and in their order, since the last one has to win. Slint does not run timers
    /// of the same moment in the order they were started in.
    fn grant(self: &Rc<Self>) {
        if self.going.borrow().is_some() {
            let view = self.clone();
            return Timer::single_shot(Duration::ZERO, move || view.grant());
        }
        for call in self.wishes.take() {
            call(self);
        }
    }

    /// To ask something about clips. If they were chosen without our window, it opens for that.
    pub(crate) fn open_for(
        self: &Rc<Self>,
        mut aim: Aim,
        ask: impl FnOnce(&Rc<View>, Aim) + 'static,
    ) {
        if self.is_in_front() {
            return ask(self, aim);
        }
        self.remember_target();
        self.once_left(move |view| {
            view.show();
            view.clipboard.opened_for(&mut aim);
            ask(view, aim);
        });
    }

    /// A start with the computer opens no window. If nothing is recorded, a few words on the screen say
    /// so, the icon in the tray has its mark, and the window tells the reason once it opens. Without
    /// the icon it opens at once. `show` is `notice::show`, which a Mac allows on no thread but the
    /// main one.
    pub fn start_hidden(self: &Rc<Self>, show: impl FnOnce(&str) -> Result<(), Error>) {
        let has_icon = self.settings().tray_icon;
        let is_told = !self.is_paused()
            || (has_icon && show(&self.lang().say("screens.not-recording", &[])).is_ok());
        if !is_told {
            self.open();
        }
    }

    fn show(self: &Rc<Self>) {
        if !self.is_open() {
            self.settling.stop();
            self.clipboard.opened();
            self.look_after_keys();
            self.look_for_missed(|change| health::Event::Shown { change });
            self.look_at_permission();
            // The search runs while the window is being built.
            self.search.set(Search::UnderWay);
            self.clicked.set(false);
            let open_on_last = self.settings().open_on == OpenOn::Last;
            self.history.opened(open_on_last);
            self.list("");
            if self.window.borrow().is_none() {
                // Without a window there is nothing to say it in.
                let Ok(window) = self.build() else { return };
                self.window.replace(Some(window));
            }
        }
        let window = self.window.borrow().as_ref().map(MainWindow::clone_strong);
        if let Some(window) = window {
            if !window.window().is_visible() {
                window.global::<Clips>().set_away(false);
                window.set_loading(true);
            }
            let _ = window.show();
            self.draw_notice();
            self.follow_theme();
            self.platform.come_forward();
            self.behind.set(false);
        }
    }

    fn build(self: &Rc<Self>) -> Result<MainWindow, PlatformError> {
        let window = MainWindow::new()?;
        let fault = dress(&window, &self.settings(), &self.lang());
        self.theme_fault(fault);
        // Without an answer a preview of code stays empty.
        window.global::<Clips>().on_wrap_code(cues::wrap_code);
        let weak = Rc::downgrade(self);
        window.global::<Clips>().on_answered(move |index| {
            if let Some(view) = weak.upgrade() {
                view.on_answered(index);
            }
        });
        let weak = Rc::downgrade(self);
        window.global::<Clips>().on_reading_changed(move || {
            if let Some(view) = weak.upgrade() {
                view.draw_notice();
            }
        });
        window.global::<Clips>().on_backwards(shape::backwards);
        let weak = window.as_weak();
        window.global::<Clips>().on_name_of_place(move |id| {
            let places = weak.upgrade().map(|w| w.global::<Clips>().get_places());
            let mut places = places.iter().flat_map(|places| places.iter());
            let place = places.find(|place| place.id == id);
            place.map(|place| place.label).unwrap_or_default()
        });
        if let Some(size) = self.size.get() {
            window.window().set_size(size);
        }
        let view = Rc::downgrade(self);
        let with = move |f: &dyn Fn(&Rc<View>)| {
            if let Some(view) = view.upgrade() {
                f(&view);
            }
        };
        let keyed = Rc::downgrade(self);
        window.on_key(move |text, held, repeated| {
            let view = keyed.upgrade();
            view.is_some_and(|view| view.on_key(&text, &held, repeated))
        });
        let view = with.clone();
        window
            .global::<Clips>()
            .on_search(move |_| view(&|view| view.on_search()));
        let view = with.clone();
        window
            .global::<Clips>()
            .on_moved(move |index, held| view(&|view| view.on_moved(index, &held)));
        let view = with.clone();
        window
            .global::<Clips>()
            .on_visit(move |id| view(&|view| view.visit(&id)));
        let view = with.clone();
        window
            .global::<Clips>()
            .on_clicked(move |index| view(&|view| view.on_clicked(index)));
        let view = with.clone();
        window.on_preview_resized(move || view(&|view| view.on_resized()));
        let view = with.clone();
        window
            .global::<Clips>()
            .on_chosen(move |index, plain| view(&|view| view.on_chosen(index, plain)));
        let view = with.clone();
        window
            .global::<Clips>()
            .on_removed(move |index| view(&|view| view.on_removed(index)));
        let view = with.clone();
        window.global::<Clips>().on_command(move |id| {
            view(&|view| match view.page() {
                Some(_) if id == "clear" => view.press_escape(),
                _ => drop(view.run(&id, false)),
            });
        });
        let view = with.clone();
        window
            .global::<Clips>()
            .on_released(move || view(&|view| view.let_rows_move()));
        let view = with.clone();
        window.on_dismissed(move || view(&|view| view.close()));
        keys::listen(self, window.window());
        window.window().on_close_requested(move || {
            with(&|view| view.close());
            CloseRequestResponse::KeepWindowShown
        });
        Ok(window)
    }

    /// Lets go of everything the window showed. If it opens again soon, nobody can tell it from a new
    /// one.
    pub fn close(self: &Rc<Self>) {
        self.wishes.take();
        let Some(window) = self.window() else {
            return;
        };
        self.size.set(Some(shape::fold(&window)));
        let _ = window.hide();
        window.global::<Clips>().invoke_forget();
        self.forget_press();
        if let Some(page) = self.page() {
            page.hide(self, &window);
        }
        // Also makes the list follow the selection again, if the person has scrolled it.
        self.run_in_window(&window, "first", Instant::now());
        window.set_rows(ModelRc::default());
        window.set_preview(PreviewData::default());
        window.set_keys(ModelRc::default());
        window.set_query("".into());
        window.set_status("".into());
        // It names the program that was in front.
        let primary = cues::primary(None, &[], &self.settings(), &self.lang());
        window.global::<Clips>().set_primary(primary);
        forget_places(&window);
        self.groups.close(&window, &self.lang());
        self.saying.stop();
        self.notices.clear_window(&window);
        self.draw_notice();
        let post = self.post.clone();
        self.put_away
            .start(TimerMode::SingleShot, PUT_AWAY, move || {
                post(Box::new(|view| view.put_window_away()));
            });
        self.ticket.set(self.ticket.get() + 1);
        self.rows.take();
        self.pictures.clear();
        self.anchor.take();
        self.previewed.take();
        self.history.forget();
        self.waiting.take();
        // A sentence among it is told when the window opens again.
        if !self.held_back.borrow().is_empty() {
            self.later(|view| view.let_rows_move());
        }
        self.searched.take();
        self.way_back.take();
        window.global::<Describe>().invoke_forget();
        self.going.take();
        if self.page().is_some() {
            // Only later, since a field hands over what was typed once it has lost the focus.
            window.invoke_focus_search();
            self.going.replace(Some(Going::to(Screen::Clips, "")));
            self.later(|view| view.arrive());
        }
        self.later(|view| {
            let window = view.window.borrow().as_ref().map(MainWindow::clone_strong);
            if let Some(window) = window.filter(|_| !view.is_open()) {
                shape::let_go(&window);
            }
        });
        self.platform.give_way();
        if self.permission.get() == Permission::AskNext {
            self.permission.set(Permission::Asked);
            self.platform.ask_to_paste();
        }
    }

    fn put_window_away(self: &Rc<Self>) {
        if self.is_open() {
            return;
        }
        self.arrive();
        self.window.take();
        self.platform.release_memory();
    }

    /// The only way to another screen, `Screen::Clips` included. Opens the window if it is closed. `at`
    /// is what the screen opens at, or empty.
    pub fn go(self: &Rc<Self>, to: Screen, at: &str) {
        self.way_back.take();
        self.set_out(Going::to(to, at));
    }

    /// `go` with a page that was made for this, for example with the clips that it is about.
    pub fn go_with(self: &Rc<Self>, to: Screen, page: Rc<dyn Page>) {
        self.way_back.take();
        self.set_out(Going {
            page: Some(page),
            ..Going::to(to, "")
        });
    }

    /// `go` for a detour: Esc comes back to the screen that is open now, at `back_at`.
    pub fn go_and_back(self: &Rc<Self>, to: Screen, at: &str, back_at: &str) {
        self.come_back_here(back_at);
        self.set_out(Going::to(to, at));
    }

    fn come_back_here(&self, at: &str) {
        let here = self.shown();
        let mut way_back = self.way_back.borrow_mut();
        // Two clicks can ask for the same detour twice, and a window that was closed a moment ago still
        // has its page.
        if self.is_open() && way_back.last().is_none_or(|(last, _)| *last != here) {
            way_back.push((here, at.to_string()));
        }
    }

    /// Asks something: which one, yes or no, or for one line of text. `rows` makes the answers for what
    /// was typed, and `then` gets the id of the one that was chosen and the text. An error is told, and
    /// the question stays. See `screens::commands` for `answer` and `fitting`.
    ///
    /// A screen that asks is left like for any other screen, and it is a new page that comes back, at its
    /// top. So `then` cannot reach the page that asked. It takes along what it needs and sends its work as
    /// a `Job::With`, and the new page hears of the change through `follow`.
    pub fn choose(
        self: &Rc<Self>,
        hint: &str,
        rows: impl Fn(&str) -> Vec<PickRow> + 'static,
        then: impl Fn(&Rc<View>, &str, &str) -> Result<(), String> + 'static,
    ) {
        // The next question goes back to where the first one was asked.
        if !matches!(self.shown(), Screen::Clips | Screen::Commands) {
            self.come_back_here("");
        }
        self.set_out(Going {
            page: Some(Rc::new(Choice::new(hint, rows, then))),
            ..Going::to(Screen::Commands, "")
        });
    }

    fn set_out(self: &Rc<Self>, going: Going) {
        if screens::is_later(going.to) {
            return;
        }
        if !self.is_open() {
            self.remember_target();
            return self.once_left(move |view| {
                view.show();
                view.going.replace(Some(going));
                view.arrive();
            });
        }
        let Some(window) = self.window() else { return };
        let (from, to) = (self.shown(), going.to);
        let in_field = |screen| matches!(screen, Screen::Clips | Screen::Commands);
        if from == to && going.page.is_none() && self.going.borrow().is_none() {
            if in_field(to) {
                window.invoke_focus_search();
            }
            let frame = window.global::<Frame>();
            self.set_place(&frame, to, &going.at);
            return frame.set_asks(frame.get_asks() + 1);
        }
        self.end_passing();
        let on_the_way = self.going.replace(Some(going)).is_some();
        if from == Screen::Clips && !on_the_way {
            let text = window.get_query();
            let is_search = !text.starts_with('>');
            self.searched.replace(if is_search {
                text.into()
            } else {
                String::new()
            });
        }
        window.invoke_focus_search();
        if in_field(from) && in_field(to) {
            return self.arrive();
        }
        // As in `close`.
        self.later(|view| view.arrive());
    }

    /// Once the window has seen what happened so far. Slint runs its timers before that, so a timer
    /// alone would come too early.
    pub(crate) fn later(&self, call: impl FnOnce(&Rc<View>) + Send + 'static) {
        let post = self.post.clone();
        Timer::single_shot(Duration::ZERO, move || post(Box::new(call)));
    }

    /// The second half of a change of screens. Does nothing if none is due.
    fn arrive(self: &Rc<Self>) {
        let window = self.window.borrow().as_ref().map(MainWindow::clone_strong);
        let (Some(going), Some(window)) = (self.going.take(), window) else {
            return;
        };
        let left = self.page.take();
        let was_page = left.is_some();
        match left {
            Some(open) => {
                open.page.leave(self, &window);
                self.kept.borrow_mut().push(open);
                self.let_go();
            }
            None if going.to != Screen::Clips => {
                // A list that is under way is for nobody.
                self.ticket.set(self.ticket.get() + 1);
                self.waiting.take();
                self.saying.stop();
                window.set_status("".into());
            }
            None => {}
        }
        let describe = window.global::<Describe>();
        describe.invoke_forget();
        describe.invoke_turn_page();
        describe.set_in_place(going.to == Screen::Settings);

        self.turns.set(self.turns.get() + 1);
        let frame = window.global::<Frame>();
        self.set_place(&frame, going.to, &going.at);
        let new = |page| Open {
            screen: going.to,
            serial: self.turns.get(),
            page,
        };
        let open = match going.page {
            Some(page) => {
                let kept = self.take_kept(|open| Rc::ptr_eq(&open.page, &page));
                Some(kept.unwrap_or_else(|| new(page)))
            }
            None => {
                let kept = self.take_kept(|open| open.screen == going.to);
                kept.or_else(|| screens::page(going.to).map(new))
            }
        };
        let page = open.as_ref().map(|open| open.page.clone());
        self.page.replace(open);
        let head = page.as_ref().map(|page| page.head(&self.lang()));
        let (title, hint) = match head {
            // `label` sets it for the list.
            None => Default::default(),
            Some(Head::Title(title)) => (title, String::new()),
            Some(Head::Search(hint)) => (String::new(), hint),
        };
        frame.set_title(title.into());
        frame.set_hint(hint.into());
        match page {
            Some(page) => {
                // The command list goes on with what was typed.
                if going.to != Screen::Commands {
                    window.set_query("".into());
                }
                page.show(self, &window, &going.at);
            }
            None => {
                let text = SharedString::from(self.searched.borrow().as_str());
                if window.get_query() != text {
                    window.invoke_write_query(text);
                }
                self.groups.label(&window, &self.lang());
                self.refresh();
            }
        }
        if frame.get_shown() == going.to {
            // Nothing is built anew, so nothing else would take the focus back from the search field.
            frame.set_asks(frame.get_asks() + 1);
        }
        frame.set_asked_by_screen(!self.way_back.borrow().is_empty());
        frame.set_shown(going.to);
        if going.to == Screen::Status {
            self.end_notice(Cause::NewHistory);
        }
        frame.set_turn(format!("{:?} {}", going.to, self.turns.get()).into());
        if self.is_open() {
            self.settling
                .start(TimerMode::SingleShot, settling_time(), || {});
            self.show_keys(&window);
        } else if was_page {
            // Its parts keep their words until they are drawn again, and nobody draws a hidden window.
            self.window.take();
        }
    }

    /// Right after a change of screens, and before it is complete: what comes now was meant for the screen
    /// before.
    pub(crate) fn is_too_soon(&self) -> bool {
        self.settling.running() || self.going.borrow().is_some()
    }

    fn set_place(&self, frame: &Frame, screen: Screen, at: &str) {
        let section = (screen == Screen::Settings && !at.is_empty()).then(|| {
            let sections = sections(&self.settings(), State::default(), &self.lang());
            section_of(&sections, at)
        });
        frame.set_section(section.flatten().unwrap_or_default().into());
        frame.set_at(at.into());
    }

    /// The last one that is meant.
    fn take_kept(&self, is_meant: impl Fn(&Open) -> bool) -> Option<Open> {
        let mut kept = self.kept.borrow_mut();
        let at = kept.iter().rposition(is_meant)?;
        Some(kept.remove(at))
    }

    /// A page that is open or still has work, for `go_with`: the one about a certain clip, for example.
    pub fn find_page<P: Page>(&self, is_meant: impl Fn(&P) -> bool) -> Option<Rc<P>> {
        let (page, kept) = (self.page.borrow(), self.kept.borrow());
        let pages = page.iter().chain(kept.iter().rev());
        let mut pages = pages.filter_map(|open| (open.page.clone() as Rc<dyn Any>).downcast().ok());
        pages.find(|page: &Rc<P>| is_meant(page))
    }

    /// Drops the pages that were left and have no work any more. A page calls it when its work ends.
    pub fn let_go(&self) {
        self.kept.borrow_mut().retain(|open| open.page.stays());
    }

    /// Another history is there now, and what the other pages know is about the one before.
    pub(crate) fn forget_pages(&self, but: &impl Page) {
        let is_it = |open: &Open| std::ptr::addr_eq(Rc::as_ptr(&open.page), but);
        self.kept.borrow_mut().retain(is_it);
        self.way_back.take();
    }

    pub fn shown(&self) -> Screen {
        let page = self.page.borrow();
        page.as_ref().map_or(Screen::Clips, |open| open.screen)
    }

    pub(crate) fn page(&self) -> Option<Rc<dyn Page>> {
        self.page.borrow().as_ref().map(|open| open.page.clone())
    }

    /// Esc on a screen.
    fn back(self: &Rc<Self>) {
        let (Some(window), Some(page)) = (self.window(), self.page()) else {
            return;
        };
        if page.escape(&window) {
            return self.show_keys(&window);
        }
        if self.no_history.get() {
            return self.close();
        }
        self.go_back();
    }

    pub(crate) fn go_back(self: &Rc<Self>) {
        self.set_out(self.one_back());
    }

    fn one_back(&self) -> Going {
        let back = self.way_back.borrow_mut().pop();
        let (screen, at) = back.unwrap_or((Screen::Clips, String::new()));
        Going::to(screen, &at)
    }

    /// The question has its answer. Nothing happens if the answer has led to another screen.
    pub(crate) fn done_with(self: &Rc<Self>, page: &Rc<impl Page>) {
        let same = |open: Rc<dyn Page>| std::ptr::addr_eq(Rc::as_ptr(&open), Rc::as_ptr(page));
        if self.page().is_some_and(same) && self.going.borrow().is_none() {
            // The way back takes away what was said before it, but not what the answer told.
            self.answering.set(true);
            self.go_back();
            self.answering.set(false);
        }
    }

    /// Whether Esc closes the window on every screen, because there are no clips to go back to.
    pub fn set_no_history(&self, on: bool) {
        self.no_history.set(on);
        self.tell_recording();
    }

    /// Whether this screen is open and nobody is on the way to another one.
    pub(crate) fn rests_on(&self, screen: Screen) -> bool {
        self.is_open() && self.shown() == screen && self.going.borrow().is_none()
    }

    /// Tells the open screen what has changed.
    pub fn follow(self: &Rc<Self>, news: News) {
        let page = self.page();
        if page.is_none() && news == News::Clips {
            // Only what is shown or written to can have gone.
            if self.open_group().is_some() || self.groups.footer().is_some() {
                groups::check(self);
            }
            self.refresh();
        }
        if matches!(news, News::Clips | News::Hotkeys) {
            // After the list, which the person waits for.
            self.look_up_owners();
        }
        if let Some((page, window)) = page.zip(self.window()) {
            page.follow(self, &window, news);
            self.show_keys(&window);
        }
    }

    /// Looks something up in the history that only this page wants to know. `then` gets `None` while the
    /// history is not open, which the person has been told by then. The answer is dropped if that page was
    /// left, also when the same screen is open again. A change of the history goes through `send` as a
    /// `Job::With`, because its failure has to be told in any case, in a `Job::OrElse` if the page waits.
    pub fn ask<P: Page, T: Send + 'static>(
        &self,
        page: &P,
        work: impl FnOnce(&Store) -> T + Send + 'static,
        then: impl FnOnce(&Rc<View>, &P, Option<T>) + Send + 'static,
    ) {
        let Some(serial) = self.serial(page) else {
            return;
        };
        self.send(Job::Read(Box::new(move |store| {
            let found = store.map(work);
            Box::new(move |view| {
                if let Some(page) = view.still_open::<P>(serial) {
                    then(view, &page, found);
                }
            })
        })));
    }

    /// `ask` for what is not in the history. Each has a thread of its own, since a drive or a server that
    /// does not answer must not hold up anything else.
    pub(crate) fn ask_outside<P: Page, T: Send + 'static>(
        &self,
        page: &P,
        work: impl FnOnce() -> T + Send + 'static,
        then: impl FnOnce(&Rc<View>, &P, T) + Send + 'static,
    ) {
        let Some(serial) = self.serial(page) else {
            return;
        };
        let post = self.post.clone();
        let started = thread::Builder::new()
            .name("look up".into())
            .spawn(move || {
                let found = work();
                post(Box::new(move |view| {
                    if let Some(page) = view.still_open::<P>(serial) {
                        then(view, &page, found);
                    }
                }));
            });
        if started.is_err() {
            self.tell(Cause::NotDone, &self.lang().say("status.not-done", &[]));
        }
    }

    /// The number of this page for `still_open`. Another one of the same screen can be there too.
    pub fn serial(&self, page: &impl Page) -> Option<u64> {
        let (open, kept) = (self.page.borrow(), self.kept.borrow());
        let mut pages = open.iter().chain(kept.iter());
        let it = pages.find(|open| std::ptr::addr_eq(Rc::as_ptr(&open.page), page))?;
        Some(it.serial)
    }

    /// The page that asked, for an answer from another thread. `None` once it was left.
    pub fn still_open<P: Page>(&self, serial: u64) -> Option<Rc<P>> {
        let (page, kept) = (self.page.borrow(), self.kept.borrow());
        let mut pages = page.iter().chain(kept.iter());
        let open = pages.find(|open| open.serial == serial)?;
        (open.page.clone() as Rc<dyn Any>).downcast().ok()
    }

    /// What the tray menu does.
    pub fn switch_pause(&self) {
        self.pause(!self.paused.get() || self.resuming.get());
    }

    /// What the person wants.
    pub fn pause(&self, on: bool) {
        self.resuming.set(!on);
        if !on {
            // Changes from before or during the pause may still be on their way here. None can
            // come behind this, since the listener is gone.
            return (self.post)(Box::new(|view| view.end_pause()));
        }
        self.broken_rule.take();
        self.held.borrow_mut().paused = true;
        self.stop_recording();
        self.tell_recording();
        self.tell(Cause::Paused, &self.lang().say("notices.paused", &[]));
    }

    /// "Record anyway": the person has decided to go on without the settings that could not be read.
    /// Nothing else ends that pause before the next start.
    pub fn record_anyway(&self) {
        self.resuming.set(true);
        (self.post)(Box::new(|view| {
            let was_unread = mem::take(&mut view.loaded.borrow_mut().pause_recording);
            let is_wanted = view.resuming.get();
            view.end_pause();
            if view.paused.get() && was_unread {
                view.loaded.borrow_mut().pause_recording = true;
                if is_wanted {
                    // The way on is still "Record anyway", and not to end a pause that nobody made.
                    view.held.borrow_mut().paused = false;
                }
                view.tell_recording();
            }
        }));
    }

    fn stop_recording(&self) {
        if self.paused.replace(true) {
            return;
        }
        self.held.borrow_mut().paused_since = Some(now_ms());
        self.clipboard.pause();
        self.keep_clipboard(true);
        if self.clipboard.is_skipping() {
            self.end_skip();
        }
        // It always works: there is only something to stop.
        let _ = self.platform.set_paused(true);
    }

    fn keep_clipboard(&self, on: bool) {
        self.timers.borrow_mut().keep_clipboard(on);
        self.set_timer();
    }

    fn end_pause(&self) {
        if !self.resuming.take() || !self.paused.get() {
            return;
        }
        self.held.borrow_mut().paused = false;
        let again = self.record_again();
        self.tell_recording();
        match again {
            Ok(change) => {
                self.heard(health::Event::Seen { change });
                for cause in [
                    Cause::Paused,
                    Cause::UnreadSettings,
                    Cause::BrokenRule,
                    Cause::RecordingNotResumed,
                ] {
                    self.end_notice(cause);
                }
            }
            Err((cause, why)) => {
                self.tell(cause, &why);
                self.notices.bring(cause);
                self.draw_notice();
                // The menu may have changed its mark by itself.
                let _ = self.platform.set_paused(true);
            }
        }
    }

    /// Gives the number of the last change that belongs to the pause.
    fn record_again(&self) -> Result<i64, (Cause, String)> {
        let loaded = self.loaded.borrow();
        if loaded.pause_recording {
            let why = self.lang().say("screens.unread-settings", &[]);
            return Err((Cause::UnreadSettings, why));
        }
        if self.is_history_gone() {
            let (problem, lang) = (Problem::NotSaved(NotSaved::Other), self.lang());
            let why = format!("{} {}", problem.sentence(&lang), problem.todo(&lang));
            return Err((Cause::NotSaved, why));
        }
        let recording = Recording::new(&loaded, self.lang());
        if let Some(problem) = recording.problem() {
            self.broken_rule.replace(Some(problem.clone()));
            return Err((Cause::BrokenRule, problem));
        }
        // Taken after the start it could be that of a copy whose event is on its way.
        let number = self.platform.clipboard().number();
        if let Err(e) = self.platform.set_paused(false) {
            self.held.borrow_mut().paused = true;
            self.heard(health::Event::ListenerFailed(ListenerFault::NotStarted));
            let why = sentence(&format!("Copies are still not recorded: {e}"));
            return Err((Cause::RecordingNotResumed, why));
        }
        self.clipboard.resume(number, Arc::new(recording));
        self.paused.set(false);
        self.keep_clipboard(false);
        self.heard(health::Event::ListenerStarted);
        Ok(number)
    }

    /// For the person.
    pub fn quit(self: &Rc<Self>) {
        self.send(Job::Quitting);
        self.make_way();
    }

    /// `quit` for another copy of Hoardling, which goes on with the history. Copies that are already on
    /// their way are still saved.
    pub fn make_way(self: &Rc<Self>) {
        self.gate.ending.store(true, Ordering::SeqCst);
        self.stop_reading();
        let wait = if self.images.under_way.is_empty() {
            QUIT_WAIT
        } else {
            PICTURE_WAIT
        };
        self.close();
        if self.going.borrow().is_some() {
            // Behind what the open screen saves when it is left. Two timers for the same moment do not
            // run in their order.
            self.later(|view| {
                view.arrive();
                view.end_pages();
                view.clipboard.stop(false);
            });
        } else {
            self.end_pages();
            self.clipboard.stop(false);
        }
        Timer::single_shot(wait, || {
            log::note("history", ENDED_EARLY);
            let _ = slint::quit_event_loop();
        });
    }

    /// What they have not saved by now goes to the worker before it stops.
    fn end_pages(&self) {
        let (page, kept) = (self.page.try_borrow(), self.kept.try_borrow());
        let page = page.iter().flat_map(|page| page.iter());
        for open in page.chain(kept.iter().flat_map(|kept| kept.iter())) {
            open.page.end(self);
        }
    }

    /// `quit` for the end of the session, when the event loop does not go on and the system waits
    /// for this to return. It can come in the middle of anything else here, so it borrows nothing that
    /// can be in use.
    pub fn finish(&self) {
        self.send(Job::Quitting);
        self.make_way_at_once();
    }

    /// `finish` for an installer that closes the program through the system.
    pub fn make_way_at_once(&self) {
        self.gate.ending.store(true, Ordering::SeqCst);
        self.end_pages();
        self.images.cancel_reading();
        self.clipboard.stop(true);
        let mut ended = self.ended.recv_timeout(FINISH_WAIT);
        if ended.is_err() {
            // The program that the last copy comes from may be slow. The ones before it are safe.
            self.send(Job::Stop);
            ended = self.ended.recv_timeout(FINISH_WAIT);
        }
        if ended == Err(RecvTimeoutError::Timeout) {
            log::note("history", ENDED_EARLY);
        }
        // An installer that wants to replace us waits until we end by ourselves.
        let _ = slint::quit_event_loop();
    }

    /// Says one sentence, now or when the window opens the next time. A second one with the same
    /// cause takes its place.
    pub fn tell(&self, cause: Cause, text: &str) {
        let _ = self.notices.put(notice_view::notice(cause, text));
        // The person has just asked for it.
        if matches!(
            cause,
            Cause::Done | Cause::NotDone | Cause::Reading | Cause::CommandRefused | Cause::Skipping
        ) {
            self.notices.bring(cause);
        }
        self.draw_notice();
    }

    pub(crate) fn bring_notice(&self, cause: Cause) {
        self.notices.bring(cause);
        self.draw_notice();
    }

    /// `tell` for a paste that did not work, which the person has to know now, also without our window.
    pub(crate) fn tell_at_once(&self, text: &str) {
        if !self.is_open() {
            // It is gone after two seconds, so the window says it once more.
            let _ = notice::show(&self.lang().english(text));
        }
        self.tell(Cause::NotPasted, text);
    }

    /// For what is worth a word and is old news when the window opens the next time.
    pub(crate) fn remark(&self, text: &str) {
        if self.is_open() || notice::show(&self.lang().english(text)).is_err() {
            self.tell(Cause::Done, text);
        }
    }

    /// `false` when a question of the same cause still waits. Then do not remember what this one
    /// asks about.
    #[must_use]
    pub fn notify(&self, notice: Notice) -> bool {
        let taken = self.notices.put(notice);
        self.draw_notice();
        taken
    }

    /// For something that is over, solved or not so any more.
    pub fn end_notice(&self, cause: Cause) {
        self.notices.end(cause);
        self.draw_notice();
    }

    /// What was said about a search or a command goes with the next one.
    fn end_passing(&self) {
        if self.answering.get() {
            return;
        }
        for cause in [
            Cause::CommandRefused,
            Cause::SearchFailed,
            Cause::SearchCutShort,
            Cause::NotPasted,
        ] {
            self.notices.end(cause);
        }
        self.draw_notice();
    }

    /// How long until the notice in the window changes by itself.
    pub fn notice_due(&self) -> Option<Duration> {
        self.notices.due()
    }

    fn draw_notice(&self) {
        let window = self.window();
        let frozen = window.as_ref().is_some_and(|window| self.is_held(window));
        let post = self.post.clone();
        let again = move || post(Box::new(|view| view.draw_notice()));
        let loaded = self.loaded.borrow();
        self.notices.draw(
            window.as_ref(),
            frozen,
            &self.lang(),
            &loaded.settings.keys,
            settling_time(),
            again,
        );
    }

    fn on_answered(self: &Rc<Self>, index: i32) {
        let Some((cause, id)) = self.notices.answered(index, self.is_open()) else {
            return;
        };
        // Before what the button does, which can bring a notice of the same cause.
        if id != "more" && matches!(cause, Cause::Question(_) | Cause::Deleted) {
            self.notices.end(cause);
        }
        match id.as_str() {
            "more" => self.notices.step(),
            "status" => self.go(Screen::Status, ""),
            "settings" => self.go(Screen::Settings, ""),
            "cancel" => {}
            "dismiss" => self.notices.end(cause),
            id => drop(self.run_on(id, &self.marked())),
        }
        self.draw_notice();
    }

    /// The digits at the rows, or the button of the mouse on one of them, are for the clips that the
    /// person sees there.
    fn is_held(&self, window: &MainWindow) -> bool {
        self.page().is_none() && window.global::<Clips>().get_held()
    }

    fn hold_back(&self, call: Call) {
        self.held_back.borrow_mut().push(call);
    }

    fn let_rows_move(self: &Rc<Self>) {
        for call in self.held_back.take() {
            call(self);
        }
        self.draw_notice();
    }

    fn on_reply(self: &Rc<Self>, reply: Reply) {
        // The rows of a new search are what the person waits for.
        let moves_rows = matches!(reply, Reply::Rows { .. } | Reply::Heads { .. })
            && self.search.get() == Search::Done;
        if moves_rows && self.window().is_some_and(|window| self.is_held(&window)) {
            return self.hold_back(Box::new(move |view| view.on_reply(reply)));
        }
        match reply {
            Reply::Rows { ticket, listing } => {
                self.on_rows(ticket, listing);
                if let Some(window) = self.window() {
                    shape::follow_history(&window);
                }
            }
            Reply::Heads { ticket, .. } if ticket != self.ticket.get() => {}
            Reply::Heads { from, heads, .. } => {
                if let Some(rows) = self.rows() {
                    rows.add_heads(from, heads);
                }
            }
            Reply::NoRows { ticket, why } => self.on_no_rows(ticket, &why),
            Reply::Preview(id, preview) => self.on_preview(id, preview),
            Reply::Picture(id, picture) => self.on_picture(id, picture),
            Reply::Changed => self.follow(News::Clips),
            Reply::Saved => self.on_saved(),
            Reply::Damaged(damaged) => {
                self.held.borrow_mut().damaged = damaged;
                if !damaged {
                    self.end_notice(Cause::HistoryDamaged);
                }
                self.show_status();
            }
            Reply::Then(call) => call(self),
            Reply::Problem(cause, text) => {
                if cause == Cause::PrivateNotRemoved {
                    self.held.borrow_mut().private_stuck = true;
                }
                self.tell(cause, &sentence(&text));
            }
            Reply::PrivateRemoved => {
                self.held.borrow_mut().private_stuck = false;
                self.end_notice(Cause::PrivateNotRemoved);
            }
            Reply::NotSaved(why, text) => self.not_saved(why, &text),
            // A locked history says so in the window, for as long as it is locked.
            Reply::NoHistory if self.no_history.get() => {}
            Reply::NoHistory => {
                self.on_history_gone();
                let why = "The last copy was not saved: the history is not open.";
                self.tell(Cause::NotSaved, why);
            }
            Reply::Stopped => {
                let _ = slint::quit_event_loop();
            }
        }
    }

    /// The history is closed and stays so until the next start. From then on nothing is read, and the
    /// icon in the tray has the mark of a pause.
    pub(crate) fn on_history_gone(&self) {
        self.held.borrow_mut().closed = true;
        self.heard(health::Event::NotSaved(NotSaved::Other));
        let was_recording = !self.paused.get();
        self.stop_recording();
        if was_recording && !self.is_open() {
            // The window tells the reason once it opens.
            let _ = notice::show(&self.lang().say("screens.not-recording", &[]));
        }
    }

    pub(crate) fn is_history_gone(&self) -> bool {
        let held = self.held.borrow();
        held.closed && !held.recovers
    }

    fn on_saved(self: &Rc<Self>) {
        {
            let mut held = self.held.borrow_mut();
            // Both would have kept it from being saved.
            held.data = None;
            held.closed = false;
            let settings = self.settings();
            let (shows, sounds) = (settings.notice_on_copy, settings.sound_on_copy);
            let now = SystemTime::now();
            // Without the notice the clip is saved all the same.
            let _ = held.notices.copied(&self.lang(), shows, sounds, now).give();
        }
        self.heard(health::Event::Saved);
        self.end_notice(Cause::NotSaved);
        self.end_notice(Cause::HistoryClosed);
        self.follow(News::Clips);
    }

    fn not_saved(&self, why: NotSaved, text: &str) {
        self.heard(health::Event::NotSaved(why));
        self.tell(Cause::NotSaved, &sentence(text));
    }

    fn on_clipboard(self: &Rc<Self>, done: Done) {
        if self.gate.ending.load(Ordering::SeqCst) {
            // The person has quit, so our window does not come back for it.
            return;
        }
        match done {
            Done::Pasted(Pasted::OnlyCopied(why), chosen) => {
                let text = only_copied(&self.lang(), why);
                self.on_blocked(why, &text, chosen);
            }
            Done::Pasted(pasted, _) => {
                self.heard(health::Event::Pasted(pasted));
                self.end_notice(Cause::NotPasted);
            }
            Done::Blocked(why, text, chosen) => self.on_blocked(why, &text, chosen),
            Done::Failed(text, chosen) => self.explain(&text, chosen, false),
            Done::Remark(text) => self.remark(&text),
            Done::Written(written) => {
                let (cause, said) = match written {
                    Ok(()) => (Cause::Done, "status.copied"),
                    Err(_) => (Cause::NotDone, "status.not-done"),
                };
                self.tell(cause, &self.lang().say(said, &[]));
            }
            Done::Then(call) => call(self),
            Done::NotRead(e) => {
                self.heard(health::Event::ListenerFailed(match e {
                    Error::Busy => ListenerFault::ClipboardBusy,
                    _ => ListenerFault::NotRead,
                }));
                self.tell(Cause::CopyNotSaved, &not_read(&e));
            }
            Done::Skipped => self.on_skipped(),
            Done::Filled(number) => self.clear_later(number),
            Done::NotCleared(e) => {
                let why = e.to_string();
                let said = self.lang().say("privacy.not-cleared", &[("why", &why)]);
                self.tell(Cause::NotDone, &said);
            }
            Done::Copied {
                change,
                not_working,
            } => {
                self.heard(health::Event::RulesNotAllowed(not_working));
                self.heard(health::Event::Copied { change });
            }
            Done::NoCopy { change, own, rule } => {
                self.heard(if own {
                    health::Event::Seen { change }
                } else {
                    health::Event::Copied { change }
                });
                if let Some(rule) = rule {
                    self.tell(Cause::CopyLeftOut, &rule);
                }
            }
        }
    }

    fn on_blocked(self: &Rc<Self>, why: Blocked, text: &str, mut chosen: Chosen) {
        self.heard(health::Event::Pasted(Pasted::OnlyCopied(why)));
        if why == Blocked::NeedsPermission {
            // Every paste would fail, and only our window leads to the permission.
            chosen.here = true;
            if self.permission.get() != Permission::Asked {
                self.permission.set(Permission::AskNext);
            }
        }
        self.explain(text, chosen, why == Blocked::NotInFront);
    }

    // A paste that did not work is told at once. The window was hidden for it, so it comes back,
    // except when the person may already be typing somewhere else. The app that was meant can be gone
    // by now, so the next paste is for the one in front, unless it is only the wrong one.
    fn explain(self: &Rc<Self>, text: &str, chosen: Chosen, same_target: bool) {
        let mut text = sentence(text);
        if chosen.stays {
            text = format!("{text} {}", self.lang().say("privacy.stays", &[]));
        }
        if !chosen.here || is_late(chosen.at) {
            return self.tell_at_once(&text);
        }
        self.tell(Cause::NotPasted, &text);
        if same_target {
            self.show();
        } else {
            self.open();
        }
    }

    /// A key goes down, and nothing in the window has heard of it. `true` when nothing may.
    pub fn on_press(self: &Rc<Self>, press: Press, repeat: bool) -> bool {
        let taken =
            self.record(Stroke::Down { press, repeat }) || self.run_given_key(press, repeat);
        self.pressed.replace((!taken).then(|| press.into()));
        taken
    }

    /// The window has got all that belongs to the press. What did not come to `on_key` by now, such as
    /// Enter in a field of a screen, must not count for a key that comes later.
    pub(crate) fn forget_press(&self) {
        self.pressed.take();
    }

    pub fn on_release(self: &Rc<Self>, code: &str) -> bool {
        self.record(Stroke::Up(code))
    }

    fn record(self: &Rc<Self>, stroke: Stroke) -> bool {
        let page = self.window().zip(self.page());
        page.is_some_and(|(window, page)| page.record(self, &window, stroke))
    }

    fn record_hotkey(self: &Rc<Self>, id: u32) -> bool {
        let keys = self.keys_of_hotkey(id);
        let pressed = keys.and_then(|keys| Pressed::of_hotkey(&keys));
        pressed.is_some_and(|pressed| {
            let press = pressed.press();
            let repeat = false;
            self.record(Stroke::Down { press, repeat }) | self.record(Stroke::Up(press.code))
        })
    }

    fn on_key(self: &Rc<Self>, text: &str, held: &KeyboardModifiers, repeated: bool) -> bool {
        if matches!(self.shown(), Screen::Start | Screen::Look) {
            return false;
        }
        let is_escape = text == SharedString::from(Key::Escape).as_str();
        let pressed = self.pressed.take();
        let on_clips = self.window().filter(|_| self.page().is_none());
        // Before the key leads back to the rows.
        let is_covered = |window: &MainWindow| window.global::<Clips>().get_covered();
        let covered = on_clips.as_ref().is_some_and(is_covered);
        if on_clips.is_some_and(|window| hands::take(&window, text, held, repeated)) {
            return true;
        }
        let command = if is_escape && self.shown() != Screen::Clips {
            Some("clear".to_string())
        } else {
            let keys = &self.loaded.borrow().settings.keys;
            let by_key = pressed.as_ref().and_then(|p| keys.on_press(p.press()));
            // Such as an arrow of the number pad, or a digit that needs Shift.
            by_key
                .or_else(|| keys.pressed(text, held))
                .map(str::to_string)
        };
        let Some(id) = command else {
            return self.type_in_search(text, held);
        };
        // Nobody has seen which clip that is.
        if covered && id.starts_with("paste-row:") {
            return true;
        }
        repeated && !MOVES.contains(&id.as_str())
            || self.run(&id, repeated)
            || self.type_in_search(text, held)
    }

    /// The same as Esc, for a person who clicks on it in the footer of a screen: whatever has the focus gets
    /// the key first.
    fn press_escape(self: &Rc<Self>) {
        let turn = self.turns.get();
        // The click is still on its way through the window.
        self.later(move |view| {
            let Some(window) = view.window().filter(|_| turn == view.turns.get()) else {
                return;
            };
            let code = "Escape";
            let press = Press {
                code,
                ..Press::default()
            };
            let text = SharedString::from(Key::Escape);
            if !view.on_press(press, false) {
                let text = text.clone();
                let _ = window
                    .window()
                    .dispatch_event_with_result(WindowEvent::KeyPressed { text });
                view.forget_press();
            }
            if !view.on_release(code) {
                let _ = window
                    .window()
                    .dispatch_event_with_result(WindowEvent::KeyReleased { text });
            }
        });
    }

    /// A letter that nothing on the screen had a use for goes into its search field.
    fn type_in_search(&self, text: &str, held: &KeyboardModifiers) -> bool {
        let Some(window) = self.window().filter(|w| !w.get_searching()) else {
            return false;
        };
        let is_private = |c: char| ('\u{e000}'..='\u{f8ff}').contains(&c);
        let is_text =
            !text.trim().is_empty() && !text.contains(|c| char::is_control(c) || is_private(c));
        // Option writes signs on a Mac, where Slint says Control for Cmd, and Meta for Control. On many
        // other keyboards Ctrl and Alt together do.
        let is_shortcut = if cfg!(target_os = "macos") {
            held.control
        } else {
            held.control != held.alt
        };
        let is_chord = held.meta || is_shortcut;
        let searches = window.global::<Frame>().get_title().is_empty();
        let types = is_text && !is_chord && searches && self.shown() != Screen::Clips;
        if types {
            window.invoke_type_in_search(text.into());
        }
        types
    }

    /// Does what a command id stands for, whoever asks for it. `held` is for a key that repeats.
    /// `false` when it means nothing here.
    pub fn run(self: &Rc<Self>, id: &str, held: bool) -> bool {
        let Some(window) = self.window() else {
            return self.run_on(id, &Here::default());
        };
        let settling = self.is_too_soon() && id != "clear" && !MOVES.contains(&id);
        let Some(page) = self.page() else {
            if id == "clear" && self.stop_reading() {
                self.tell(Cause::Done, &self.lang().say("images.stopped", &[]));
                return true;
            }
            return settling || self.run_in_list(&window, id) || self.run_on(id, &self.marked());
        };
        if id == "clear" {
            self.back();
            return true;
        }
        // What the screen refuses must not be done for the clips behind it.
        settling || page.run(&window, id, held) || self.run_on(id, &Here::default())
    }

    /// Does a command of the table for these clips. `false` when it does not apply.
    pub fn run_on(self: &Rc<Self>, id: &str, here: &Here) -> bool {
        if id == "close" {
            self.close();
            return true;
        }
        let Some(command) = commands::find(id) else {
            return false;
        };
        let here = here.of(id);
        match (command.applies)(self, &here) {
            Applies::Yes => (command.run)(self, &here),
            Applies::No => return false,
            Applies::Because(why) => {
                self.tell(Cause::CommandRefused, &self.lang().say(why, &[]));
            }
        }
        true
    }

    /// The clips that a command for the list works on, in the order they were picked. None while a screen
    /// is in front of them.
    pub fn marked(&self) -> Here {
        let list = self.window().filter(|_| self.shown() == Screen::Clips);
        let clips = list.zip(self.rows()).map(|(window, rows)| {
            let picked = rows.picked();
            if picked.is_empty() {
                return rows.get(selected(&window)).into_iter().collect();
            }
            let row = |id: &ClipId| rows.get(rows.position(*id)?);
            picked.iter().filter_map(row).collect()
        });
        Here {
            clips: clips.unwrap_or_default(),
            ..Here::default()
        }
    }

    pub(crate) fn recent(&self) -> Vec<&'static str> {
        self.recent.borrow().clone()
    }

    pub(crate) fn used(&self, id: &'static str) {
        let mut recent = self.recent.borrow_mut();
        recent.retain(|other| *other != id);
        recent.insert(0, id);
        recent.truncate(MOST_RECENT);
    }

    /// Whether a command is for the rows of the search that is under way. It runs once they are there.
    fn waits(&self, id: &str) -> bool {
        let waits = !self.clicked.get() && self.search.get() == Search::UnderWay;
        if waits {
            let key = (id.into(), Instant::now());
            self.waiting.borrow_mut().push(key);
        }
        waits
    }

    fn run_in_list(&self, window: &MainWindow, id: &str) -> bool {
        if id == "commands" {
            return self.waits(id);
        }
        let pastes = takes_found(id);
        // They count from the row on top, and that is still an old one when `waiting` runs.
        let row = id.starts_with("paste-row:");
        let clicked = self.clicked.get();
        if pastes || MOVES.contains(&id) && !id.starts_with("scroll") {
            self.waits(id);
        }
        // What removes or changes clips is for the rows that the person sees, so it never waits.
        if (pastes || row) && !clicked && self.search.get() != Search::Done {
            return true;
        }
        let known = self.run_in_window(window, id, Instant::now());
        // The window reports a move by key like a click. A new search has forgotten the click.
        self.clicked.set(clicked && self.clicked.get());
        known
    }

    /// Does what waited for the rows as if its key was pressed at this time.
    fn run_late(self: &Rc<Self>, window: &MainWindow, id: &str, at: Instant) {
        if !self.run_in_window(window, id, at) {
            self.in_window.replace(Some((id.into(), at)));
            self.run_on(id, &self.marked());
            self.in_window.take();
        }
    }

    fn run_in_window(&self, window: &MainWindow, id: &str, at: Instant) -> bool {
        self.in_window.replace(Some((id.into(), at)));
        let known = shape::run(window, id);
        self.in_window.take();
        known
    }

    fn on_moved(&self, index: i32, held: &KeyboardModifiers) {
        self.clicked.set(true);
        self.saying.stop();
        if let (Some(window), Some(rows)) = (self.window(), self.rows()) {
            // The keys follow from nothing else here, and it takes a while to look them all up.
            let clips = || {
                let open = rows.row_data(rows.opened());
                (rows.picked(), open.map(|row| (row.kind, row.pinned)))
            };
            let before = clips();
            self.pick(&window, &rows, usize::try_from(index).unwrap_or(0), held);
            if clips() != before {
                self.show_keys(&window);
            }
        }
        self.preview();
    }

    /// With the pointer and nothing held, and it was not the second half of a double click.
    fn on_clicked(self: &Rc<Self>, index: i32) {
        let does = self.loaded.borrow().settings.click_does;
        match does {
            ClickDoes::Select => {}
            ClickDoes::CopyOnly => copy_and_stay(self, &self.row_at(index)),
            ClickDoes::Paste => drop(self.run_on("paste", &self.row_at(index))),
        }
    }

    /// Control takes a clip into the selection or out of it, and Shift takes all of them from the last
    /// one that was meant without it.
    fn pick(&self, window: &MainWindow, rows: &Rows, at: usize, held: &KeyboardModifiers) {
        let Some(id) = rows.id(at) else { return };
        let before = rows.opened();
        let old = rows.picked();
        let mut picked = Vec::new();
        if held.shift {
            let anchor = self.anchor.get().and_then(|id| rows.position(id));
            let from = anchor.unwrap_or(before);
            let mut between: Vec<usize> = (from.min(at)..=from.max(at)).collect();
            if at < from {
                between.reverse();
            }
            picked = between.into_iter().filter_map(|at| rows.id(at)).collect();
        } else {
            self.anchor.set(Some(id));
        }
        let mut open = at;
        if held.control && !held.shift {
            picked = old.clone();
            if picked.is_empty() {
                picked.extend(rows.id(before));
            }
            match picked.iter().position(|other| *other == id) {
                Some(is_in) if picked.len() > 1 => {
                    picked.remove(is_in);
                }
                Some(_) => {}
                None => picked.push(id),
            }
            // The clip that was taken out is not the open one any more.
            if !picked.contains(&id) {
                let last = picked.last().and_then(|id| rows.position(*id));
                open = last.unwrap_or(at);
                window.set_selected(open as i32);
            }
        }
        rows.pick(picked);
        rows.open(open);
        if rows.picked() != old {
            self.show_picked(window, rows);
        }
    }

    fn show_picked(&self, window: &MainWindow, rows: &Rows) {
        let picked = rows.picked();
        let row = |id: &ClipId| rows.row_data(rows.position(*id)?);
        let shown: Vec<_> = picked.iter().filter_map(row).collect();
        window
            .global::<Clips>()
            .set_picked(ModelRc::new(VecModel::from(shown)));
        if !picked.is_empty() {
            let said = self.lang().count("picked", picked.len() as u64, &[]);
            window.set_status(said.into());
        }
    }

    fn rows(&self) -> Option<Rc<Rows>> {
        self.rows.borrow().clone()
    }

    /// Shows only the clips of this place, with the same search. `id` is that of a `Place`.
    pub fn visit(&self, id: &str) {
        let Some(window) = self.window().filter(|_| self.page().is_none()) else {
            return;
        };
        let clips = window.global::<Clips>();
        if clips.get_place() != id {
            clips.set_place(id.into());
            self.groups.label(&window, &self.lang());
            self.look_again();
        }
    }

    /// The one whose clips are listed.
    pub(crate) fn open_group(&self) -> Option<GroupId> {
        let window = self.window.borrow();
        let place = window.as_ref()?.global::<Clips>().get_place();
        match listing::Place::of(&place) {
            listing::Place::Group(id) => Some(id),
            _ => None,
        }
    }

    /// Opens the window with all clips of this group.
    pub(crate) fn show_group(self: &Rc<Self>, id: GroupId, name: &str) {
        self.open();
        let name = name.to_string();
        self.once_left(move |view| {
            if let Some(window) = view.window() {
                view.groups.open(&window, Some(id), name);
                view.search_clips("");
            }
        });
    }

    /// Whether the look that draws paper slips gets them.
    pub fn set_slips(&self, on: bool) {
        if self.slips.replace(on) != on {
            self.refresh();
        }
    }

    /// What the footer shows depends on something in the open screen that has changed.
    pub fn keys_changed(&self) {
        if let Some(window) = self.window() {
            self.show_keys(&window);
        }
    }

    fn show_keys(&self, window: &MainWindow) {
        let Some(page) = self.page() else {
            return self.show_actions(window);
        };
        let mut hints = page.keys(self, window);
        let does = if self.no_history.get() {
            "close"
        } else {
            "back"
        };
        let clear = help::entry("clear");
        // It works there whatever key the command has.
        let escape = readable("Escape");
        if let Some(own) = hints.iter_mut().find(|hint| hint.key == escape) {
            // A click on it does what the key does.
            own.id = "clear".into();
            return window.set_keys(ModelRc::new(VecModel::from(hints)));
        }
        hints.push(KeyHint {
            id: "clear".into(),
            key: escape.into(),
            action: self.lang().say(&format!("screens.{does}"), &[]).into(),
            label: clear.map_or("", |entry| entry.label).into(),
            description: clear.map_or("", |entry| entry.text).into(),
        });
        window.set_keys(ModelRc::new(VecModel::from(hints)));
    }

    fn show_actions(&self, window: &MainWindow) {
        let clips = window.global::<Clips>();
        let settings = &self.loaded.borrow().settings;
        let lang = self.lang();
        let mut picked: Vec<_> = clips.get_picked().iter().collect();
        if picked.is_empty() {
            let open = self.rows().and_then(|rows| rows.row_data(selected(window)));
            picked.extend(open);
        }
        let searches = !window.get_query().is_empty();
        let look = window.global::<Theme>().get_look();
        let mut hints = cues::hints(&picked, searches, look, settings, &lang);
        if let Some(says) = self.groups.footer() {
            let mut all: Vec<_> = hints.iter().collect();
            // Far in front, so that a narrow window does not leave it out.
            let at = usize::from(all.first().is_some_and(|hint| hint.id == "paste-plain"));
            all.insert(
                at,
                cues::translated("active-group", &says, &settings.keys, &lang),
            );
            hints = ModelRc::new(VecModel::from(all));
        }
        // They are mostly the same for the next clip, and nothing has to be drawn then.
        if !window.get_keys().iter().eq(hints.iter()) {
            window.set_keys(hints);
        }
        let receiver = self.receiver.borrow();
        clips.set_primary(if picked.is_empty() && !window.get_loading() {
            cues::escape(0, searches, settings, &lang)
        } else {
            cues::primary(receiver.as_deref(), &picked, settings, &lang)
        });
    }

    /// The list is for another group from now on, or for all clips again. It starts from its top.
    pub(crate) fn shows_other_group(self: &Rc<Self>) {
        let Some(window) = self.window() else { return };
        self.search.set(Search::UnderWay);
        self.clicked.set(false);
        self.waiting.take();
        if self.shown() == Screen::Clips && self.going.borrow().is_none() {
            self.groups.label(&window, &self.lang());
            self.refresh();
        }
    }

    /// Shows the clips with another search than they had.
    pub(crate) fn search_clips(self: &Rc<Self>, text: &str) {
        let is_there = self.shown() == Screen::Clips && self.going.borrow().is_none();
        if let Some(window) = self.window().filter(|_| is_there) {
            window.invoke_write_query(text.into());
            window.invoke_focus_search();
            return self.on_search();
        }
        self.searched.replace(text.into());
        self.search.set(Search::UnderWay);
        self.clicked.set(false);
        self.go(Screen::Clips, "");
    }

    fn on_search(self: &Rc<Self>) {
        if self.going.borrow().is_some() {
            return;
        }
        if let Some(window) = self.window() {
            let text = window.get_query();
            if let Some(page) = self.page() {
                self.end_passing();
                page.typed(self, &window, &text);
                return self.keys_changed();
            }
            if text.starts_with('>') {
                if !self.waits("commands") {
                    self.run_on("commands", &self.marked());
                }
                return;
            }
        }
        self.look_again();
    }

    /// For other clips than are there now, so the list starts at its top.
    fn look_again(&self) {
        self.history.forget();
        self.search.set(Search::UnderWay);
        self.clicked.set(false);
        self.waiting.take();
        self.saying.stop();
        self.refresh();
        self.end_passing();
        if let Some(window) = self.window() {
            self.show_keys(&window);
        }
    }

    fn refresh(&self) {
        if let Some(window) = self.window() {
            self.list(&window.get_query());
        }
    }

    fn list(&self, input: &str) {
        let ticket = self.ticket.get() + 1;
        self.ticket.set(ticket);
        let window = self.window.borrow();
        let clips = window.as_ref().map(|window| window.global::<Clips>());
        let shows = Shows::of(self.loaded.borrow().settings.look);
        let page = clips.as_ref().map_or(0, |clips| clips.get_page());
        let page = usize::try_from(page).unwrap_or(0);
        let places = clips.as_ref().map(|clips| clips.get_places().row_count());
        let place = clips.map(|clips| listing::Place::of(&clips.get_place()));
        let place = place.unwrap_or_default();
        let wanted = Wanted {
            input: input.to_string(),
            limit: MOST_ROWS,
            place,
            page: if page == 0 { shows.page } else { page },
            kept_first: shows.kept_first,
            all_kept_first: self.loaded.borrow().settings.kept_first,
            around: self.history.around(),
            heads: shows.next_line || self.shows_slips(),
            groups: input.is_empty() || places.is_none_or(|count| count == 0),
        };
        self.send(Job::List { wanted, ticket });
    }

    fn shows_slips(&self) -> bool {
        self.slips.get() && self.loaded.borrow().settings.look == settings::Look::Sheet
    }

    fn style(&self) -> Style {
        Style {
            lang: self.lang(),
            shows: Shows::of(self.loaded.borrow().settings.look),
            slips: self.shows_slips(),
            hides: self.loaded.borrow().settings.hide_text,
            pictures: self.pictures.clone(),
        }
    }

    fn on_rows(self: &Rc<Self>, ticket: u64, mut listing: Listing) {
        let Some(window) = self.window().filter(|_| ticket == self.ticket.get()) else {
            return;
        };
        let scale = window.window().scale_factor() * window.global::<Theme>().get_scale();
        self.pictures.set_scale(scale);
        let old = selected(&window);
        let searched = self.search.replace(Search::Done) != Search::Done;
        let clicked = self.clicked.get();
        let kept = self.rows().and_then(|rows| rows.id(old));
        let found = kept.and_then(|id| listing.rows.iter().position(|row| row.id == id));
        let newest = listing.newest();
        let shown = listing.rows.len();
        let cut_short = listing.cut_short;
        self.show_numbers(&window, &mut listing, searched);
        let fresh = searched || self.rows().is_none_or(|rows| rows.is_empty());
        let open_on_last = self.loaded.borrow().settings.open_on == OpenOn::Last;
        let fresh = fresh && window.get_query().is_empty();
        let chosen = self.history.row(fresh, open_on_last, &listing.rows);
        window.set_loading(false);
        if cut_short {
            self.tell(Cause::SearchCutShort, CUT_SHORT);
        } else {
            self.end_notice(Cause::SearchCutShort);
        }
        match self.rows().filter(|_| !searched) {
            Some(rows) => {
                let index = chosen.or(found);
                let index = index.unwrap_or(old.min(shown.saturating_sub(1)));
                window.set_selected(index as i32);
                rows.replace(listing, index, self.style());
                self.show_picked(&window, &rows);
            }
            None => {
                self.searched_at.set(ticket);
                self.anchor.take();
                window.global::<Clips>().set_picked(ModelRc::default());
                let index = found.filter(|_| clicked).or(chosen).unwrap_or(newest);
                window.set_selected(index as i32);
                // A new model takes the list back to its top.
                let rows = Rc::new(Rows::new(listing, index, self.style()));
                self.rows.replace(Some(rows.clone()));
                window.set_rows(ModelRc::from(rows));
            }
        }
        self.show_keys(&window);
        self.preview();
        for (id, at) in self.waiting.take() {
            // The person has clicked since, so the key is not about that row.
            let is_about_another = clicked && id != "commands";
            // One of them may have closed the window or opened a screen.
            if self.is_open() && self.page().is_none() && !is_about_another {
                self.run_late(&window, &id, at);
            }
        }
    }

    fn show_numbers(&self, window: &MainWindow, listing: &mut Listing, searched: bool) {
        let lang = self.lang();
        let clips = window.global::<Clips>();
        let searches = !window.get_query().is_empty();
        let found = listing.rows.len() as u64;
        let count = searches.then(|| count(&lang, found, listing.more, listing.clips));
        window.set_count(count.unwrap_or_default().into());
        let number = |number: u64| match number {
            _ if searches => SharedString::new(),
            0 => SharedString::new(),
            number => lang.number(number).into(),
        };
        let total = number(listing.clips);
        let mut kept = number(listing.kept.0);
        if listing.kept.1 {
            kept.push_str("+");
        }
        let last = listing.section.end.wrapping_sub(1);
        let last = listing.rows.get(last).filter(|_| listing.more_kept);
        let last = last.map(|row| row.id.0.to_string());
        clips.set_more_kept_at(last.unwrap_or_default().into());

        let old = clips.get_places();
        let mut places: Vec<Place> = match listing.groups.take() {
            Some(groups) => places(groups, &lang),
            None => old.iter().collect(),
        };
        for place in &mut places {
            match place.id.as_str() {
                "all" => place.number = total.clone(),
                "kept" => place.number = kept.clone(),
                _ if searches => place.number = SharedString::new(),
                _ => {}
            }
        }
        // The open group was deleted.
        let open = clips.get_place();
        if open != "all" && places.iter().all(|place| place.id != open) {
            clips.set_place("all".into());
            self.refresh();
        }
        if !old.iter().eq(places.iter().cloned()) {
            clips.set_places(ModelRc::new(VecModel::from(places)));
        }
        clips.set_total(total);
        clips.set_kept(kept);
        if self.page().is_none() {
            self.groups.label(window, &lang);
        }

        // The window says by itself that there are none.
        if !searched || !searches || found == 0 {
            return;
        }
        let key = if listing.more {
            "matches-at-least"
        } else {
            "matches"
        };
        let said = SharedString::from(lang.count(key, found, &[]));
        let window = window.as_weak();
        self.saying
            .start(TimerMode::SingleShot, SAY_MATCHES, move || {
                if let Some(window) = window.upgrade() {
                    window.set_status(said.clone());
                }
            });
    }

    fn on_no_rows(self: &Rc<Self>, ticket: u64, why: &str) {
        if ticket != self.ticket.get() {
            return;
        }
        if self.search.get() == Search::UnderWay {
            self.search.set(Search::Failed);
        }
        if self.waiting.take().iter().any(|(id, _)| id == "commands") {
            // The clip that it was meant for is not known.
            self.run_on("commands", &Here::default());
        }
        self.tell(Cause::SearchFailed, &sentence(why));
    }

    pub(crate) fn preview(&self) {
        let Some(window) = self.window() else { return };
        let rows = self.rows();
        let rows = rows.filter(|_| window.global::<Clips>().get_wants_preview());
        let wanted = rows.and_then(|rows| {
            let search = rows.sought().map_or(0, |_| self.searched_at.get());
            let row = rows.get(selected(&window))?;
            Some((row.id, row.used_at, search))
        });
        if wanted == self.previewed.replace(wanted) {
            return;
        }
        match wanted {
            Some((id, ..)) => self.look_up(&window, id),
            None => window.set_preview(PreviewData::default()),
        }
    }

    fn look_up(&self, window: &MainWindow, id: ClipId) {
        let room = (window.get_preview_width(), window.get_preview_height());
        self.send(Job::Preview {
            id,
            room: (room.0 as u32, room.1 as u32),
            sought: self.rows().and_then(|rows| rows.sought()),
        });
    }

    // An image is only as large as it was shown. Text finds its own way into the new size.
    fn on_resized(&self) {
        let Some(window) = self.window() else { return };
        if !window.global::<Clips>().get_wants_preview() || self.previewed.get().is_none() {
            self.preview();
            return;
        }
        let shown = self.previewed.get().and_then(|(id, ..)| self.row(id));
        if let Some(row) = shown.filter(|row| row.kind == Kind::Image) {
            self.look_up(&window, row.id);
        }
    }

    fn is_previewed(&self, id: ClipId) -> bool {
        self.previewed.get().is_some_and(|(shown, ..)| shown == id)
    }

    fn row(&self, id: ClipId) -> Option<Row> {
        let rows = self.rows()?;
        rows.get(rows.position(id)?)
    }

    fn on_preview(&self, id: ClipId, preview: Preview) {
        let Some(window) = self.window().filter(|_| self.is_previewed(id)) else {
            return;
        };
        let Some(row) = self.row(id) else { return };
        let fixed_width = self.loaded.borrow().settings.fixed_width;
        window.set_preview(preview_data(&row, preview, fixed_width, &self.lang()));
    }

    fn on_picture(&self, id: ClipId, picture: Option<Picture>) {
        self.pictures.put(id, picture);
        if let Some(rows) = self.rows() {
            rows.has_picture(id);
        }
    }

    fn on_chosen(self: &Rc<Self>, index: i32, plain: bool) {
        let (enter_does, double_click_does) = {
            let settings = &self.loaded.borrow().settings;
            (settings.enter_does, settings.double_click_does)
        };
        let command = self.in_window.borrow().clone();
        match command.as_ref().map(|(id, _)| id.as_str()) {
            _ if plain => self.run_on("paste-plain", &self.marked()),
            Some("paste") => self.run_on(enter_does.name(), &self.marked()),
            None => self.run_on(double_click_does.name(), &self.row_at(index)),
            _ => self.run_on("paste", &self.row_at(index)),
        };
    }

    // One of the picked clips stands for all of them, as the button says.
    fn on_removed(&self, index: i32) {
        let one = self.row_at(index);
        let picked = self.marked();
        let is_picked = |row: &Row| picked.clips.iter().any(|other| other.id == row.id);
        if one.clips.first().is_some_and(is_picked) {
            self.delete(&picked);
        } else {
            self.delete(&one);
        }
    }

    fn row_at(&self, index: i32) -> Here {
        let index = usize::try_from(index).ok().filter(|_| !self.is_too_soon());
        let row = index.and_then(|at| self.rows()?.get(at));
        Here {
            clips: row.into_iter().collect(),
            ..Here::default()
        }
    }

    /// It can also be open behind another app.
    fn is_in_front(&self) -> bool {
        self.is_open() && !self.behind.get()
    }

    fn paste_target(&self) -> Option<Target> {
        if !self.is_in_front() {
            self.platform.remember_target();
        }
        self.platform.target()
    }

    /// Where the clips of a command go that is given now, or was with the key that is under way.
    pub(crate) fn aim(&self) -> Aim {
        let target = self.paste_target();
        let mut aim = self.clipboard.aim(target, self.is_in_front());
        if let Some((_, at)) = &*self.in_window.borrow() {
            aim.at = *at;
        }
        aim
    }

    /// The key of the reason if the clips are not wanted there any more. With `anywhere` it does not
    /// matter which app is in front.
    pub(crate) fn gone_on(&self, aim: &Aim, anywhere: bool) -> Option<&'static str> {
        let since = self.clipboard.gone_on(aim);
        if since == Some("other-history") {
            return since;
        }
        // It opens again only after it was closed.
        if aim.here && (since.is_some() || !self.is_open()) {
            return Some("closed");
        }
        let is_moved = !anywhere && self.paste_target() != aim.target;
        since.or(is_moved.then_some("moved"))
    }

    pub(crate) fn hand_over(self: &Rc<Self>, order: Order, aim: Aim, closes: bool) {
        if is_late(aim.at) {
            // The window stays, so that the same key can be pressed again.
            return self.tell_at_once(&order.not_done(&order.why("late")));
        }
        if closes && self.is_in_front() {
            self.close();
        }
        if let Some(id) = order.clips.last() {
            self.history.used(*id);
        }
        self.clipboard.paste(order, aim);
    }

    pub(crate) fn delete(&self, here: &Here) {
        commands::history::delete(self, here);
    }

    /// The rows of the list and the highlighted clip. A list that is under way is from before
    /// whatever asks for this, so it is dropped.
    pub(crate) fn listed_rows(&self) -> (Vec<Row>, Option<ClipId>) {
        self.ticket.set(self.ticket.get() + 1);
        let rows = self.rows().map_or_else(Vec::new, |rows| rows.all());
        let at = self.window().map(|window| selected(&window));
        let cursor = at.and_then(|at| rows.get(at)).map(|row| row.id);
        (rows, cursor)
    }

    pub(crate) fn change_rows(&self, ids: &[ClipId], change: impl Fn(&mut Row)) {
        if let Some(rows) = self.rows() {
            rows.change(ids, change);
        }
    }

    /// What the list of clips is searched for, also while a screen has the field.
    pub(crate) fn search_text(&self) -> String {
        match self.window() {
            Some(window) if self.shown() == Screen::Clips => window.get_query().into(),
            Some(_) => self.searched.borrow().clone(),
            None => String::new(),
        }
    }

    /// Shows the clips of this place, without a search if `anew`. The window opens for it.
    pub(crate) fn show_place(self: &Rc<Self>, id: &'static str, anew: bool) {
        if !self.is_open() {
            self.open();
        }
        self.once_left(move |view| {
            let Some(window) = view.window() else { return };
            let clips = window.global::<Clips>();
            clips.set_place(id.into());
            // The list goes to the selection again, if the person has scrolled it.
            clips.set_follow(true);
            view.groups.label(&window, &view.lang());
            let text = if anew {
                String::new()
            } else {
                view.search_text()
            };
            view.search_clips(&text);
        });
    }

    /// The part of the history that is listed.
    pub(crate) fn place(&self) -> SharedString {
        let window = self.window.borrow();
        let place = window
            .as_ref()
            .map(|window| window.global::<Clips>().get_place());
        place.unwrap_or_default()
    }

    /// The clip holds something else now, under the same id and time.
    pub(crate) fn forget_preview(&self) {
        self.previewed.take();
    }

    // The rows go at once, so that the next Delete is for the clip that took their place.
    pub(crate) fn take_out(&self, ids: &[ClipId]) {
        self.stop_reading_of(ids);
        let Some(window) = self.window() else { return };
        let Some(rows) = self.rows() else { return };
        let mut at = selected(&window);
        for id in ids {
            at = rows.remove(*id).unwrap_or(at);
        }
        let at = at.min(rows.len().saturating_sub(1));
        // A list that is under way still has the clip. The deletion asks for a new one.
        self.ticket.set(self.ticket.get() + 1);
        self.saying.stop();
        window.set_selected(at as i32);
        rows.open(at);
        self.show_picked(&window, &rows);
        self.end_passing();
        self.show_keys(&window);
    }

    /// The clips are to be hidden, and the window does not wait for the rows without their text.
    fn take_text_away(&self) {
        self.ticket.set(self.ticket.get() + 1);
        self.rows.take();
        self.pictures.clear();
        self.previewed.take();
        self.saying.stop();
        if let Some(window) = self.window() {
            window.set_rows(ModelRc::default());
            window.set_preview(PreviewData::default());
            window.set_loading(true);
        }
        // It can name a rule.
        self.end_notice(Cause::CopyLeftOut);
    }

    /// Another history can follow, in which the numbers of these clips belong to others.
    fn forget_clips(&self) {
        self.stop_reading();
        self.history_number.set(self.history_number.get() + 1);
        self.forget_titles();
        let going = self.going.borrow().as_ref().map(|going| going.to);
        if going.unwrap_or(self.shown()) == Screen::Commands {
            // The command list or the question can be about such a clip. Nothing is chosen on the way.
            self.going.replace(Some(self.one_back()));
            self.later(|view| view.arrive());
        }
        self.pastes.forget();
        self.clipboard.forget();
        self.ticket.set(self.ticket.get() + 1);
        self.rows.take();
        self.pictures.clear();
        self.anchor.take();
        self.previewed.take();
        self.history.other_history();
        self.waiting.take();
        self.clicked.set(false);
        // No key waits for the next rows, which can take minutes, and they start at the top.
        self.search.set(Search::Failed);
        self.saying.stop();
        if let Some(window) = self.window() {
            window.set_selected(0);
            window.set_rows(ModelRc::default());
            window.set_preview(PreviewData::default());
            forget_places(&window);
            self.groups.close(&window, &self.lang());
            window.set_loading(true);
        }
        self.notices.lock();
        self.draw_notice();
        // Rows of the old history among it are dropped by their number.
        self.later(|view| view.let_rows_move());
    }

    /// To the thread of the history. A change that failed has to be told by the job itself. With a
    /// `Job::Reopen` the clips leave the window until the next history is there.
    pub fn send(&self, job: Job) {
        if worker::reopens(&job) {
            self.forget_clips();
        }
        // The worker outlives the window, and at the very end nobody waits for an answer.
        let _ = self.jobs.send(job);
    }
}

impl Going {
    fn to(to: Screen, at: &str) -> Going {
        Going {
            to,
            at: at.to_string(),
            page: None,
        }
    }
}

fn language(settings: &Settings) -> Arc<Lang> {
    Arc::new(Lang::new(&settings.language, &ui_languages()))
}

fn settling_time() -> Duration {
    SETTLING.max(double_click_time())
}

/// What the window shows of the settings whatever is in it. Gives the sentence about a colour file
/// that cannot be used.
fn dress(window: &MainWindow, settings: &Settings, lang: &Lang) -> Option<String> {
    // The words that stand in the .slint files follow at once.
    let _ = slint::select_bundled_translation(lang.code());
    window.global::<Theme>().set_wanted(match settings.theme {
        settings::Theme::System => ColorScheme::Unknown,
        settings::Theme::Light => ColorScheme::Light,
        settings::Theme::Dark => ColorScheme::Dark,
    });
    let fault = crate::themes::apply(window, settings, lang);
    window
        .global::<crate::Sheet>()
        .set_slips(settings.paper_slips);
    let interval = double_click_time();
    window
        .global::<Clips>()
        .set_interval(interval.as_millis().try_into().unwrap_or(i64::MAX));
    let pause = SETTLING.max(interval).as_millis();
    let describe = window.global::<Describe>();
    describe.set_pause(pause.try_into().unwrap_or(i64::MAX));
    window.set_settings(cues::key_hint("settings", "", &settings.keys));
    window.set_row_keys(cues::row_keys(&settings.keys));
    fault
}

/// Such as "12 of 140" for a search, or "1,000+ of 14,000" when there are more than it shows.
fn count(lang: &Lang, found: u64, more: bool, clips: u64) -> String {
    let more = if more { "+" } else { "" };
    let found = format!("{}{more}", lang.number(found));
    let all = lang.number(clips);
    lang.say("list.found", &[("found", &found), ("all", &all)])
}

/// All that can be opened: the ones that are always there, then the groups with those inside them.
fn places(groups: Vec<Group>, lang: &Lang) -> Vec<Place> {
    let fixed = listing::Place::FIXED.iter().map(|(id, _)| Place {
        id: (*id).into(),
        label: lang.say(&format!("place.{id}"), &[]).into(),
        ..Default::default()
    });
    let groups = Groups::new(groups, &lang.say("group-no-name", &[]));
    let groups = groups.choices(&Pick::Open, "", &groups_view::Chosen::default());
    let groups = groups.into_iter().filter_map(|group| {
        let (groups_view::Target::Group(id), groups_view::Label::Group(name)) =
            (group.target, group.label)
        else {
            return None;
        };
        Some(Place {
            id: id.0.to_string().into(),
            label: name.into(),
            number: lang.number(group.clips).into(),
            depth: group.depth as i32,
            group: true,
        })
    });
    fixed.chain(groups).collect()
}

/// The program that `Platform::remember_target` has found, by its name in the history.
fn receiver() -> Option<String> {
    #[cfg(windows)]
    let name = hoardling_sys::windows::paste::target_app().and_then(|app| app.program);
    #[cfg(target_os = "macos")]
    let name = hoardling_sys::macos::paste::target_app().and_then(|app| app.path.or(app.program));
    #[cfg(not(any(windows, target_os = "macos")))]
    let name = None::<String>;
    name.map(|name| app_name(&name).to_string())
}

/// And what is picked in them, with all numbers.
fn forget_places(window: &MainWindow) {
    let clips = window.global::<Clips>();
    clips.set_picked(ModelRc::default());
    clips.set_places(ModelRc::default());
    clips.set_place("all".into());
    clips.set_count("".into());
    clips.set_total("".into());
    clips.set_kept("".into());
    clips.set_more_kept_at("".into());
}

fn selected(window: &MainWindow) -> usize {
    usize::try_from(window.get_selected()).unwrap_or(0)
}

pub(crate) fn sentence(text: &str) -> String {
    format!("{}.", text.trim_end_matches('.'))
}

fn not_read(e: &Error) -> String {
    let why = e.to_string();
    // Most of them say it themselves, in words that fit the copy.
    if !why.ends_with("not saved") {
        return sentence(&format!("The last copy was not saved: {why}"));
    }
    let mut letters = why.chars();
    let first = letters.next().map(|c| c.to_uppercase().to_string());
    sentence(&(first.unwrap_or_default() + letters.as_str()))
}

pub(crate) fn only_copied(lang: &Lang, why: Blocked) -> String {
    let key = match why {
        Blocked::NeedsPermission => "needs-permission",
        Blocked::ElevatedTarget => "elevated-target",
        Blocked::NoTarget => "no-target",
        Blocked::NotInFront => "not-in-front",
    };
    lang.say(&format!("paste.blocked.{key}"), &[])
}

fn preview_data(row: &Row, preview: Preview, fixed_width: bool, lang: &Lang) -> PreviewData {
    let when = when(lang, row.used_at, now_ms(), utc_offset_minutes);
    let size = match preview.size {
        Size::Unknown => None,
        Size::Characters(count) => Some(lang.count("edit.characters", count as u64, &[])),
        Size::Files(count) => Some(lang.count("list.files", count as u64, &[])),
        Size::Pixels(width, height) => Some(pixels(lang, (width, height)).into()),
    };
    let in_files = preview.file_matches.iter();
    let in_files = in_files.map(|(name, folder)| name.len() + folder.len());
    let matches = preview.matches.len() + in_files.sum::<usize>();
    let mut data = PreviewData {
        source: source_name(row),
        detail: size
            .map_or(when.clone(), |size| format!("{size}, {when}"))
            .into(),
        position: if matches == 0 {
            SharedString::new()
        } else {
            // The preview starts at the first one.
            let more = if preview.more_matches { "+" } else { "" };
            let all = format!("{}{more}", lang.number(matches as u64));
            lang.say("list.match", &[("at", "1"), ("all", &all)]).into()
        },
        ..Default::default()
    };
    match preview.content {
        Content::Nothing => data.kind = PreviewKind::Nothing,
        Content::Text(text) => {
            data.kind = if fixed_width || cues::is_code(&row.preview) {
                PreviewKind::Code
            } else {
                PreviewKind::Prose
            };
            data.rtl = is_rtl(&text);
            data.matches = cues::spans(&text, &preview.matches);
            data.text = text.into();
        }
        Content::Colour(text, [r, g, b, a]) => {
            data.kind = PreviewKind::Colour;
            data.matches = cues::spans(&text, &preview.matches);
            data.text = text.into();
            data.colour = Color::from_argb_u8(a, r, g, b);
        }
        Content::Image(pixels) => {
            data.kind = PreviewKind::Image;
            data.image = Image::from_rgba8(pixels);
        }
        Content::Files(files) => {
            data.kind = PreviewKind::Files;
            let has_one =
                |(name, folder): &(Vec<_>, Vec<_>)| !name.is_empty() || !folder.is_empty();
            let first = preview.file_matches.iter().position(has_one);
            data.first_file = first.unwrap_or(0) as i32;
            let mut found = preview.file_matches.into_iter();
            let files = files.into_iter().map(|file| {
                let (name, folder) = found.next().unwrap_or_default();
                PreviewFile {
                    name_matches: cues::spans(&file.name, &name),
                    folder_matches: cues::spans(&file.folder, &folder),
                    name: file.name.into(),
                    folder: file.folder.into(),
                }
            });
            let files: VecModel<_> = files.collect();
            data.files = ModelRc::new(files);
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use hoardling_sys::fake::Fake;

    #[test]
    fn a_skip_that_no_copy_has_used_is_over_and_told() {
        i_slint_backend_testing::init_no_event_loop();
        let loaded = Settings::load(Path::new("no such folder"));
        let store = Store::in_memory().unwrap();
        let fake = Fake::default();
        let view = View::new(Path::new(""), store, loaded, Box::new(fake.clone()), |_| {}).unwrap();
        view.open();
        view.skip_next();
        view.do_what_is_due();
        assert!(view.clipboard.is_skipping());
        let asked = SystemTime::now() - SKIP_FOR;
        view.timers.borrow_mut().skip_next(asked);
        view.do_what_is_due();
        assert!(!view.clipboard.is_skipping());
        let skips = fake
            .calls()
            .into_iter()
            .filter(|call| call.contains("skip"));
        assert_eq!(skips.collect::<Vec<_>>(), ["skip", "stop skipping"]);
        let said = "The minute is over, so copies are recorded again.";
        assert_eq!(view.window().unwrap().get_notice(), said);
    }

    #[test]
    fn a_late_paste_that_fails_leaves_the_window_closed() {
        i_slint_backend_testing::init_no_event_loop();
        let loaded = Settings::load(Path::new("no such folder"));
        let store = Store::in_memory().unwrap();
        let platform = Box::new(Fake::default());
        let view = View::new(Path::new(""), store, loaded, platform, |_| {}).unwrap();
        let answers: [fn(Chosen) -> Done; 3] = [
            |chosen| Done::Pasted(Pasted::OnlyCopied(Blocked::NotInFront), chosen),
            |chosen| Done::Pasted(Pasted::OnlyCopied(Blocked::NoTarget), chosen),
            |chosen| Done::Failed("it is gone".into(), chosen),
        ];
        let (now, stays) = (Instant::now(), false);
        for answer in answers {
            // Late, or meant for an app that the person has never left.
            for (at, here) in [(now - Duration::from_secs(3), true), (now, false)] {
                view.on_clipboard(answer(Chosen { at, here, stays }));
                assert!(!view.is_open());
                view.open();
                assert!(!view.window().unwrap().get_notice().is_empty());
                view.end_notice(Cause::NotPasted);
                view.close();
            }
            let (at, here) = (Instant::now(), true);
            view.on_clipboard(answer(Chosen { at, here, stays }));
            assert!(view.is_open());
            view.close();
        }
    }

    #[test]
    fn a_paste_that_works_ends_what_was_said_of_one_that_did_not() {
        i_slint_backend_testing::init_no_event_loop();
        let loaded = Settings::load(Path::new("no such folder"));
        let store = Store::in_memory().unwrap();
        let platform = Box::new(Fake::default());
        let view = View::new(Path::new(""), store, loaded, platform, |_| {}).unwrap();
        let late = Instant::now() - Duration::from_secs(3);
        let (here, stays) = (true, false);
        let chosen = |at| Chosen { at, here, stays };
        view.on_clipboard(Done::Failed("it is gone".into(), chosen(late)));
        view.on_clipboard(Done::Pasted(Pasted::Sent, chosen(Instant::now())));
        view.open();
        assert_eq!(view.window().unwrap().get_notice(), "");
    }

    #[test]
    fn a_private_copy_that_stayed_is_told_until_the_person_closes_it() {
        i_slint_backend_testing::init_no_event_loop();
        let loaded = Settings::load(Path::new("no such folder"));
        let store = Store::in_memory().unwrap();
        let platform = Box::new(Fake::default());
        let view = View::new(Path::new(""), store, loaded, platform, |_| {}).unwrap();
        view.tell(Cause::PrivateNotRemoved, "Still stored.");
        view.tell(Cause::HistoryTrouble, "Trouble.");
        view.open();
        let notice = || view.window().unwrap().get_notice();
        assert_eq!(notice(), "Still stored.");
        view.on_answered(0);
        assert_eq!(notice(), "Trouble.");
    }

    #[test]
    fn a_key_waits_for_the_present_search_and_not_after_it_failed() {
        i_slint_backend_testing::init_no_event_loop();
        let loaded = Settings::load(Path::new("no such folder"));
        let store = Store::in_memory().unwrap();
        let platform = Box::new(Fake::default());
        let view = View::new(Path::new(""), store, loaded, platform, |_| {}).unwrap();
        view.open();
        let waits = || {
            view.run("paste", false);
            !view.waiting.borrow().is_empty()
        };
        let fail = |ticket| {
            let why = "it took too long".into();
            view.on_reply(Reply::NoRows { ticket, why });
        };
        assert!(waits());
        fail(view.ticket.get() - 1);
        assert!(!view.waiting.borrow().is_empty());
        fail(view.ticket.get());
        assert!(view.waiting.borrow().is_empty());
        assert!(!waits());
        // The command list comes all the same.
        view.search.set(Search::UnderWay);
        assert!(view.run("commands", false));
        assert_eq!(view.shown(), Screen::Clips);
        fail(view.ticket.get());
        assert_eq!(view.shown(), Screen::Commands);
        assert!(!view.window().unwrap().get_notice().is_empty());
    }

    #[test]
    fn a_window_that_was_closed_keeps_no_rows() {
        i_slint_backend_testing::init_no_event_loop();
        let loaded = Settings::load(Path::new("no such folder"));
        let store = Store::in_memory().unwrap();
        let platform = Box::new(Fake::default());
        let view = View::new(Path::new(""), store, loaded, platform, |_| {}).unwrap();
        view.open();
        view.on_rows(view.ticket.get(), Listing::default());
        let rows = Rc::downgrade(&view.rows().unwrap());
        assert!(rows.upgrade().is_some());
        view.close();
        assert!(rows.upgrade().is_none());
    }

    /// Notes what was typed while it was there.
    #[derive(Default)]
    struct Typed(RefCell<Vec<String>>);

    impl Page for Typed {
        fn head(&self, _: &Lang) -> Head {
            Head::Search(String::new())
        }

        fn show(self: Rc<Self>, _: &Rc<View>, _: &MainWindow, _: &str) {}

        fn leave(&self, _: &Rc<View>, _: &MainWindow) {}

        fn keys(&self, _: &View, _: &MainWindow) -> Vec<KeyHint> {
            Vec::new()
        }

        fn typed(&self, _: &Rc<View>, _: &MainWindow, text: &str) {
            self.0.borrow_mut().push(text.into());
        }
    }

    #[test]
    fn a_search_that_a_screen_starts_is_for_the_clips() {
        i_slint_backend_testing::init_no_event_loop();
        let loaded = Settings::load(Path::new("no such folder"));
        let store = Store::in_memory().unwrap();
        let platform = Box::new(Fake::default());
        let view = View::new(Path::new(""), store, loaded, platform, |_| {}).unwrap();
        view.open();
        view.on_rows(view.ticket.get(), Listing::default());
        let page = Rc::new(Typed::default());
        view.go_with(Screen::Text, page.clone());
        view.arrive();
        view.search_clips("word");
        view.arrive();
        assert_eq!(*page.0.borrow(), [""; 0]);
        assert_eq!(view.window().unwrap().get_query(), "word");
        // So the rows start at the top, and their number is told.
        assert!(view.search.get() == Search::UnderWay);
    }

    // As a command from the command list does it, which runs once the clips are back.
    #[test]
    fn a_search_that_starts_from_the_clips_is_made() {
        i_slint_backend_testing::init_no_event_loop();
        let loaded = Settings::load(Path::new("no such folder"));
        let store = Store::in_memory().unwrap();
        let platform = Box::new(Fake::default());
        let view = View::new(Path::new(""), store, loaded, platform, |_| {}).unwrap();
        view.open();
        let before = view.ticket.get();
        view.on_rows(before, Listing::default());
        view.search_clips("word");
        assert_eq!(view.window().unwrap().get_query(), "word");
        assert!(view.ticket.get() > before);
        assert!(view.search.get() == Search::UnderWay);
    }

    #[test]
    fn a_command_that_nobody_carries_out_is_no_success() {
        let gate = Gate::default();
        for command in [Command::Pause, Command::Resume] {
            assert!(obey(command, &gate, drop).is_err());
        }
    }

    #[test]
    fn a_search_tells_how_many_it_found_of_all() {
        let lang = Lang::new("en", &[]);
        assert_eq!(count(&lang, 12, false, 140), "12 of 140");
        assert_eq!(count(&lang, 1000, true, 14_000), "1,000+ of 14,000");
        let german = Lang::new("de", &[]);
        assert_eq!(count(&german, 1000, true, 14_000), "1.000+ von 14.000");
    }
}

pub(crate) mod first;
mod theme;
