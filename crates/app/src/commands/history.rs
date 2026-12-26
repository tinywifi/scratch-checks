//! The commands for the clips of the history. `history_view` says what each one asks of the store
//! and of the person; here the window and the worker are joined to it.

use super::window::{one_clip, some_clip};
use super::{Command, Here, always};
use crate::help;
use crate::history_view::{self as logic, Change, Say, State, Step};
use crate::keymap::readable;
use crate::notice_queue::{Cause, Kind, Notice};
use crate::screens::News;
use crate::screens::commands::answer;
use crate::settings::OpenOn;
use crate::view::{Call, View, sentence};
use crate::worker::{Job, now_ms};
use hoardling_core::{ClipId, Error, Row, Store, UNDO_MS};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, UNIX_EPOCH};

use logic::Command as Ask;

pub(super) const COMMANDS: &[Command] = &[
    Command {
        id: "undo-delete",
        applies: always,
        run: |view, here| start(view, Ask::UndoDelete, here),
    },
    Command {
        id: "forget-deleted",
        applies: always,
        run: |view, _| forget(view),
    },
    Command {
        id: "clear-history",
        applies: always,
        run: |view, here| start(view, Ask::ClearHistory, here),
    },
    Command {
        id: "keep",
        applies: some_clip,
        run: |view, here| start(view, Ask::Keep, here),
    },
    Command {
        id: "pin-top",
        applies: some_clip,
        run: |view, here| start(view, Ask::PinTop, here),
    },
    Command {
        id: "pin-bottom",
        applies: some_clip,
        run: |view, here| start(view, Ask::PinBottom, here),
    },
    Command {
        id: "unpin",
        applies: some_clip,
        run: |view, here| start(view, Ask::Unpin, here),
    },
    Command {
        id: "set-expiry",
        applies: some_clip,
        run: |view, here| start(view, Ask::SetExpiry, here),
    },
    Command {
        id: "set-title",
        applies: one_clip,
        run: |view, here| ask_title(view, &here.clips[0]),
    },
    Command {
        id: "restore-original",
        applies: one_clip,
        run: |view, here| restore(view, here.clips[0].id),
    },
    Command {
        id: "show-in-history",
        applies: some_clip,
        run: |view, here| start(view, Ask::ShowInHistory, here),
    },
    Command {
        id: "show-kept",
        applies: always,
        run: |view, here| start(view, Ask::ShowKept, here),
    },
];

type Pending = (Change, Vec<Row>, Option<ClipId>);

/// What the list has to remember between a command and the rows that show what it did.
#[derive(Default)]
pub(crate) struct Memory {
    /// A change that is on its way, with the rows and the highlighted clip from before it.
    pending: RefCell<Option<Pending>>,
    /// The clip that the next rows highlight.
    land: Cell<Option<ClipId>>,
    /// The clip that the list without a search has to hold, however old it is.
    around: Cell<Option<ClipId>>,
    /// shortcut: gone when Hoardling quits, store it once a clip used last has to be found after a
    /// restart with `paste_moves_up` off.
    last_used: Cell<Option<ClipId>>,
}

impl Memory {
    pub(crate) fn opened(&self, open_on_last: bool) {
        self.forget();
        self.around
            .set(self.last_used.get().filter(|_| open_on_last));
    }

    /// The window closed, or another search began.
    pub(crate) fn forget(&self) {
        self.pending.take();
        self.land.take();
        self.around.take();
    }

    /// The clips of another one have the same numbers.
    pub(crate) fn other_history(&self) {
        self.forget();
        self.last_used.take();
    }

    pub(crate) fn used(&self, id: ClipId) {
        self.last_used.set(Some(id));
    }

    pub(crate) fn around(&self) -> Option<ClipId> {
        self.around.get()
    }

    /// The row of `now` to highlight, if a command or the opening of the window has a say. `fresh`
    /// is for the first rows without a search.
    pub(crate) fn row(&self, fresh: bool, open_on_last: bool, now: &[Row]) -> Option<usize> {
        let at = |id: ClipId| now.iter().position(|row| row.id == id);
        if let Some(id) = self.land.take() {
            return at(id);
        }
        if let Some((change, before, cursor)) = self.pending.take() {
            return logic::after(&change, &before, now, cursor).and_then(at);
        }
        if !fresh {
            return None;
        }
        let last = self.last_used.get().and_then(at);
        logic::opening(open_on_last, last.map(|row| &now[row]), now).and_then(at)
    }
}

fn state(view: &View) -> State {
    let settings = view.settings();
    State {
        // Nothing turns undo off.
        undo: true,
        // Only read while undo is off.
        clearable: 0,
        waiting: 0,
        kept_only: view.place() == "kept",
        kept_first: settings.kept_first,
        paste_moves_up: settings.paste_moves_up,
        open_on_last: settings.open_on == OpenOn::Last,
    }
}

fn say(view: &View, what: &Say) {
    view.tell(Cause::Done, &what.said(&view.lang()));
}

fn start(view: &Rc<View>, command: Ask, here: &Here) {
    match logic::start(command, &here.clips, &state(view)) {
        Err(why) => say(view, &why),
        Ok(Step::Do(Change::ShowKept(on))) => {
            view.show_place(if on { "kept" } else { "all" }, false);
        }
        Ok(Step::Do(Change::ShowInHistory(id))) => show_in_history(view, id),
        Ok(Step::Do(change)) => apply(view, change),
        Ok(Step::Expiry(ids)) => ask_time(view, ids),
        Ok(Step::Ask { question, change }) => confirm(view, &question, change),
    }
}

/// Work on the history whose failure is told, also after the screen was left.
fn work<T: Send + 'static>(
    view: &View,
    work: impl FnOnce(&mut Store) -> Result<T, Error> + Send + 'static,
    then: impl FnOnce(&Rc<View>, T) + Send + 'static,
) {
    let history = view.history_number.get();
    let change = Job::With(Box::new(move |store| {
        let done = work(store).map_err(|e| e.to_string());
        Box::new(move |view: &Rc<View>| match done {
            // Nothing of it is about the clips that are here now.
            Ok(_) if view.history_number.get() != history => {}
            Ok(done) => then(view, done),
            Err(why) => {
                view.tell(Cause::NotDone, &sentence(&why));
                view.follow(News::Clips);
            }
        })
    }));
    // A history that is closed refuses it, and rows that went at once have to come back.
    let refused: Call = Box::new(|view| view.follow(News::Clips));
    view.send(Job::OrElse(Box::new(change), refused));
}

/// Looks at the history, unless it is closed, which the worker tells.
fn read<T: Send + 'static>(
    view: &View,
    work: impl FnOnce(&Store) -> Result<T, Error> + Send + 'static,
    then: impl FnOnce(&Rc<View>, T) + Send + 'static,
) {
    view.send(Job::Read(Box::new(move |store| {
        let found = store.map(|store| work(store).map_err(|e| e.to_string()));
        Box::new(move |view: &Rc<View>| match found {
            Some(Ok(found)) => then(view, found),
            Some(Err(why)) => view.tell(Cause::NotDone, &sentence(&why)),
            None => {}
        })
    })));
}

pub(crate) fn delete(view: &View, here: &Here) {
    let ids: Vec<ClipId> = here.clips.iter().map(|row| row.id).collect();
    if !ids.is_empty() {
        apply(view, Change::Delete { ids, undo: true });
    }
}

/// Changes the history and says in the footer what came of it.
fn apply(view: &View, change: Change) {
    match &change {
        // The rows go at once, so that the next Delete is for the clip that took their place.
        Change::Delete { ids, .. } => {
            view.take_out(ids);
            view.preview();
        }
        _ => {
            let (rows, cursor) = view.listed_rows();
            view.history
                .pending
                .replace(Some((change.clone(), rows, cursor)));
        }
    }
    // The next press of the same key has to see this one.
    match &change {
        Change::Keep { ids, on } => view.change_rows(ids, |row| row.keep = *on),
        Change::Pin { ids, pin } => view.change_rows(ids, |row| row.pin = *pin),
        _ => {}
    }
    let purges = matches!(
        change,
        Change::Forget { .. } | Change::Delete { undo: false, .. } | Change::Clear { undo: false }
    );
    let done_at = now_ms();
    let made = change.clone();
    work(
        view,
        move |store| made.apply(store),
        move |view, done| {
            footer(view, &change, done, done_at);
            view.follow(News::Clips);
            if matches!(change, Change::Undo) {
                // A group that is back has its hotkey again.
                view.follow(News::Hotkeys);
            }
        },
    );
    if purges {
        view.send(Job::Purge);
    }
}

/// What can be taken back has a notice of its own, for as long as that is so.
fn footer(view: &View, change: &Change, done: Option<u64>, done_at: i64) {
    let back = change.taken_back_by();
    let key = back.map_or_else(String::new, |id| readable(view.settings().keys.chord(id)));
    let typing = !view.search_text().is_empty();
    let said = logic::footer(change, done, &key, typing, done_at, now_ms());
    if matches!(change, Change::Undo | Change::Forget { .. }) {
        view.end_notice(Cause::Deleted);
    }
    let Some(said) = said.map(|said| said.said(&view.lang())) else {
        return;
    };
    if back.is_none() || done.is_none_or(|clips| clips == 0) {
        return view.tell(Cause::Done, &said);
    }
    // What was said of the command before it would stand in front.
    view.end_notice(Cause::Done);
    let ends = u64::try_from(done_at.saturating_add(UNDO_MS)).unwrap_or_default();
    let _ = view.notify(Notice {
        cause: Cause::Deleted,
        kind: Kind::Undo {
            until: UNIX_EPOCH + Duration::from_millis(ends),
        },
        sentence: said,
        actions: [back, None],
    });
}

/// A question that starts on the answer which changes nothing. `change` holds what it was asked
/// about, whatever is copied meanwhile.
fn confirm(view: &Rc<View>, question: &[Say], change: Change) {
    let lang = view.lang();
    let mut sentences = question.iter().map(|one| one.said(&lang));
    let hint = sentences.next().unwrap_or_default();
    let rest = sentences.collect::<Vec<_>>().join(" ");
    let cancel = Say::new("cancel").said(&lang);
    let yes = Say::new("delete-for-good").said(&lang);
    let rows = vec![answer("no", &cancel, ""), answer("yes", &yes, &rest)];
    view.choose(
        &hint,
        move |_| rows.clone(),
        move |view, id, _| {
            if id == "yes" {
                apply(view, change.clone());
            }
            Ok(())
        },
    );
}

fn forget(view: &Rc<View>) {
    let was_open = view.is_open();
    read(
        view,
        |store| store.deleted_waiting(),
        move |view, waiting| {
            // Closed meanwhile: it must not come back for a question.
            if was_open && !view.is_open() {
                return;
            }
            let state = State {
                waiting,
                ..state(view)
            };
            match logic::start(Ask::ForgetDeleted, &[], &state) {
                Ok(Step::Ask { question, change }) => confirm(view, &question, change),
                Err(why) => say(view, &why),
                Ok(_) => {}
            }
        },
    );
}

fn ask_time(view: &Rc<View>, ids: Vec<ClipId>) {
    let lang = view.lang();
    let hint = help::entry("set-expiry")
        .map_or("", |entry| lang.label(entry))
        .to_string();
    let rows = {
        let lang = lang.clone();
        move |typed: &str| {
            if typed.trim().is_empty() {
                let choices = logic::EXPIRY_CHOICES.iter().enumerate();
                return choices
                    .map(|(at, after)| {
                        let label = logic::choice_label(*after).said(&lang);
                        answer(&at.to_string(), &label, "")
                    })
                    .collect();
            }
            let what = match logic::typed_time(typed) {
                Ok(after) => logic::choice_label(Some(after)),
                Err(why) => why,
            };
            vec![answer("typed", &what.said(&lang), "")]
        }
    };
    view.choose(&hint, rows, move |view, id, typed| {
        let after = match id.parse::<usize>() {
            Ok(at) => logic::EXPIRY_CHOICES.get(at).copied().flatten(),
            Err(_) => Some(logic::typed_time(typed).map_err(|why| why.said(&view.lang()))?),
        };
        apply(view, logic::expiry(ids.clone(), after, now_ms()));
        Ok(())
    });
}

fn ask_title(view: &Rc<View>, row: &Row) {
    let lang = view.lang();
    let hint = help::entry("set-title")
        .map_or("", |entry| lang.label(entry))
        .to_string();
    let (id, has_title) = (row.id, row.title.is_some());
    let rows = move |typed: &str| {
        let typed = typed.trim();
        if !typed.is_empty() {
            let mut set = Say::new("title-to");
            set.values.push(("title", typed.to_string()));
            return vec![answer("set", &set.said(&lang), "")];
        }
        // Enter on an empty field must not take a title away.
        let mut rows = vec![answer("no", &Say::new("cancel").said(&lang), "")];
        if has_title {
            let remove = Say::new("title-remove").said(&lang);
            rows.push(answer("remove", &remove, ""));
        }
        rows
    };
    view.choose(&hint, rows, move |view, chosen, typed| {
        let title = match chosen {
            "set" => Some(typed.trim().to_string()),
            "remove" => None,
            _ => return Ok(()),
        };
        let done = if title.is_some() {
            "title-set"
        } else {
            "title-removed"
        };
        work(
            view,
            move |store| {
                let there = store.row(id)?.is_some();
                if there {
                    store.set_title(id, title.as_deref())?;
                }
                Ok(there)
            },
            move |view, there| {
                let what = if there {
                    Say::new(done)
                } else {
                    logic::clip_gone()
                };
                say(view, &what);
                view.follow(News::Clips);
            },
        );
        Ok(())
    });
}

fn restore(view: &View, id: ClipId) {
    work(
        view,
        move |store| {
            if store.row(id)?.is_none() {
                return Ok(Err(logic::clip_gone()));
            }
            if store.original(id)?.is_empty() {
                return Ok(Err(Say::new("no-original")));
            }
            // It can end in another clip that has this text already.
            store.restore_original(id).map(Ok)
        },
        |view, restored| {
            match restored {
                Ok(id) => {
                    view.history.land.set(Some(id));
                    view.forget_preview();
                    say(view, &Say::new("original-back"));
                }
                Err(why) => say(view, &why),
            }
            view.follow(News::Clips);
        },
    );
}

fn show_in_history(view: &View, id: ClipId) {
    read(
        view,
        move |store| Ok(store.row(id)?.is_some()),
        move |view, there| {
            if !there {
                return say(view, &logic::clip_gone());
            }
            view.show_place("all", true);
            view.history.around.set(Some(id));
            view.history.land.set(Some(id));
            view.follow(News::Clips);
        },
    );
}
