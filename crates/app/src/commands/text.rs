use super::{Command, Here, always};
use crate::Screen;
use crate::notice_queue::Cause;
use crate::palette::Applies;
use crate::recording::Recording;
use crate::screens::commands::answer;
use crate::screens::rules::RulesPage;
use crate::screens::text::TextPage;
use crate::view::View;
use crate::worker::Job;
use hoardling_core::clean::{Action, Cleaner, Rule};
use hoardling_core::transform::{SplitError, guid, split_lines, split_pattern, timestamp};
use hoardling_core::{App, ClipId, Kind, Row};
use std::rc::Rc;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

/// A tool opens the text tools with itself picked, so that its result is seen before it is used.
macro_rules! tools {
    ($($id:literal),*) => {
        [$(Command {
            id: concat!("text-", $id),
            applies: one_text,
            run: |view, here| {
                let page = TextPage::on(here.clone(), $id);
                view.go_with(Screen::Text, Rc::new(page));
            },
        }),*]
    };
}

const TOOLS: [Command; 29] = tools!(
    "upper",
    "lower",
    "title",
    "sentence",
    "camel",
    "snake",
    "kebab",
    "invert",
    "trim",
    "trim-lines",
    "collapse-spaces",
    "join-lines",
    "join-wrapped",
    "one-break",
    "two-breaks",
    "slug",
    "ascii",
    "forward-slashes",
    "back-slashes",
    "posix-path",
    "windows-path",
    "url-encode",
    "url-decode",
    "pretty-json",
    "minify-json",
    "base64-encode",
    "base64-decode",
    "sort-lines",
    "unique-lines"
);

const OTHERS: [Command; 6] = [
    // The rules have no commands of their own beyond this one.
    Command {
        id: "rule-test",
        applies: always,
        run: |view, here| {
            let page: Rc<RulesPage> = view.find_page(|_| true).unwrap_or_default();
            page.about(here.clone());
            view.go_with(Screen::Rules, page);
        },
    },
    Command {
        id: "text-strip-trackers",
        applies: one_text,
        run: |view, here| with_text(view, here, strip_trackers),
    },
    Command {
        id: "text-split-lines",
        applies: one_text,
        run: |view, here| {
            with_text(view, here, |view, from, text| {
                if let Err(e) = split(view, from, split_lines(&text)) {
                    view.tell(Cause::NotDone, &e);
                }
            });
        },
    },
    Command {
        id: "text-split-pattern",
        applies: one_text,
        run: |view, here| with_text(view, here, ask_for_pattern),
    },
    Command {
        id: "insert-guid",
        applies: always,
        run: |view, _| paste_text(view, guid()),
    },
    Command {
        id: "insert-timestamp",
        applies: always,
        run: |view, _| {
            let format = view.settings().timestamp_format;
            paste_text(view, stamp(&format, now_ms()));
        },
    },
];

pub(super) const COMMANDS: &[Command] = &{
    let mut all = [const { OTHERS[0] }; TOOLS.len() + OTHERS.len()];
    let mut at = 0;
    while at < all.len() {
        all[at] = match at < TOOLS.len() {
            true => TOOLS[at],
            false => OTHERS[at - TOOLS.len()],
        };
        at += 1;
    }
    all
};

fn one_text(_: &View, here: &Here) -> Applies {
    match &here.clips[..] {
        [row] if has_text(row) => Applies::Yes,
        _ => Applies::No,
    }
}

fn has_text(row: &Row) -> bool {
    !matches!(row.kind, Kind::Image | Kind::Files)
}

fn now_ms() -> i64 {
    UNIX_EPOCH.elapsed().map_or(0, |d| d.as_millis() as i64)
}

/// YYYY, MM, DD, HH, mm and ss stand for the parts of the local time.
fn stamp(format: &str, now: i64) -> String {
    let full = timestamp(now, hoardling_sys::utc_offset_minutes(now));
    let seconds = format!("{:02}", now.div_euclid(1000).rem_euclid(60));
    [
        ("YYYY", &full[..4]),
        ("MM", &full[5..7]),
        ("DD", &full[8..10]),
        ("HH", &full[11..13]),
        ("mm", &full[14..16]),
        ("ss", &seconds),
    ]
    .iter()
    .fold(format.into(), |made: String, (name, part)| {
        made.replace(name, part)
    })
}

/// The plain text of the one clip, once the history has given it.
fn with_text(view: &Rc<View>, here: &Here, then: fn(&Rc<View>, ClipId, String)) {
    let Some(id) = here.clips.first().map(|row| row.id) else {
        return;
    };
    view.send(Job::With(Box::new(move |store| {
        let formats = store.formats(id).unwrap_or_default();
        let plain = formats.into_iter().find(|f| f.name == "text/plain");
        let plain = plain.and_then(|f| String::from_utf8(f.data).ok());
        Box::new(move |view| match plain {
            Some(text) => then(view, id, text),
            None => view.tell(
                Cause::CommandRefused,
                &view.lang().say("text-tools.no-text", &[]),
            ),
        })
    })));
}

pub(crate) fn paste_text(view: &Rc<View>, text: String) {
    super::paste::paste_text(view, text);
}

/// New clips of texts made from the clip `from`, the first one on top. Nothing that the rules
/// leave out gets into the history.
pub(crate) fn add_clips(view: &Rc<View>, from: ClipId, texts: Vec<String>) {
    if texts.is_empty() {
        return;
    }
    let recording = Arc::new(Recording::new(&view.loaded(), view.lang()));
    view.send(Job::Make {
        from,
        texts,
        recording,
    });
}

fn strip_trackers(view: &Rc<View>, _: ClipId, text: String) {
    let rule = Rule {
        action: Action::StripTrackers,
        app: None,
    };
    match Cleaner::compile(&[rule]).0.clean(&text, &App::default()) {
        Ok(cleaned) => paste_text(view, cleaned.unwrap_or(text)),
        Err(_) => view.tell(Cause::NotDone, &view.lang().say("text-tools.slow", &[])),
    }
}

/// Makes a clip of each part. With the reason if the text cannot be split.
fn split(
    view: &Rc<View>,
    from: ClipId,
    parts: Result<Vec<&str>, SplitError>,
) -> Result<(), String> {
    let parts = parts.map_err(|e| {
        let why = e.to_string();
        let lang = view.lang();
        lang.say("text-tools.not-split", &[("why", &lang.english(&why))])
    })?;
    add_clips(view, from, parts.into_iter().map(String::from).collect());
    Ok(())
}

fn ask_for_pattern(view: &Rc<View>, from: ClipId, text: String) {
    let lang = view.lang();
    let label = lang.say("text-tools.split-here", &[]);
    view.choose(
        &lang.say("text-tools.split-by", &[]),
        move |typed| match typed.is_empty() {
            true => Vec::new(),
            false => vec![answer("split", &label, "")],
        },
        move |view, _, pattern| split(view, from, split_pattern(&text, pattern)),
    );
}
