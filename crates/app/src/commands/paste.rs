//! Pasting, copying and typing the clips that the person has picked.

use super::{Command, Here};
use crate::clipboard::{Aim, Line, Order, What, is_late};
use crate::help;
use crate::notice_queue::Cause;
use crate::palette::Applies;
use crate::paste_run::{TypingQuestion, file_paths, questions, typing_question};
use crate::screens::News;
use crate::screens::commands::answer;
use crate::startup::ElevatedPastes;
use crate::view::{View, post};
use crate::worker::Job;
use hoardling_core::{ClipId, Error, Kind, Store};
use hoardling_sys::{Target, open};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const PASTE: What = What::Paste {
    plain: false,
    enter: false,
};
const PASTE_PLAIN: What = What::Paste {
    plain: true,
    enter: false,
};
const PASTE_ENTER: What = What::Paste {
    plain: false,
    enter: true,
};

pub(super) const COMMANDS: &[Command] = &[
    Command {
        id: "paste",
        applies: some_clip,
        run: |view, here| begin(view, here, PASTE, Then::Send),
    },
    Command {
        id: "paste-plain",
        applies: some_clip,
        run: |view, here| begin(view, here, PASTE_PLAIN, Then::Send),
    },
    Command {
        id: "paste-enter",
        applies: some_clip,
        run: |view, here| begin(view, here, PASTE_ENTER, Then::Send),
    },
    Command {
        id: "copy-only",
        applies: one_clip,
        run: |view, here| begin(view, here, What::Copy, Then::Send),
    },
    Command {
        id: "paste-joined",
        applies: some_clip,
        run: |view, here| begin(view, here, What::Joined, Then::Send),
    },
    Command {
        id: "paste-in-turn",
        applies: some_clip,
        run: |view, here| begin(view, here, PASTE, Then::LineUp),
    },
    Command {
        id: "paste-next",
        applies: |view, _| match *view.pastes.line.borrow() {
            Some(_) => Applies::Yes,
            None => Applies::Because("paste.no-line"),
        },
        run: |view, _| {
            let line = view.pastes.line.borrow().clone();
            if let Some((line, _)) = line {
                send_now(view, Vec::new(), What::Next(line));
            }
        },
    },
    Command {
        id: "type-out",
        applies: |_, here| match &here.clips[..] {
            [row] if row.kind == Kind::Text => Applies::Yes,
            [_] => Applies::Because("paste.nothing-to-type"),
            clips => only_one(clips.len()),
        },
        run: |view, here| begin(view, here, What::Type { agreed: false }, Then::Send),
    },
    Command {
        id: "paste-paths",
        applies: some_file,
        run: |view, here| send_now(view, ids(here), What::Paths),
    },
    Command {
        id: "paste-names",
        applies: some_file,
        run: |view, here| send_now(view, ids(here), What::Names),
    },
    Command {
        id: "make-template",
        applies: |_, here| {
            let is_text = here.clips.iter().all(|row| row.kind == Kind::Text);
            match is_text && !here.clips.is_empty() {
                true => Applies::Yes,
                false => Applies::No,
            }
        },
        run: make_template,
    },
    Command {
        id: "open-folder",
        applies: |_, here| match &here.clips[..] {
            [row] if row.kind == Kind::Files => Applies::Yes,
            _ => Applies::No,
        },
        run: open_folder,
    },
];

/// Whether a command is for the clip that a search finds, so that its key waits for the rows.
pub(crate) fn takes_found(id: &str) -> bool {
    // The first has its clips, and what changes a clip is for the rows that the person sees.
    let other = matches!(id, "paste-next" | "make-template");
    !other && COMMANDS.iter().any(|command| command.id == id)
}

/// The clips in line, and what ends them.
type InLine = (Arc<Mutex<Line>>, Arc<AtomicBool>);

/// What the commands remember from one time to the next.
#[derive(Default)]
pub struct Pastes {
    line: RefCell<Option<InLine>>,
    /// The windows with administrator rights that a paste may go into.
    allowed: RefCell<ElevatedPastes<Target>>,
    /// Goes up with every command, so that an answer for an earlier one is dropped.
    begun: Cell<u64>,
}

impl Pastes {
    /// What has begun is for nobody any more, and neither is the line.
    pub(crate) fn forget(&self) {
        self.begun.set(self.begun.get() + 1);
        self.take_line(None);
    }

    /// Another line takes the place of the one before it, which ends also for a press that waits.
    fn take_line(&self, line: Option<InLine>) {
        if let Some((_, before)) = self.line.replace(line) {
            before.store(true, Ordering::Relaxed);
        }
    }
}

fn some_clip(_: &View, here: &Here) -> Applies {
    match here.clips[..] {
        [] => Applies::No,
        _ => Applies::Yes,
    }
}

fn one_clip(_: &View, here: &Here) -> Applies {
    match here.clips[..] {
        [_] => Applies::Yes,
        ref clips => only_one(clips.len()),
    }
}

fn only_one(clips: usize) -> Applies {
    match clips {
        0 => Applies::No,
        _ => Applies::Because("paste.only-one"),
    }
}

fn some_file(_: &View, here: &Here) -> Applies {
    match here.clips.iter().any(|row| row.kind == Kind::Files) {
        true => Applies::Yes,
        false => Applies::No,
    }
}

fn ids(here: &Here) -> Vec<ClipId> {
    here.clips.iter().map(|row| row.id).collect()
}

fn order(view: &View, clips: Vec<ClipId>, what: What) -> Order {
    Order {
        clips,
        what,
        answers: Vec::new(),
        settings: view.settings(),
        lang: view.lang(),
        own_keys: true,
    }
}

/// `copy-only` for a click. The window stays, because a second click may follow.
pub(crate) fn copy_and_stay(view: &Rc<View>, here: &Here) {
    if !here.clips.is_empty() {
        begin(view, here, What::Copy, Then::Stay);
    }
}

/// What becomes of the clips once everything has been asked.
#[derive(Clone, Copy, PartialEq)]
enum Then {
    /// They go where they were meant to, and the window hides.
    Send,
    /// The same, but the window stays.
    Stay,
    LineUp,
}

/// A command while its questions are asked.
#[derive(Clone)]
struct Begun {
    order: Order,
    /// As it was at the command, with the time of the last answer.
    aim: Aim,
    then: Then,
}

impl Begun {
    /// The key of the reason if the app has changed since the command or the window was closed.
    fn gone_on(&self, view: &View) -> Option<&'static str> {
        // A copy and a line are for whatever is in front later.
        let anywhere = matches!(self.order.what, What::Copy) || self.then == Then::LineUp;
        view.gone_on(&self.aim, anywhere)
    }

    /// Says why nothing comes of it, if there is a reason.
    fn is_wanted(&self, view: &View, gone_on: Option<&str>) -> bool {
        if let Some(why) = gone_on {
            view.tell_at_once(&self.order.not_done(&self.order.why(why)));
        }
        gone_on.is_none()
    }

    /// `is_wanted` for an answer, which came from our window.
    fn is_wanted_after(&mut self, view: &Rc<View>, is_last: bool) -> bool {
        self.aim.at = Instant::now();
        self.aim.here = true;
        let gone_on = self.gone_on(view);
        if is_last || gone_on.is_some() {
            // First, since that takes away what stands in the footer.
            view.go_back();
        }
        self.is_wanted(view, gone_on)
    }

    fn go_on(self, view: &Rc<View>) {
        match self.then {
            Then::Send => send(view, self.order, self.aim),
            Then::Stay => view.hand_over(self.order, self.aim, false),
            Then::LineUp => line_up(view, self.order),
        }
    }
}

/// Asks first what has to be asked, as long as the window is there. Where the clips go is settled
/// now and not once the history has answered.
fn begin(view: &Rc<View>, here: &Here, what: What, then: Then) {
    let number = view.pastes.begun.get() + 1;
    view.pastes.begun.set(number);
    let types = matches!(what, What::Type { .. });
    let has_questions = here.clips.iter().filter(|row| types || row.template);
    let clips: Vec<ClipId> = has_questions.map(|row| row.id).collect();
    let order = order(view, ids(here), what);
    let aim = view.aim();
    let begun = Begun { order, aim, then };
    if clips.is_empty() {
        return begun.go_on(view);
    }
    let delay = Duration::from_millis(begun.order.settings.type_delay.into());
    view.send(Job::Read(Box::new(move |store| {
        let look = |store: &Store| look_for_questions(store, &clips, types.then_some(delay));
        let found = store.map(look);
        Box::new(move |view| {
            // Without a history that has been told.
            let Some(found) = found else { return };
            // The person has asked for something else since.
            if view.pastes.begun.get() != number || !begun.is_wanted(view, begun.gone_on(view)) {
                return;
            }
            match found {
                Ok((names, typing)) if names.is_empty() && typing.is_none() => begun.go_on(view),
                Ok((names, typing)) => {
                    // By now the person may be typing something else, and a question would take it.
                    if begun.is_wanted(view, is_late(begun.aim.at).then_some("late")) {
                        view.open_for(begun.aim.clone(), move |view, aim| {
                            ask(view, Begun { aim, ..begun }, &names, typing);
                        });
                    }
                }
                Err(e) => view.tell(Cause::NotPasted, &begun.order.not_done(&e.to_string())),
            }
        })
    })));
}

/// The names that the templates among the clips ask for, and what to ask before typing with this
/// delay.
fn look_for_questions(
    store: &Store,
    clips: &[ClipId],
    types: Option<Duration>,
) -> Result<(Vec<String>, Option<TypingQuestion>), Error> {
    let mut names: Vec<String> = Vec::new();
    let mut typing = None;
    for id in clips {
        let formats = store.formats(*id)?;
        let is_template = store.details(*id)?.is_some_and(|details| details.template);
        for name in questions(&formats).into_iter().filter(|_| is_template) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        typing = types.and_then(|delay| typing_question(&formats, delay));
    }
    Ok((names, typing))
}

/// One question after another.
fn ask(view: &Rc<View>, begun: Begun, names: &[String], typing: Option<TypingQuestion>) {
    let lang = view.lang();
    if let [name, others @ ..] = names {
        let (name, others) = (name.clone(), others.to_vec());
        let hint = lang.say("paste.ask", &[("name", &name)]);
        let rows = move |typed: &str| {
            let key = if typed.is_empty() {
                "ask-empty"
            } else {
                "ask-use"
            };
            let label = lang.say(&format!("paste.{key}"), &[("text", typed)]);
            vec![answer("use", &label, "")]
        };
        return view.choose(&hint, rows, move |view, _, typed| {
            let mut begun = begun.clone();
            begun.order.answers.push((name.clone(), typed.to_string()));
            let is_last = others.is_empty() && typing.is_none();
            if begun.is_wanted_after(view, is_last) {
                ask(view, begun, &others, typing);
            }
            Ok(())
        });
    }
    let Some(question) = typing else {
        return begun.go_on(view);
    };
    let mut why = Vec::new();
    if question.enters > 0 {
        why.push(lang.say("paste.type-enters", &[]));
    }
    if let Some(time) = question.long {
        let minutes = time.as_secs().div_ceil(60).max(1);
        why.push(lang.count("paste.type-long", minutes, &[]));
    }
    let answers = [
        answer("yes", &lang.say("paste.type-yes", &[]), &why.join(" ")),
        answer("no", &lang.say("paste.type-no", &[]), ""),
    ];
    let hint = lang.say("paste.type-ask", &[]);
    view.choose(
        &hint,
        move |_| answers.to_vec(),
        move |view, chosen, _| {
            let mut begun = begun.clone();
            begun.order.what = What::Type { agreed: true };
            if chosen == "yes" && begun.is_wanted_after(view, true) {
                begun.go_on(view);
            }
            Ok(())
        },
    );
}

/// For what never has a question.
fn send_now(view: &Rc<View>, clips: Vec<ClipId>, what: What) {
    send(view, order(view, clips, what), view.aim());
}

/// A text of our own making, which is no clip.
pub(super) fn paste_text(view: &Rc<View>, text: String) {
    send_now(view, Vec::new(), What::Text(text));
}

fn send(view: &Rc<View>, mut order: Order, aim: Aim) {
    let target = aim.target.as_ref();
    let elevated = crate::instance::elevated();
    let administrator = is_administrator(target);
    let must_ask = {
        let allowed = view.pastes.allowed.borrow();
        allowed.must_ask(target, administrator, elevated)
    };
    // If it is late by now, `hand_over` says so.
    if must_ask && !matches!(order.what, What::Copy) && !is_late(aim.at) {
        return ask_for_administrator(view, order, aim);
    }
    order.own_keys = !(elevated && administrator);
    view.hand_over(order, aim, true);
}

#[cfg(windows)]
fn is_administrator(target: Option<&Target>) -> bool {
    target.is_none_or(Target::is_administrator)
}

#[cfg(not(windows))]
fn is_administrator(_: Option<&Target>) -> bool {
    false
}

fn ask_for_administrator(view: &Rc<View>, mut order: Order, aim: Aim) {
    let lang = view.lang();
    let answers = [
        answer("yes", &lang.say("paste.administrator-yes", &[]), ""),
        answer("no", &lang.say("paste.administrator-no", &[]), ""),
    ];
    let rows = move |_: &str| answers.to_vec();
    order.own_keys = false;
    let then = Then::Send;
    let hint = lang.say("paste.administrator-ask", &[]);
    view.open_for(aim, move |view, aim| {
        let begun = Begun { order, aim, then };
        view.choose(&hint, rows, move |view, chosen, _| {
            let mut begun = begun.clone();
            if chosen == "yes" && begun.is_wanted_after(view, true) {
                if let Some(target) = &begun.aim.target {
                    view.pastes.allowed.borrow_mut().allow(target.clone());
                }
                view.hand_over(begun.order, begun.aim, true);
            }
            Ok(())
        });
    });
}

fn line_up(view: &Rc<View>, order: Order) {
    let count = view.lang().number(order.clips.len() as u64);
    let ended = Arc::new(AtomicBool::new(false));
    let line = Line::new(order.clips, order.answers, ended.clone());
    let line = (Arc::new(Mutex::new(line)), ended);
    view.pastes.take_line(Some(line));
    let lang = view.lang();
    let next = help::entry("paste-next").map_or("", |entry| lang.label(entry));
    view.remark(&lang.say("paste.lined-up", &[("count", &count), ("next", next)]));
}

fn make_template(view: &Rc<View>, here: &Here) {
    let on = !here.clips.iter().all(|row| row.template);
    let clips = ids(here);
    view.send(Job::With(Box::new(move |store| {
        let done = clips.iter().try_for_each(|id| store.set_template(*id, on));
        Box::new(move |view| {
            let key = if on { "template-on" } else { "template-off" };
            let lang = view.lang();
            match done {
                Ok(()) => view.tell(Cause::Done, &lang.say(&format!("paste.{key}"), &[])),
                Err(e) => {
                    let why = lang.say("paste.not-changed", &[("why", &e.to_string())]);
                    view.tell(Cause::NotDone, &why);
                }
            }
            view.follow(News::Clips);
        })
    })));
}

fn open_folder(view: &Rc<View>, here: &Here) {
    if crate::instance::elevated() {
        return view.tell(
            Cause::CommandRefused,
            &view.lang().say("paste.no-programs", &[]),
        );
    }
    let Some(id) = here.clips.first().map(|row| row.id) else {
        return;
    };
    view.send(Job::Read(Box::new(move |store| {
        let first = |store: &Store| {
            let paths = file_paths([store.formats(id)])?;
            let text = paths.formats.into_iter().next().map(|text| text.data);
            let text = String::from_utf8(text.unwrap_or_default()).unwrap_or_default();
            Ok::<_, Error>(text.lines().next().unwrap_or_default().to_string())
        };
        let path = store.map(first);
        Box::new(move |view| match path {
            // That has been told.
            None => {}
            Some(Ok(path)) if path.is_empty() => {
                view.tell(
                    Cause::CommandRefused,
                    &view.lang().say("paste.no-path", &[]),
                );
            }
            Some(Ok(path)) => mark(view, path.into()),
            Some(Err(e)) => not_opened(view, &e.to_string()),
        })
    })));
}

/// A drive that does not answer holds up neither the window nor the history, and no other clip.
fn mark(view: &Rc<View>, path: PathBuf) {
    let ask = move || {
        let place = open::nearest(&path).map(Path::to_path_buf);
        post(Box::new(move |view| {
            if let Err(e) = place.and_then(|place| open::mark(&place)) {
                not_opened(view, &e.to_string());
            }
        }));
    };
    let asks = thread::Builder::new().name("folder".into()).spawn(ask);
    if let Err(e) = asks {
        not_opened(view, &e.to_string());
    }
}

fn not_opened(view: &View, why: &str) {
    view.tell(
        Cause::NotDone,
        &view.lang().say("paste.not-opened", &[("why", why)]),
    );
}
