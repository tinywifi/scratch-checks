//! What keeps a copy out of the history, takes it from there again or hides it.

use super::{Command, Here, always};
use crate::notice_queue::Cause;
use crate::palette::Applies;
use crate::view::{Call, View};
use crate::worker::Job;
use hoardling_core::{ClipId, Error, Store};
use std::rc::Rc;

pub(super) const COMMANDS: &[Command] = &[
    Command {
        id: "wipe-after-paste",
        applies: some_clip,
        run: |view, here| wipe_after_paste(view, here),
    },
    Command {
        id: "skip-next",
        applies: while_recording,
        run: |view, _| view.skip_next(),
    },
    Command {
        id: "hide-text",
        applies: always,
        run: |view, _| switch_hiding(view),
    },
];

fn switch_hiding(view: &Rc<View>) {
    let mut settings = view.settings();
    settings.hide_text = !settings.hide_text;
    let key = if settings.hide_text {
        "privacy.hide-on"
    } else {
        "privacy.hide-off"
    };
    // It tells by itself when it could not be saved.
    if view.change_settings(settings) {
        view.tell(Cause::Done, &view.lang().say(key, &[]));
    }
}

fn while_recording(view: &View, _: &Here) -> Applies {
    if view.is_paused() {
        Applies::Because("privacy.skip-paused")
    } else {
        Applies::Yes
    }
}

fn some_clip(_: &View, here: &Here) -> Applies {
    if here.clips.is_empty() {
        Applies::No
    } else {
        Applies::Yes
    }
}

fn wipe_after_paste(view: &Rc<View>, here: &Here) {
    let ids: Vec<ClipId> = here.clips.iter().map(|row| row.id).collect();
    view.send(Job::With(Box::new(move |store| -> Call {
        let marked = switch_mark(store, &ids);
        Box::new(move |view| {
            let lang = view.lang();
            let (cause, said) = match marked {
                Ok((_, 0)) => (Cause::NotDone, lang.say("privacy.gone", &[])),
                Ok((true, clips)) => (Cause::Done, lang.count("privacy.wipe-on", clips, &[])),
                Ok((false, clips)) => (Cause::Done, lang.count("privacy.wipe-off", clips, &[])),
                Err(e) => {
                    let why = e.to_string();
                    let said = lang.say("privacy.failed", &[("why", &why)]);
                    (Cause::NotDone, said)
                }
            };
            view.tell(cause, &said);
        })
    })));
}

/// Takes the mark off when all of them have it. Gives whether they have it now, and how many of them
/// are still there.
fn switch_mark(store: &mut Store, ids: &[ClipId]) -> Result<(bool, u64), Error> {
    let mut marks = Vec::new();
    for id in ids {
        marks.extend(store.details(*id)?.map(|clip| clip.wipe_after_paste));
    }
    let on = marks.contains(&false);
    store.set_wipe_after_paste(ids, on)?;
    Ok((on, marks.len() as u64))
}
