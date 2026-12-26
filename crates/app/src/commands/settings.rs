use super::{Command, always};
use crate::Screen;
use crate::data_folder::HISTORY;
use crate::help;
use crate::lang::Lang;
use crate::notice_queue::Cause;
use crate::screens::commands::{answer, fitting};
use crate::screens::settings::{on_disk, refresh};
use crate::settings_file::{Plan, apply, export, read};
use crate::transfer_view::size;
use crate::view::{Call, View};
use crate::worker::Job;
use std::fmt::Display;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;

pub(super) const COMMANDS: &[Command] = &[
    Command {
        id: "settings",
        applies: always,
        run: |view, _| view.go(Screen::Settings, ""),
    },
    Command {
        id: "compact",
        applies: always,
        run: |view, _| compact(view),
    },
    Command {
        id: "export-settings",
        applies: always,
        run: |view, _| export_settings(view),
    },
    Command {
        id: "import-settings",
        applies: always,
        run: |view, _| import_settings(view),
    },
];

fn compact(view: &Rc<View>) {
    view.tell(Cause::Done, &view.lang().say("settings.compacting", &[]));
    let path = view.dir.join(HISTORY);
    view.send(Job::Compact(Box::new(move |_| {
        let bytes = on_disk(&path).unwrap_or(0);
        Box::new(move |view| {
            let lang = view.lang();
            let size = size(&lang, bytes);
            view.tell(
                Cause::Done,
                &lang.say("settings.compacted", &[("size", &size)]),
            );
            refresh(view);
        })
    })));
}

fn export_settings(view: &Rc<View>) {
    let settings = view.settings();
    with_file(view, Some("Hoardling settings.toml"), move |path| {
        let written = export(&settings, &path);
        Box::new(move |view| {
            let path = path.display().to_string();
            match written {
                Ok(()) => {
                    let done = view.lang().say("settings.exported", &[("path", &path)]);
                    view.tell(Cause::Done, &done);
                }
                Err(why) => view.tell(Cause::NotDone, &why),
            }
        })
    });
}

fn import_settings(view: &Rc<View>) {
    let settings = view.settings();
    with_file(view, None, move |path| {
        let plan = read(&path, &settings);
        Box::new(move |view| match plan {
            Ok(plan) => ask_about(view, plan),
            Err(why) => view.tell(Cause::NotDone, &why),
        })
    });
}

fn ask_about(view: &Rc<View>, plan: Plan) {
    let lang = view.lang();
    if plan.changes.is_empty() && plan.left_out.is_empty() && plan.unknown.is_empty() {
        return view.tell(Cause::Done, &lang.say("settings.nothing-new", &[]));
    }
    // All of it stands beside the yes, so that nobody agrees to something that is only in another row.
    let text = in_words(&plan, &lang);
    let mut rows = Vec::new();
    if !plan.changes.is_empty() {
        let yes = lang.count("settings.take-over", plan.changes.len() as u64, &[]);
        rows.push(answer("yes", &yes, &text));
    }
    rows.push(answer("no", &lang.say("settings.take-nothing", &[]), &text));
    let hint = help::entry("import-settings").map_or("", |entry| lang.label(entry));
    let plan = Arc::new(plan);
    view.choose(
        hint,
        move |typed| fitting(&rows, typed),
        move |view, id, _| {
            if id == "yes" {
                let plan = plan.clone();
                // The way back takes away what is said before it.
                view.later(move |view| take_over(view, &plan));
            }
            Ok(())
        },
    );
}

fn take_over(view: &Rc<View>, plan: &Plan) {
    let mut settings = view.settings();
    let skipped = apply(plan, &mut settings);
    if !view.change_settings(settings) {
        return;
    }
    let lang = view.lang();
    let taken = plan.changes.len() - skipped.len();
    let mut said = lang.count("settings.taken-over", taken as u64, &[]);
    if !skipped.is_empty() {
        let names: Vec<&str> = skipped.iter().map(|label| name(label, &lang)).collect();
        let stay = lang.say("settings.changed-since", &[("settings", &names.join(", "))]);
        said = format!("{said} {stay}");
    }
    view.tell(Cause::Done, &said);
}

fn in_words(plan: &Plan, lang: &Lang) -> String {
    let mut parts: Vec<String> = plan
        .note
        .into_iter()
        .map(|n| lang.english(n).into())
        .collect();
    parts.extend(plan.changes.iter().map(|change| {
        let label = name(change.label, lang);
        let line = format!("{label}: {} \u{2192} {}", change.old, change.new);
        match change.warning {
            Some(warning) => format!("{line}\n{}", lang.english(warning)),
            None => line,
        }
    }));
    if !plan.left_out.is_empty() {
        parts.push(lang.say("settings.not-taken", &[]));
        let lines = plan.left_out.iter();
        parts.extend(
            lines.map(|left| format!("{}: {}", name(left.label, lang), lang.english(left.why))),
        );
    }
    if !plan.unknown.is_empty() {
        let names = plan.unknown.join(", ");
        parts.push(lang.say("settings.not-known", &[("names", &names)]));
    }
    parts.join("\n\n")
}

/// The label in the chosen language. The plan has only the English one.
fn name<'a>(label: &'a str, lang: &'a Lang) -> &'a str {
    let entry = help::ALL.iter().find(|entry| entry.label == label);
    entry.map_or(label, |entry| lang.label(entry))
}

/// Asks for a file, or for a new one with this name. `work` runs on a thread of its own, since the drive
/// can be slow. Nothing happens while the person is being asked already.
fn with_file(
    view: &Rc<View>,
    new_name: Option<&str>,
    work: impl FnOnce(PathBuf) -> Call + Send + 'static,
) {
    let choosing = |view: &View, on| view.settings_screen.choosing.replace(on);
    if choosing(view, true) {
        return;
    }
    let post = view.post.clone();
    let finish = move |chosen| {
        let done: Call = match chosen {
            Ok(Some(path)) => work(path),
            Ok(None) => Box::new(|_| {}),
            Err(e) => not_chosen(e),
        };
        post(Box::new(move |view| {
            choosing(view, false);
            done(view);
        }));
    };
    let post = view.post.clone();
    let then = Box::new(move |chosen| {
        let thread = thread::Builder::new().name("settings file".into());
        if let Err(e) = thread.spawn(move || finish(chosen)) {
            post(Box::new(move |view| {
                choosing(view, false);
                not_chosen(e)(view);
            }));
        }
    });
    if let Err(e) = view.platform.choose_file(new_name, then) {
        choosing(view, false);
        not_chosen(e)(view);
    }
}

fn not_chosen(why: impl Display) -> Call {
    let why = why.to_string();
    Box::new(move |view| {
        view.tell(
            Cause::NotDone,
            &view.lang().say("settings.not-chosen", &[("why", &why)]),
        )
    })
}
