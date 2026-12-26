use super::{Command, Here};
use crate::Screen;
use crate::cues::is_code;
use crate::edit_view::counts_line;
use crate::instance::elevated;
use crate::notice_queue::Cause;
use crate::palette::Applies;
use crate::screens::compare::{ComparePage, Side};
use crate::screens::editor::{EditorPage, Found, Way, into_text};
use crate::screens::qr::QrPage;
use crate::view::{View, sentence};
use crate::worker::{GONE, Job};
use hoardling_core::{ClipId, Error, Kind, Store};
use hoardling_sys::utc_offset_minutes;
use std::rc::Rc;

pub(super) const COMMANDS: &[Command] = &[
    Command {
        id: "edit",
        applies: one_text,
        run: |view, here| edit(view, here, Way::Text),
    },
    Command {
        id: "edit-outside",
        applies: outside,
        run: |view, here| edit(view, here, Way::Outside),
    },
    Command {
        id: "find-replace",
        applies: |view, here| match open_editor(view) {
            Some(_) => Applies::Yes,
            None => one_text(view, here),
        },
        run: |view, here| edit(view, here, Way::Find),
    },
    Command {
        id: "compare",
        applies: |_, here| match &here.clips[..] {
            [a, b] if [a.kind, b.kind] == [Kind::Text; 2] => Applies::Yes,
            _ => Applies::No,
        },
        run: compare,
    },
    Command {
        id: "qr-code",
        applies: one_text,
        run: |view, here| {
            with_text(view, here, |view, text| {
                view.go_with(Screen::Qr, Rc::new(QrPage::new(text)));
            });
        },
    },
    Command {
        id: "counts",
        applies: one_text,
        run: |view, here| {
            with_text(view, here, |view, text| {
                view.tell(Cause::Done, &counts_line(&text, &view.lang()));
            });
        },
    },
];

fn one_text(_: &View, here: &Here) -> Applies {
    match &here.clips[..] {
        [clip] if clip.kind == Kind::Text => Applies::Yes,
        _ => Applies::No,
    }
}

fn outside(view: &View, here: &Here) -> Applies {
    let is_one = matches!(&here.clips[..], [clip] if matches!(clip.kind, Kind::Text | Kind::Image));
    match is_one || open_editor(view).is_some() {
        true if elevated() => Applies::Because("external.elevated"),
        true => Applies::Yes,
        false => Applies::No,
    }
}

/// With a text that can be changed.
fn open_editor(view: &View) -> Option<Rc<EditorPage>> {
    view.find_page(EditorPage::is_editable)
}

fn edit(view: &Rc<View>, here: &Here, way: Way) {
    if let Some(page) = open_editor(view) {
        return match way {
            Way::Outside => page.go_outside(view),
            _ => view.go(Screen::Editor, "find"),
        };
    }
    let Some(clip) = here.clips.first().map(|clip| clip.id) else {
        return;
    };
    // It has a text that could not be saved, or the clip is open in another program.
    let kept = view.find_page::<EditorPage>(|page| page.is_about(clip));
    if let Some(page) = kept.filter(|page| !page.is_unsaved()) {
        return page.open(view, way);
    }
    look_up(
        view,
        move |store| Found::read(store, clip),
        move |view, found| {
            let kept =
                view.find_page(|page: &EditorPage| page.is_about(clip) && page.holds(&found));
            let page = kept.unwrap_or_else(|| Rc::new(EditorPage::new(found, view.lang())));
            page.open(view, way);
        },
    );
}

/// The older clip is on the left.
fn compare(view: &Rc<View>, here: &Here) {
    let (lang, mut clips) = (view.lang(), here.clips.clone());
    clips.sort_by_key(|clip| clip.used_at);
    look_up(
        view,
        move |store| {
            let mut sides = Vec::new();
            for clip in clips {
                let Some(text) = text(store, clip.id)? else {
                    return Ok(None);
                };
                let at = clip.used_at;
                sides.push(Side {
                    name: (clip.title).unwrap_or_else(|| lang.moment(at, utc_offset_minutes(at))),
                    is_code: is_code(&clip.preview),
                    text,
                });
            }
            Ok(sides.try_into().ok())
        },
        |view, sides: [Side; 2]| {
            view.go_with(Screen::Compare, Rc::new(ComparePage::new(sides)));
        },
    );
}

fn with_text(view: &View, here: &Here, then: impl FnOnce(&Rc<View>, String) + Send + 'static) {
    if let Some(clip) = here.clips.first().map(|clip| clip.id) {
        look_up(view, move |store| text(store, clip), then);
    }
}

fn text(store: &Store, clip: ClipId) -> Result<Option<String>, Error> {
    let formats = store.formats(clip)?;
    let text = formats.into_iter().find(|f| f.name == "text/plain");
    Ok(text.map(|format| into_text(format.data)))
}

/// Reads what a command needs of its clips, and goes on if the person is still at the list. `None` says
/// that a clip is gone.
fn look_up<T: Send + 'static>(
    view: &View,
    work: impl FnOnce(&Store) -> Result<Option<T>, Error> + Send + 'static,
    then: impl FnOnce(&Rc<View>, T) + Send + 'static,
) {
    view.send(Job::Read(Box::new(move |store| {
        let found = store.map(work);
        Box::new(move |view| match found {
            _ if !view.is_open() || view.shown() != Screen::Clips => {}
            Some(Ok(Some(found))) => then(view, found),
            Some(Ok(None)) => view.tell(Cause::NotDone, GONE),
            Some(Err(e)) => view.tell(Cause::NotDone, &sentence(&e.to_string())),
            // The person has heard that the history is not open.
            None => {}
        })
    })));
}
