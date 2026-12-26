// The app is built without an edition of the Slint language, and so are its screens here. Slint warns
// about that with a deprecated constant.
#![allow(deprecated)]

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use changes::ChangeRows;
use hoardling::edit_view::{Comparison, NoRows, Row, Rows, comparison};
use hoardling::lang::Lang;
use hoardling::scripts::{Listed, Report, Said, Scripts, Switches, Use};
use hoardling_core::compare::Change;
use hoardling_core::script::{Outcome, ScriptClip};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery, mock_elapsed_time};
use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, Model, ModelRc, PhysicalSize, PlatformError, Rgb8Pixel,
    SharedString, VecModel,
};

slint::slint! {
    import { Theme } from "../../ui/ui/theme.slint";
    import { Descriptions, Help } from "../../ui/ui/describe.slint";
    import { ScriptChange, ScriptList, ScriptRow, ScriptWords, ScriptsScreen } from "../../ui/ui/scripts.slint";
    import { ChangeKind, ChangeLine, ChangeRow } from "../../ui/ui/changes.slint";

    export { ChangeKind, ChangeLine, ChangeRow, Help, ScriptChange, ScriptList, ScriptRow, ScriptWords, Theme }

    export component Frame inherits Window {
        out property <bool> previewing: ScriptList.previewing;
        out property <bool> can-run: ScriptList.can-run;
        out property <bool> can-edit: ScriptList.can-edit;
        out property <bool> can-switch: ScriptList.can-switch;
        callback escaped();

        public function open() { screen.open(); }

        preferred-width: 720px;
        preferred-height: 360px;
        background: Theme.surface;
        default-font-size: Theme.body;

        Descriptions {
            FocusScope {
                focus-on-click: false;
                focus-on-tab-navigation: false;
                key-pressed(event) => {
                    if event.text == Key.Escape {
                        root.escaped();
                        return accept;
                    }
                    return reject;
                }

                screen := ScriptsScreen { }
            }
        }
    }
}

// The rows of the comparison, as the comparison screen makes them.
#[allow(dead_code)]
mod changes {
    use std::sync::Arc;

    use hoardling::direction::is_rtl;
    use hoardling::edit_view::{Row, Rows, folded_sentence};
    use hoardling::lang::Lang;
    use hoardling_core::compare::{Change, compare};
    use slint::{Model, ModelTracker, StyledText};
    use unicode_segmentation::UnicodeSegmentation;

    use super::{ChangeKind, ChangeLine, ChangeRow};

    include!("../src/screens/changes_desk.rs");
}

// What the feature task copies from here on: how the global is filled and what each callback does.

struct App {
    lang: Lang,
    language: String,
    scripts: Scripts,
    folder: std::path::PathBuf,
    /// What the settings allow. The names of the scripts that are off are in `off`.
    switches: Switches<'static>,
    off: Vec<String>,
    /// The clips of the store by their id, and which of them is selected.
    clips: HashMap<u32, ScriptClip>,
    selected: Option<u32>,
    /// The selected clip has other formats than its text, and it is a picture.
    formatted: bool,
    picture: bool,
    /// The selected clip holds copied files.
    files: bool,
    /// The line that the store keeps of a clip without text, such as "Image 640x480".
    previews: HashMap<u32, String>,
    /// Deleted clips, which can be brought back.
    deleted: Vec<(u32, ScriptClip)>,
    /// How the last run of a script ended, what it told, and the file as it was then.
    last: HashMap<String, Ended>,
    /// The file of each script that is listed.
    paths: HashMap<String, std::path::PathBuf>,
    /// The settings that a notice asked to open.
    opened: Vec<&'static str>,
    /// The script thread has a run that it has not answered. With `slow` the test answers it.
    running: Option<Run>,
    slow: bool,
    /// A run that waits for a yes.
    pending: Option<Pending>,
}

type Stamp = Option<(u64, std::time::SystemTime)>;

#[derive(Clone)]
struct Ended {
    /// The key of the word on the row, empty if only `said` counts.
    result: &'static str,
    said: Option<Report>,
    file: Stamp,
}

/// A script and what it was given.
struct Run {
    name: String,
    id: u32,
    given: ScriptClip,
    formatted: bool,
    picture: bool,
    files: bool,
}

struct Pending {
    run: Run,
    /// `None` drops the clip.
    becomes: Option<ScriptClip>,
}

fn stamp(path: Option<&std::path::PathBuf>) -> Stamp {
    let file = std::fs::metadata(path?).ok()?;
    Some((file.len(), file.modified().ok()?))
}

/// The longest text of a clip that the question shows.
const SHOWN: usize = 4000;

fn help(label: String, description: String) -> Help {
    Help {
        label: label.into(),
        description: description.into(),
        cost: "".into(),
    }
}

fn words(lang: &Lang) -> ScriptWords {
    let say = |key: &str| SharedString::from(lang.say(key, &[]));
    ScriptWords {
        list: say("scripts.list"),
        empty: say("scripts.empty"),
        off: say("scripts.off"),
        run: say("scripts.run"),
        edit: say("scripts.edit"),
        now: say("scripts.now"),
        after: say("scripts.after"),
        change: say("scripts.change"),
        switched_off: say("scripts.switched-off"),
    }
}

impl App {
    fn say(&self, key: &str) -> String {
        self.lang.say(key, &[])
    }

    fn row(&mut self, listed: Listed) -> ScriptRow {
        let programs = self.switches.outside_programs && !self.switches.elevated;
        let (used, runs) = match listed.used {
            Some(Use::Copy) => ("copy", "copy"),
            Some(Use::Paste) => ("paste", "paste"),
            Some(Use::Demand) if programs => ("demand", "demand-programs"),
            Some(Use::Demand) => ("demand", "demand"),
            None => ("unknown", "unknown"),
        };
        let problem = listed.problem.map(|fault| fault.sentence(&self.lang));
        // An edited file is another script, so what the last run ended in says nothing of it.
        let now = stamp(Some(&listed.path));
        if self.last.get(&listed.name).is_some_and(|e| e.file != now) {
            self.last.remove(&listed.name);
        }
        let ended = self.last.get(&listed.name);
        let said = ended.and_then(|e| e.said.as_ref());
        let said = said.map_or_else(String::new, |report| report.sentence(&self.lang));
        let failed = ended.is_some_and(|e| e.result == "failed");
        let mut result = ended.map(|e| e.result).unwrap_or_default();
        if self.running.as_ref().is_some_and(|r| r.name == listed.name) {
            result = "running";
        }
        let result = match result {
            "" => String::new(),
            key => self.say(&format!("scripts.result.{key}")),
        };
        let cannot_run = problem.is_some().then(|| self.say("scripts.cannot-run"));
        self.paths.insert(listed.name.clone(), listed.path);
        ScriptRow {
            help: help(listed.name, self.say(&format!("scripts.runs.{runs}"))),
            used: self.say(&format!("scripts.use.{used}")).into(),
            state: cannot_run.clone().unwrap_or_default().into(),
            result: result.into(),
            wrong: cannot_run.is_some() || failed,
            on: listed.on,
            can_run: self.switches.scripts
                && self.selected.is_some()
                && listed.on
                && problem.is_none()
                && listed.used == Some(Use::Demand),
            problem: problem.unwrap_or(said).into(),
        }
    }

    fn rows(&mut self) -> Result<Vec<ScriptRow>, Said> {
        let listed = self.scripts.list(Instant::now(), &self.off)?;
        Ok(listed.into_iter().map(|listed| self.row(listed)).collect())
    }

    fn clip_name(&self, id: u32, clip: &ScriptClip) -> String {
        [&clip.title, &clip.text]
            .into_iter()
            .flatten()
            .filter_map(|text| text.lines().find(|line| !line.trim().is_empty()))
            .map(|line| line.chars().take(40).collect::<String>())
            .next()
            .or_else(|| self.previews.get(&id).cloned())
            .unwrap_or_else(|| self.say("scripts.without-text"))
    }

    /// The line that names the selected clip.
    fn selected_clip(&self) -> String {
        let Some(clip) = self.selected.and_then(|id| self.clips.get(&id)) else {
            return self.say("scripts.no-clip");
        };
        let name = self.clip_name(self.selected.unwrap_or_default(), clip);
        self.lang.say("scripts.selected", &[("name", &name)])
    }

    /// What the settings and the process allow, in words.
    fn notice(&self) -> String {
        if !self.switches.scripts {
            String::new()
        } else if self.switches.elevated {
            self.say("scripts.elevated")
        } else if !self.switches.outside_programs {
            self.say("scripts.no-programs")
        } else {
            String::new()
        }
    }
}

/// Changes the rows in place, so that the focus stays. The marked script keeps the mark.
/// The line under the list is left with why the folder could not be read, or empty.
fn refill(frame: &Frame, app: &mut App, model: &VecModel<ScriptRow>) {
    let list = frame.global::<ScriptList>();
    let marked = model.row_data(list.get_current() as usize);
    list.set_off(!app.switches.scripts);
    list.set_notice(app.notice().into());
    list.set_notice_opens(app.switches.scripts && !app.switches.elevated);
    list.set_selected(app.selected_clip().into());
    match app.rows() {
        Ok(rows) => {
            let current = marked.and_then(|marked| {
                rows.iter()
                    .position(|row| row.help.label == marked.help.label)
            });
            model.set_vec(rows);
            list.set_current(current.map_or(0, |at| at as i32));
            list.set_message("".into());
        }
        Err(why) => list.set_message(why.sentence(&app.lang).into()),
    }
}

fn shown(app: &App, text: Option<&str>) -> String {
    let text = text.unwrap_or_default();
    if text.is_empty() {
        return app.say("scripts.nothing");
    }
    match text.char_indices().nth(SHOWN) {
        Some((end, _)) => format!("{}\u{2026}", &text[..end]),
        None => text.into(),
    }
}

/// What is said of two texts that have too many lines to compare.
fn too_many(app: &App, old: &str, new: &str) -> String {
    let (from, to) = (old.lines().count() as u64, new.lines().count() as u64);
    if old.is_empty() {
        app.lang.count("scripts.text-new-long", to, &[])
    } else if new.is_empty() {
        app.say("scripts.text-removed")
    } else if from == to {
        app.lang.count("scripts.too-many-same", to, &[])
    } else if from == 1 {
        app.lang.count("scripts.too-many-from-one", to, &[])
    } else {
        let from = app.lang.number(from);
        app.lang
            .count("scripts.too-many-lines", to, &[("from", &from)])
    }
}

/// A line that differs is not shown from its start or to its end.
fn cut_short(rows: &Rows) -> bool {
    (0..rows.len()).any(|at| {
        matches!(
            rows.row(at, None),
            Some(Row::Line { change, cut_start, cut_end, .. })
                if change != Change::Same && (cut_start || cut_end)
        )
    })
}

/// Starts a script on a copy of the selected clip. One at a time.
fn run(frame: &Frame, app: &mut App, model: &VecModel<ScriptRow>, name: &str) {
    let Some(id) = app.selected else { return };
    let Some(given) = app.clips.get(&id).cloned() else {
        return;
    };
    if app.running.is_some() {
        return;
    }
    app.last.remove(name);
    app.running = Some(Run {
        name: name.into(),
        id,
        given,
        formatted: app.formatted,
        picture: app.picture,
        files: app.files,
    });
    refill(frame, app, model);
    if !app.slow {
        answer(frame, app, model);
    }
}

/// The screen was left, so neither an open question nor a run that has not answered is kept.
fn leave(frame: &Frame, app: &mut App) {
    app.running = None;
    app.pending = None;
    close_question(frame);
}

fn close_question(frame: &Frame) {
    let list = frame.global::<ScriptList>();
    list.set_preview("".into());
    list.set_changes(ModelRc::default());
    list.set_lost(ModelRc::default());
    list.set_says(ModelRc::default());
    list.set_line_changes(ModelRc::default());
    list.set_lines(ModelRc::default());
}

/// The answer of the script thread. Asks before anything changes.
fn answer(frame: &Frame, app: &mut App, model: &VecModel<ScriptRow>) {
    let list = frame.global::<ScriptList>();
    let Some(run) = app.running.take() else {
        return;
    };
    let name = run.name.clone();
    let programs = |_: &str, _: &str| Err("the program could not be started".to_string());
    let switches = Switches {
        off: &app.off,
        ..app.switches
    };
    let ran = app
        .scripts
        .on_demand(&name, run.given.clone(), switches, &programs, &Instant::now);
    let named = |app: &App, key: &str| app.lang.say(key, &[("name", &name)]);
    let asked = app.clip_name(run.id, &run.given);
    let asked = app.lang.say("scripts.asked", &[("name", &asked)]);
    let mut changes = Vec::new();
    let mut lines = None;
    let mut lost = Vec::new();
    let mut says = Vec::new();
    let mut heading = String::new();
    let mut apply = ("scripts.apply", "scripts.apply-text");
    let mut drops = false;
    let mut unseen = false;
    // An error stands on the row, so the line under the list does not say it again.
    let mut message = String::new();
    let mut ended = None;
    if ran.failed || ran.error.is_some() {
        ended = Some("failed");
    } else {
        match ran.outcome {
            Outcome::Skip => {
                drops = true;
                apply = ("scripts.apply-drop", "scripts.apply-drop-text");
                heading = named(app, "scripts.would-drop");
                app.pending = Some(Pending { run, becomes: None });
            }
            Outcome::Keep(mut changed) => {
                let text = |clip: &ScriptClip| clip.text.clone().unwrap_or_default();
                let (old, new) = (text(&run.given), text(&changed));
                // No text and an empty one look the same here, and a picture must not become the
                // second for it.
                if old == new {
                    changed.text = run.given.text.clone();
                }
                for (what, before, after) in [
                    ("scripts.what-title", &run.given.title, &changed.title),
                    ("scripts.what-group", &run.given.group, &changed.group),
                ] {
                    if before.as_deref().unwrap_or_default() != after.as_deref().unwrap_or_default()
                    {
                        let trimmed =
                            |v: &Option<String>| v.as_deref().unwrap_or_default().trim().to_owned();
                        if trimmed(before) == trimmed(after) {
                            let values = [("what", app.say(what))];
                            let values = [("what", values[0].1.as_str())];
                            says.push(app.lang.say("scripts.blanks", &values));
                        }
                        changes.push(ScriptChange {
                            what: app.say(what).into(),
                            before: shown(app, before.as_deref()).into(),
                            after: shown(app, after.as_deref()).into(),
                        });
                    }
                }
                if old != new {
                    if run.picture {
                        unseen = true;
                        lost.push(app.say("scripts.picture-removed"));
                    }
                    // What is in a clip without text goes too, and that is not its formatting.
                    let gone =
                        run.files || run.formatted && run.given.text.is_none() && !run.picture;
                    if gone {
                        unseen = true;
                        lost.push(app.say("scripts.files-removed"));
                    }
                    if new.is_empty() {
                        unseen = true;
                        lost.push(app.say("scripts.nothing-left"));
                    } else if run.formatted && !run.picture && !gone {
                        lost.push(app.say("scripts.formatting-lost"));
                    }
                    match comparison(Some(&old), Some(&new)) {
                        Comparison::Rows(rows) => {
                            if old.is_empty() {
                                says.push(app.say("scripts.text-new"));
                            } else if new.is_empty() {
                                says.push(app.say("scripts.text-removed"));
                            }
                            if cut_short(&rows) {
                                says.push(app.say("scripts.long-line"));
                            }
                            let rows =
                                ChangeRows::new(rows, Arc::new(Lang::new(&app.language, &[])));
                            says.extend(rows.note());
                            lines = Some(rows);
                        }
                        // The texts differ, so no line shows it: the answer must not look safe.
                        Comparison::NoRows(why) => {
                            unseen = true;
                            says.push(match why {
                                NoRows::SameLines => app.say("scripts.line-endings"),
                                NoRows::TooManyLines => too_many(app, &old, &new),
                                why => why.sentence(&app.lang),
                            });
                        }
                    }
                }
                for (what, before, after) in [
                    ("scripts.title-removed", &run.given.title, &changed.title),
                    ("scripts.group-removed", &run.given.group, &changed.group),
                ] {
                    let empty = |v: &Option<String>| v.as_deref().unwrap_or_default().is_empty();
                    if !empty(before) && empty(after) {
                        lost.push(app.say(what));
                    }
                }
                if old == new && changes.is_empty() {
                    message = named(app, "scripts.no-change");
                    ended = Some("unchanged");
                } else {
                    heading = named(app, "scripts.would-change");
                    app.pending = Some(Pending {
                        run,
                        becomes: Some(changed),
                    });
                }
            }
        }
    }
    if let Some(result) = ended {
        let file = stamp(app.paths.get(&name));
        let said = ran.error.clone();
        app.last.insert(name.clone(), Ended { result, said, file });
    }
    refill(frame, app, model);
    // A script whose file is gone has no row that could say what happened.
    if let Some(report) = &ran.error
        && !model.iter().any(|row| row.help.label == name.as_str())
    {
        message = report.sentence(&app.lang);
    }
    if !message.is_empty() {
        list.set_message(message.into());
    }
    list.set_unseen(unseen);
    list.set_asked(asked.into());
    let lost: Vec<SharedString> = lost.into_iter().map(Into::into).collect();
    list.set_lost(ModelRc::new(VecModel::from(lost)));
    list.set_drops(drops);
    list.set_apply_help(help(app.say(apply.0), app.say(apply.1)));
    list.set_changes(ModelRc::new(VecModel::from(changes)));
    let says: Vec<SharedString> = says.into_iter().map(Into::into).collect();
    list.set_says(ModelRc::new(VecModel::from(says)));
    let firsts = lines.as_ref().map(|rows| rows.firsts().to_vec());
    list.set_line_changes(ModelRc::new(VecModel::from(firsts.unwrap_or_default())));
    list.set_lines(lines.map_or_else(ModelRc::default, ModelRc::new));
    list.set_preview(heading.into());
}

/// Answers the question. Only the clip that was asked about is changed, and only as it was then.
fn finish(frame: &Frame, app: &mut App, model: &VecModel<ScriptRow>, yes: bool) {
    let list = frame.global::<ScriptList>();
    close_question(frame);
    let Some(Pending { run, becomes }) = app.pending.take() else {
        return;
    };
    let mut message = String::new();
    let result = if !yes {
        "kept"
    } else if app.clips.get(&run.id) != Some(&run.given) {
        message = app.say(if app.clips.contains_key(&run.id) {
            "scripts.meanwhile"
        } else {
            "scripts.deleted-meanwhile"
        });
        ""
    } else if let Some(clip) = becomes {
        // The other formats would no longer say what the text says.
        if clip.text != run.given.text && app.selected == Some(run.id) {
            (app.formatted, app.picture, app.files) = (false, false, false);
        }
        app.clips.insert(run.id, clip);
        "changed"
    } else {
        app.clips.remove(&run.id);
        app.deleted.push((run.id, run.given));
        app.selected = app.selected.filter(|id| *id != run.id);
        "dropped"
    };
    let file = stamp(app.paths.get(&run.name));
    let said = None;
    app.last.insert(run.name, Ended { result, said, file });
    refill(frame, app, model);
    if !message.is_empty() {
        list.set_message(message.into());
    }
}

/// The script that the example button writes.
const EXAMPLE: &str = r#"// use: demand
// Leaves out the spaces and empty lines at the end.
if clip.text != () && clip.text.bytes <= 65536 {
    clip.text = replace(clip.text, "\\s+$", "");
}
"#;

fn connect(frame: &Frame, app: &Rc<RefCell<App>>, model: &Rc<VecModel<ScriptRow>>) {
    let list = frame.global::<ScriptList>();
    {
        let app = app.borrow();
        let say = |key: &str| app.say(key);
        list.set_words(words(&app.lang));
        list.set_folder_help(help(say("scripts.folder"), say("scripts.folder-text")));
        list.set_example_help(help(say("scripts.example"), say("scripts.example-text")));
        list.set_lines_help(help(say("scripts.what-text"), String::new()));
        list.set_discard_help(help(say("scripts.discard"), say("scripts.discard-text")));
        let entry = hoardling::help::entry("scripts").unwrap();
        list.set_switch_help(help(
            app.lang.label(entry).into(),
            app.lang.text(entry).into(),
        ));
    }
    list.set_rows(model.clone().into());
    refill(frame, &mut app.borrow_mut(), model);

    let (weak, a, m) = (frame.as_weak(), app.clone(), model.clone());
    list.on_run(move |name| run(&weak.unwrap(), &mut a.borrow_mut(), &m, &name));
    let (weak, a, m) = (frame.as_weak(), app.clone(), model.clone());
    list.on_apply(move || finish(&weak.unwrap(), &mut a.borrow_mut(), &m, true));
    let (weak, a, m) = (frame.as_weak(), app.clone(), model.clone());
    list.on_discard(move || finish(&weak.unwrap(), &mut a.borrow_mut(), &m, false));
    let (weak, a, m) = (frame.as_weak(), app.clone(), model.clone());
    list.on_switch(move |name, on| {
        let mut app = a.borrow_mut();
        app.off.retain(|off| off != name.as_str());
        if !on {
            app.off.push(name.into());
        }
        refill(&weak.unwrap(), &mut app, &m);
    });
    let a = app.clone();
    list.on_open_setting(move || a.borrow_mut().opened.push("outside-programs"));
    let (weak, a, m) = (frame.as_weak(), app.clone(), model.clone());
    list.on_turn_on(move || {
        let mut app = a.borrow_mut();
        app.switches.scripts = true;
        refill(&weak.unwrap(), &mut app, &m);
    });
    let (weak, a, m) = (frame.as_weak(), app.clone(), model.clone());
    list.on_add_example(move || {
        let mut app = a.borrow_mut();
        let file = app.folder.join("trim.rhai");
        // One that was saved a moment ago is not written over.
        let written = std::fs::create_dir_all(&app.folder)
            .and_then(|()| std::fs::File::create_new(file))
            .and_then(|mut file| file.write_all(EXAMPLE.as_bytes()));
        let frame = weak.unwrap();
        refill(&frame, &mut app, &m);
        if let Err(error) = written {
            let error = error.to_string();
            let said = app.lang.say("scripts.example-failed", &[("error", &error)]);
            frame.global::<ScriptList>().set_message(said.into());
        }
    });
}

// What the tests and the pictures need.

const FILES: [(&str, &str); 5] = [
    (
        "10-drop-passwords.rhai",
        "// use: copy\nif clip.app == \"KeePassXC.exe\" { skip(); }\n",
    ),
    (
        "20-clean-links.rhai",
        "// use: copy\nif clip.text != () {\n    clip.text = replace(clip.text, \"[?&]utm_[a-z_]+=[^&#]*\", \"\");\n}\n",
    ),
    (
        "quote for mail.rhai",
        "// use: demand\nif clip.text != () {\n    clip.text = \"> \" + replace(clip.text, \"\\n\", \"\\n> \");\n}\n",
    ),
    (
        "sort lines.rhai",
        "// use: demand\nclip.text = run(\"sort\", clip.text);\n",
    ),
    (
        "tidy code.rhai",
        "// use: paste\nif clip.text != () {\n    clip.text = replace(clip.text, \"\\\\s+$\", \"\"\n}\n",
    ),
];

const CLIP: &str = "Could we move Thursday's call to 14:00?\nThe room is taken until then.\nMira";

struct Fixture {
    frame: Frame,
    app: Rc<RefCell<App>>,
    model: Rc<VecModel<ScriptRow>>,
    asked: Rc<RefCell<Vec<String>>>,
    folder: tempfile::TempDir,
}

fn write(folder: &Path, files: &[(&str, &str)]) {
    std::fs::create_dir_all(folder.join("scripts")).unwrap();
    for (name, text) in files {
        std::fs::write(folder.join("scripts").join(name), text).unwrap();
    }
}

impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        i_slint_backend_testing::init_no_event_loop();
        Self::on_this_platform("en", files, true)
    }

    fn on_this_platform(language: &str, files: &[(&str, &str)], on: bool) -> Self {
        let folder = tempfile::tempdir().unwrap();
        if !files.is_empty() {
            write(folder.path(), files);
        }
        let frame = Frame::new().unwrap();
        let app = Rc::new(RefCell::new(App {
            lang: Lang::new(language, &[]),
            language: language.into(),
            scripts: Scripts::new(folder.path()),
            folder: folder.path().join("scripts"),
            switches: Switches {
                scripts: on,
                outside_programs: false,
                elevated: false,
                off: &[],
            },
            off: Vec::new(),
            clips: HashMap::from([(
                1,
                ScriptClip {
                    text: Some(CLIP.into()),
                    app: None,
                    title: None,
                    group: None,
                },
            )]),
            selected: Some(1),
            formatted: false,
            picture: false,
            files: false,
            previews: HashMap::new(),
            deleted: Vec::new(),
            last: HashMap::new(),
            paths: HashMap::new(),
            running: None,
            slow: false,
            pending: None,
            opened: Vec::new(),
        }));
        let model = Rc::new(VecModel::default());
        connect(&frame, &app, &model);
        let asked = Rc::new(RefCell::new(Vec::new()));
        let list = frame.global::<ScriptList>();
        let log = asked.clone();
        let paths = app.clone();
        list.on_edit(move |name| {
            let paths = &paths.borrow().paths;
            let file = paths.get(name.as_str()).and_then(|path| path.file_name());
            let file = file.unwrap_or_default().to_string_lossy();
            log.borrow_mut().push(format!("edit {file}"))
        });
        let log = asked.clone();
        list.on_open_folder(move || log.borrow_mut().push("folder".into()));
        let log = asked.clone();
        frame.on_escaped(move || log.borrow_mut().push("escaped".into()));
        frame.show().unwrap();
        let fixture = Fixture {
            frame,
            app,
            model,
            asked,
            folder,
        };
        fixture.send(WindowEvent::WindowActiveChanged(true));
        fixture.frame.invoke_open();
        fixture.settle();
        fixture
    }

    fn clip(&self) -> ScriptClip {
        self.app.borrow().clips[&1].clone()
    }

    fn set_text(&self, text: impl Into<String>) {
        let mut app = self.app.borrow_mut();
        app.clips.get_mut(&1).unwrap().text = Some(text.into());
    }

    /// Longer than the pause in which nothing answers what has only just appeared.
    fn settle(&self) {
        wait(1);
        wait(600);
        wait(1);
    }

    fn refill(&self) {
        refill(&self.frame, &mut self.app.borrow_mut(), &self.model);
        self.settle();
    }

    fn list(&self) -> ScriptList<'_> {
        self.frame.global::<ScriptList>()
    }

    fn send(&self, event: WindowEvent) {
        self.frame.window().dispatch_event(event);
        wait(2);
    }

    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.send(WindowEvent::KeyPressed { text: text.clone() });
        self.send(WindowEvent::KeyReleased { text });
        self.settle();
    }

    fn click(&self, element: &ElementHandle) {
        let (at, size) = (element.absolute_position(), element.size());
        let position = LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
        let button = PointerEventButton::Left;
        self.send(WindowEvent::PointerMoved { position });
        self.send(WindowEvent::PointerPressed { position, button });
        self.send(WindowEvent::PointerReleased { position, button });
        self.settle();
    }

    fn find(&self, label: &str) -> Option<ElementHandle> {
        ElementHandle::find_by_accessible_label(&self.frame, label).next()
    }

    fn switch(&self, name: &str) -> ElementHandle {
        ElementHandle::find_by_accessible_label(&self.frame, name)
            .find(|found| found.accessible_role() == Some(AccessibleRole::Switch))
            .unwrap()
    }

    fn rows_in_view(&self) -> Vec<ElementHandle> {
        ElementQuery::from_root(&self.frame)
            .match_accessible_role(AccessibleRole::ListItem)
            .find_all()
    }

    fn marked(&self) -> ScriptRow {
        self.model
            .row_data(self.list().get_current() as usize)
            .unwrap()
    }

    fn go_to(&self, name: &str) {
        let at = self.model.iter().position(|row| row.help.label == name);
        self.press(Key::Home);
        for _ in 0..at.unwrap() {
            self.press(Key::DownArrow);
        }
        assert_eq!(self.marked().help.label, name);
    }
}

fn wait(millis: u64) {
    mock_elapsed_time(Duration::from_millis(millis));
}

#[test]
fn a_script_is_switched_off_alone_and_keeps_that_while_all_are_off() {
    let fixture = Fixture::new(&FILES);
    fixture.go_to("quote for mail");
    fixture.press(" ");
    assert!(!fixture.marked().on && !fixture.marked().can_run);
    assert_eq!(fixture.app.borrow().off, ["quote for mail"]);
    fixture.press(Key::Return);
    assert!(!fixture.frame.get_previewing());

    fixture.app.borrow_mut().switches.scripts = false;
    fixture.refill();
    assert!(!fixture.frame.get_can_switch());
    fixture.press(" ");
    let switch = fixture.switch("quote for mail");
    switch.invoke_accessible_default_action();
    wait(1);
    assert_eq!(fixture.app.borrow().off, ["quote for mail"]);
    assert_eq!(switch.accessible_enabled(), Some(false));

    fixture.app.borrow_mut().switches.scripts = true;
    fixture.refill();
    let switch = fixture.switch("quote for mail");
    assert_eq!(switch.accessible_checked(), Some(false));
    fixture.click(&switch);
    assert!(fixture.marked().on);
    assert!(fixture.app.borrow().off.is_empty());
}

#[test]
fn a_script_that_cannot_be_read_still_has_a_switch() {
    let fixture = Fixture::new(&FILES);
    let switch = fixture.switch("tidy code");
    fixture.click(&switch);
    assert_eq!(fixture.app.borrow().off, ["tidy code"]);
    assert_eq!(fixture.marked().state, "cannot run");
}

#[test]
fn a_run_asks_before_it_changes_the_clip() {
    let fixture = Fixture::new(&FILES);
    fixture.go_to("quote for mail");
    assert!(fixture.frame.get_can_run());
    fixture.press(Key::Return);
    assert!(fixture.frame.get_previewing());
    let spoken: Vec<_> = fixture
        .list()
        .get_lines()
        .iter()
        .map(|r| r.spoken)
        .collect();
    assert!(spoken[0].starts_with("Changed: Could"), "{}", spoken[0]);
    assert!(spoken[0].contains("> Could"), "{}", spoken[0]);
    assert_eq!(fixture.list().get_changes().row_count(), 0);
    assert_eq!(fixture.clip().text.as_deref(), Some(CLIP));

    // The focus is on the answer that changes nothing.
    fixture.press(Key::Return);
    assert!(!fixture.frame.get_previewing());
    assert_eq!(fixture.clip().text.as_deref(), Some(CLIP));

    // And the list has the focus again.
    fixture.press(Key::Return);
    assert!(fixture.frame.get_previewing());
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert!(!fixture.frame.get_previewing());
    let text = fixture.clip().text.unwrap();
    assert!(text.starts_with("> Could"));
}

#[test]
fn escape_leaves_the_question_and_not_the_screen() {
    let fixture = Fixture::new(&FILES);
    fixture.go_to("quote for mail");
    fixture.press(Key::Return);
    fixture.press(Key::Escape);
    assert!(!fixture.frame.get_previewing());
    assert!(fixture.asked.borrow().is_empty());
    fixture.press(Key::Escape);
    assert_eq!(*fixture.asked.borrow(), ["escaped"]);
}

#[test]
fn a_failed_run_is_said_with_its_line_on_the_row() {
    let fixture = Fixture::new(&FILES);
    fixture.go_to("sort lines");
    fixture.press(Key::Return);
    assert!(!fixture.frame.get_previewing());
    let row = fixture.marked();
    assert_eq!(row.result, "failed");
    assert!(row.problem.contains("at line 2"), "{}", row.problem);
    assert!(row.problem.contains("Let scripts start programs"));

    // A file that cannot run says why, and cannot be run.
    fixture.go_to("tidy code");
    assert_eq!(fixture.marked().state, "cannot run");
    assert!(fixture.marked().problem.contains("mistake"));
    assert!(!fixture.frame.get_can_run());
}

#[test]
fn the_keyboard_and_the_mouse_edit_and_open_the_folder() {
    let fixture = Fixture::new(&FILES);
    fixture.send(WindowEvent::KeyPressed {
        text: Key::Shift.into(),
    });
    fixture.press(Key::Return);
    fixture.send(WindowEvent::KeyReleased {
        text: Key::Shift.into(),
    });
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(
        *fixture.asked.borrow(),
        ["edit 10-drop-passwords.rhai", "folder"]
    );

    let row = &fixture.rows_in_view()[1];
    let at = row.absolute_position();
    fixture.send(WindowEvent::PointerMoved {
        position: LogicalPosition::new(at.x + 80.0, at.y + 10.0),
    });
    let edit = fixture.find("Edit").unwrap();
    fixture.click(&edit);
    assert_eq!(
        fixture.asked.borrow().last().unwrap(),
        "edit 20-clean-links.rhai"
    );
}

#[test]
fn an_empty_list_offers_the_example() {
    let fixture = Fixture::new(&[]);
    assert!(
        fixture
            .find(&words(&fixture.app.borrow().lang).empty)
            .is_some()
    );
    fixture.press(Key::Return);
    assert_eq!(fixture.model.row_count(), 1);
    assert_eq!(fixture.marked().help.label, "trim");
    assert!(fixture.marked().can_run, "{}", fixture.marked().problem);
    assert!(fixture.folder.path().join("scripts/trim.rhai").exists());
}

#[test]
fn switched_off_scripts_say_so_and_offer_the_switch() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = Fixture::on_this_platform("en", &FILES, false);
    assert!(fixture.model.iter().all(|row| !row.can_run));
    let off = words(&fixture.app.borrow().lang).off;
    assert!(fixture.find(&off).is_some());
    let switch = ElementQuery::from_root(&fixture.frame)
        .match_accessible_role(AccessibleRole::Switch)
        .find_first()
        .unwrap();
    assert_eq!(switch.accessible_checked(), Some(false));
    switch.invoke_accessible_default_action();
    wait(2);
    assert!(fixture.find(&off).is_none());
    assert!(fixture.marked().can_run || fixture.marked().state.is_empty());
    assert!(
        fixture
            .list()
            .get_notice()
            .contains("Let scripts start programs")
    );
}

#[test]
fn a_screen_reader_gets_names_states_and_descriptions() {
    let fixture = Fixture::new(&FILES);
    let list = ElementQuery::from_root(&fixture.frame)
        .match_accessible_role(AccessibleRole::List)
        .find_first()
        .unwrap();
    assert_eq!(list.accessible_label().unwrap(), "Scripts");
    assert_eq!(list.accessible_item_count(), Some(5));
    let rows = fixture.rows_in_view();
    assert_eq!(
        rows[0].accessible_label().unwrap(),
        "10-drop-passwords, on copy"
    );
    assert_eq!(
        rows[0].accessible_description().unwrap(),
        "Runs on every copy."
    );
    assert_eq!(rows[0].accessible_item_selected(), Some(true));
}

#[test]
fn a_changed_model_keeps_the_focus_and_the_marked_script() {
    let fixture = Fixture::new(&FILES);
    fixture.go_to("sort lines");
    write(
        fixture.folder.path(),
        &[("00-first.rhai", "// use: copy\n")],
    );
    refill(
        &fixture.frame,
        &mut fixture.app.borrow_mut(),
        &fixture.model,
    );
    wait(2);
    assert_eq!(fixture.marked().help.label, "sort lines");
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.marked().help.label, "tidy code");
}

#[test]
fn the_keys_scroll_a_long_question() {
    let fixture = Fixture::new(&FILES);
    fixture.set_text(CLIP.repeat(30));
    fixture.go_to("quote for mail");
    fixture.press(Key::Return);
    let shown = || {
        let rows = fixture.rows_in_view();
        let at = |row: &ElementHandle| (row.accessible_label(), row.absolute_position().y);
        rows.iter().map(at).collect::<Vec<_>>()
    };
    let start = shown();
    fixture.press(Key::PageDown);
    assert_ne!(shown(), start);
    fixture.press(Key::PageUp);
    assert_eq!(shown(), start);
}

#[test]
fn the_notice_opens_the_setting_it_names() {
    let fixture = Fixture::new(&FILES);
    let notice = fixture.app.borrow().notice();
    let change = fixture.app.borrow().say("scripts.change");
    let bar = fixture.find(&format!("{notice} {change}")).unwrap();
    bar.invoke_accessible_default_action();
    wait(1);
    assert_eq!(fixture.app.borrow().opened, ["outside-programs"]);
}

#[test]
fn only_the_rows_in_view_are_built() {
    let fixture = Fixture::new(&FILES);
    let row = fixture.model.row_data(0).unwrap();
    fixture.model.set_vec(vec![row; 1000]);
    wait(2);
    assert!(fixture.rows_in_view().len() < 30);
    fixture.press(Key::End);
    assert_eq!(fixture.list().get_current(), 999);
    assert!(fixture.rows_in_view().len() < 30);
}

struct Screen(Rc<MinimalSoftwareWindow>);

impl Platform for Screen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

/// A script on demand, to be run from the list.
const fn demand(name: &'static str, text: &'static str) -> (&'static str, &'static str) {
    (name, text)
}

fn asking(script: &'static str) -> Fixture {
    let fixture = Fixture::on_this_platform("en", &[demand("s.rhai", script)], true);
    fixture.press(Key::Return);
    fixture
}

fn says(fixture: &Fixture) -> Vec<String> {
    let says = fixture.list().get_says();
    says.iter().map(String::from).collect()
}

fn run_again(fixture: &Fixture, text: Option<&str>, formatted: bool) {
    fixture.press(Key::Escape);
    let mut app = fixture.app.borrow_mut();
    app.clips.get_mut(&1).unwrap().text = text.map(str::to_owned);
    app.formatted = formatted;
    drop(app);
    fixture.press(Key::Return);
}

#[test]
fn a_text_that_comes_or_goes_is_said_and_shown() {
    i_slint_backend_testing::init_no_event_loop();
    // A picture gets a text, and a text is taken away.
    let fixture = asking("// use: demand\nclip.text = \"caption\";\n");
    run_again(&fixture, None, false);
    assert_eq!(says(&fixture), ["The clip gets a text:"]);
    assert!(fixture.list().get_lines().row_count() > 0);
    let fixture = asking("// use: demand\nclip.text = \"\";\n");
    assert_eq!(says(&fixture), ["The text is removed."]);
    assert!(fixture.list().get_lines().row_count() > 0);
}

/// Runs `script` on `text` in both languages and gives the question to `check`.
fn in_both(script: &'static str, text: &str, check: impl Fn(&Fixture, &str)) {
    for language in ["en", "de"] {
        let fixture = Fixture::on_this_platform(language, &[demand("s.rhai", script)], true);
        fixture.set_text(text);
        fixture.press(Key::Return);
        check(&fixture, language);
    }
}

/// The button works, and Enter starts on the answer that changes nothing.
fn answers(fixture: &Fixture, language: &str, before: &str, after: &str) {
    let apply = ["Change the clip", "Clip ändern"][usize::from(language == "de")];
    let apply = fixture.find(apply).unwrap();
    assert_ne!(apply.accessible_enabled(), Some(false));
    fixture.press(Key::Return);
    assert!(!fixture.frame.get_previewing());
    assert_eq!(fixture.clip().text.as_deref(), Some(before));
    fixture.press(Key::Return);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.clip().text.as_deref(), Some(after));
}

#[test]
fn a_change_of_the_line_endings_alone_is_said_and_can_be_made() {
    i_slint_backend_testing::init_no_event_loop();
    let script = "// use: demand\nclip.text = replace(clip.text, \"\\r\\n\", \"\\n\");\n";
    in_both(script, "a\r\nb\r\n", |fixture, language| {
        let said = [
            "In the text, only the line endings change.",
            "Im Text ändern sich nur die Zeilenenden.",
        ];
        assert_eq!(says(fixture), [said[usize::from(language == "de")]]);
        assert!(fixture.list().get_unseen());
        answers(fixture, language, "a\r\nb\r\n", "a\nb\n");
    });
}

#[test]
fn too_many_lines_are_counted_and_can_be_changed() {
    i_slint_backend_testing::init_no_event_loop();
    let text = "a\n".repeat(312_000);
    let script = "// use: demand\nclip.text = \"b\";\n";
    in_both(script, &text, |fixture, language| {
        let said = [
            "The text has too many lines to compare. It changes from 312,000 lines to 1 line.",
            "Der Text hat zu viele Zeilen für einen Vergleich. Aus 312.000 Zeilen wird 1 Zeile.",
        ];
        assert_eq!(says(fixture), [said[usize::from(language == "de")]]);
        assert!(fixture.list().get_unseen());
        answers(fixture, language, &text, "b");
    });
}

#[test]
fn a_result_equal_to_the_clip_asks_nothing() {
    i_slint_backend_testing::init_no_event_loop();
    let script = "// use: demand\nclip.text = clip.text;\n";
    in_both(script, CLIP, |fixture, language| {
        assert!(!fixture.frame.get_previewing());
        let row = ["no change", "unverändert"];
        assert_eq!(fixture.marked().result, row[usize::from(language == "de")]);
    });
}

#[test]
fn a_line_that_goes_on_and_lost_formatting_are_said() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = asking("// use: demand\nclip.text += \"SECRET\";\n");
    run_again(&fixture, Some(&"a".repeat(100_000)), true);
    assert_eq!(says(&fixture), ["A line is too long to be shown whole."]);
    assert_eq!(
        lost(&fixture),
        ["Only the plain text is kept, so the clip loses its formatting."]
    );
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert!(!fixture.app.borrow().formatted);
}

#[test]
fn title_and_group_are_said_now_and_afterwards_each_on_a_line() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = asking("// use: demand\nclip.title = \"Mail\";\nclip.group = \"Work\";\n");
    for line in [
        "Title, now: (none)",
        "Title, afterwards: Mail",
        "Group, now: (none)",
        "Group, afterwards: Work",
    ] {
        assert!(fixture.find(line).is_some(), "{line}");
    }
    // A title that goes from none to empty is no change.
    let fixture = asking("// use: demand\nclip.title = \"\";\n");
    assert!(!fixture.frame.get_previewing());
    assert_eq!(fixture.marked().result, "no change");
}

#[test]
fn a_clip_that_changed_meanwhile_is_left_as_it_is() {
    let fixture = Fixture::new(&FILES);
    fixture.go_to("quote for mail");
    fixture.press(Key::Return);
    fixture.set_text("another");
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.clip().text.as_deref(), Some("another"));
    let said = "The clip has changed meanwhile, so nothing was done.";
    assert!(fixture.find(said).is_some());
    assert_eq!(fixture.marked().result, "");
}

#[test]
fn a_dropped_clip_is_deleted_by_its_own_button() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = asking("// use: demand\nskip();\n");
    assert!(fixture.find("Change the clip").is_none());
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    let app = fixture.app.borrow();
    assert!(app.clips.is_empty());
    assert_eq!(app.deleted[0].1.text.as_deref(), Some(CLIP));
    drop(app);
    assert_eq!(fixture.marked().result, "deleted");
    assert!(!fixture.frame.get_can_run());
    assert!(fixture.find("No clip is selected.").is_some());
}

#[test]
fn only_the_answer_that_changes_the_clip_is_filled() {
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();
    for (script, answer, filled) in [
        (
            "// use: demand\nclip.text = \"x\";\n",
            "Change the clip",
            true,
        ),
        ("// use: demand\nskip();\n", "Delete the clip", false),
        (
            "// use: demand\nclip.text += \"\\n\";\n",
            "Change the clip",
            false,
        ),
    ] {
        let fixture = Fixture::on_this_platform("en", &[demand("s.rhai", script)], true);
        screen.set_size(PhysicalSize::new(720, 360));
        let theme = fixture.frame.global::<Theme>();
        theme.set_wanted(ColorScheme::Light);
        // This platform keeps real time, so a press may still fall into the pause.
        fixture.list().invoke_run("s".into());
        wait(1);
        let pixels = draw(&screen);
        let ground = |label: &str| {
            let button = fixture.find(label).unwrap();
            let (at, size) = (button.absolute_position(), button.size());
            let y = (at.y + size.height / 2.0) as usize;
            pixels[y * 720 + at.x as usize + 5]
        };
        assert_eq!(ground(answer) != ground("Leave it"), filled, "{answer}");
    }
}

#[test]
fn the_row_says_what_became_of_the_clip() {
    let fixture = Fixture::new(&FILES);
    fixture.go_to("quote for mail");
    fixture.press(Key::Return);
    assert_eq!(fixture.marked().result, "");
    fixture.press(Key::Escape);
    assert_eq!(fixture.marked().result, "left as it was");
    fixture.press(Key::Return);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.marked().result, "changed");
}

#[test]
fn a_second_press_or_click_does_not_answer_what_has_just_appeared() {
    let fixture = Fixture::new(&FILES);
    fixture.go_to("quote for mail");
    let enter = || {
        for text in [Key::Return, Key::Return] {
            let text = SharedString::from(text);
            fixture.send(WindowEvent::KeyPressed { text: text.clone() });
            fixture.send(WindowEvent::KeyReleased { text });
            wait(100);
        }
    };
    enter();
    assert!(fixture.frame.get_previewing());
    fixture.settle();
    fixture.press(Key::Tab);
    enter();
    assert!(!fixture.frame.get_previewing());
    assert!(fixture.clip().text.unwrap().starts_with("> Could"));
    assert!(!fixture.clip().text.unwrap().starts_with("> >"));

    // "Leave it" stands where "Open the folder" does.
    fixture.settle();
    fixture.press(Key::Return);
    let leave = fixture.find("Leave it").unwrap();
    let (at, size) = (leave.absolute_position(), leave.size());
    let position = LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
    let button = PointerEventButton::Left;
    for _ in 0..2 {
        fixture.send(WindowEvent::PointerMoved { position });
        fixture.send(WindowEvent::PointerPressed { position, button });
        fixture.send(WindowEvent::PointerReleased { position, button });
        wait(100);
    }
    assert!(!fixture.frame.get_previewing());
    assert!(fixture.asked.borrow().is_empty());
}

#[test]
fn a_held_enter_runs_a_script_once() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = asking("// use: demand\n");
    assert_eq!(fixture.marked().result, "no change");
    let text = SharedString::from(Key::Return);
    fixture.send(WindowEvent::KeyPressed { text: text.clone() });
    fixture.app.borrow_mut().last.clear();
    fixture.refill();
    fixture.send(WindowEvent::KeyPressRepeated { text: text.clone() });
    fixture.send(WindowEvent::KeyReleased { text });
    // The press ran it, and the repeat did not.
    assert_eq!(fixture.marked().result, "");
}

#[test]
fn a_run_is_said_started_once_and_dropped_when_the_screen_is_left() {
    let fixture = Fixture::new(&FILES);
    fixture.app.borrow_mut().slow = true;
    fixture.go_to("quote for mail");
    fixture.press(Key::Return);
    assert_eq!(fixture.marked().result, "Running");
    fixture.go_to("sort lines");
    fixture.press(Key::Return);
    assert_eq!(fixture.marked().result, "");
    leave(&fixture.frame, &mut fixture.app.borrow_mut());
    answer(
        &fixture.frame,
        &mut fixture.app.borrow_mut(),
        &fixture.model,
    );
    fixture.settle();
    assert!(!fixture.frame.get_previewing());
}

#[test]
fn failures_are_said_and_do_not_stay_for_good() {
    let fixture = Fixture::new(&FILES);
    let scripts = fixture.folder.path().join("scripts");

    // The file is gone before Enter.
    fixture.go_to("sort lines");
    std::fs::remove_file(scripts.join("sort lines.rhai")).unwrap();
    fixture.press(Key::Return);
    let message = fixture.list().get_message();
    assert!(message.contains("no script with this name"), "{message}");
    // And the message goes with the next look at the folder.
    fixture.refill();
    assert_eq!(fixture.list().get_message(), "");

    // A result of another file is not kept.
    fixture.go_to("quote for mail");
    fixture.press(Key::Return);
    fixture.press(Key::Escape);
    assert_eq!(fixture.marked().result, "left as it was");
    write(
        fixture.folder.path(),
        &[demand("quote for mail.rhai", "// use: demand\n")],
    );
    fixture.refill();
    assert_eq!(fixture.marked().result, "");

    // The folder cannot be read during a run.
    std::fs::remove_dir_all(&scripts).unwrap();
    std::fs::write(&scripts, "").unwrap();
    fixture.press(Key::Return);
    let message = fixture.list().get_message();
    assert!(!message.is_empty());
}

#[test]
fn the_keyboard_keeps_its_place_when_scripts_come() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = Fixture::on_this_platform("en", &FILES, false);
    focus_the_switch(&fixture);
    fixture.press(" ");
    assert!(fixture.app.borrow().switches.scripts);
    fixture.press(Key::DownArrow);
    assert_eq!(fixture.list().get_current(), 1);

    let fixture = Fixture::on_this_platform("en", &[], true);
    fixture.press(Key::Return);
    fixture.press(Key::Return);
    assert!(fixture.frame.get_previewing() || !fixture.marked().result.is_empty());
}

#[test]
fn the_example_does_not_write_over_a_file() {
    let fixture = Fixture::new(&[]);
    write(fixture.folder.path(), &[demand("trim.rhai", "mine")]);
    fixture.press(Key::Return);
    let file = fixture.folder.path().join("scripts/trim.rhai");
    assert_eq!(std::fs::read_to_string(file).unwrap(), "mine");
    assert_eq!(fixture.model.row_count(), 1);
    assert!(!fixture.list().get_message().is_empty());
}

#[test]
fn a_run_says_that_programs_start_before_the_question() {
    let fixture = Fixture::new(&FILES);
    fixture.app.borrow_mut().switches.outside_programs = true;
    fixture.refill();
    fixture.go_to("sort lines");
    assert_eq!(
        fixture.marked().help.description,
        "Runs when you ask for it. Programs that it uses start at once, before you are asked."
    );
    fixture.press(" ");
    let row = &fixture.rows_in_view()[3];
    assert_eq!(
        row.accessible_label().unwrap(),
        "sort lines, on demand, off"
    );
}

fn lost(fixture: &Fixture) -> Vec<String> {
    let lost = fixture.list().get_lost();
    lost.iter().map(String::from).collect()
}

/// From the list back to the switch "Scripts" above it.
fn focus_the_switch(fixture: &Fixture) {
    fixture.send(WindowEvent::KeyPressed {
        text: Key::Shift.into(),
    });
    fixture.press(Key::Backtab);
    fixture.send(WindowEvent::KeyReleased {
        text: Key::Shift.into(),
    });
}

#[test]
fn a_second_space_on_the_switch_switches_no_script() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = Fixture::on_this_platform("en", &FILES, false);
    focus_the_switch(&fixture);
    for _ in 0..2 {
        let text = SharedString::from(" ");
        fixture.send(WindowEvent::KeyPressed { text: text.clone() });
        fixture.send(WindowEvent::KeyReleased { text });
        wait(100);
    }
    assert!(fixture.app.borrow().switches.scripts);
    assert!(fixture.app.borrow().off.is_empty());
}

#[test]
fn a_late_question_can_be_left_by_keyboard() {
    let fixture = Fixture::new(&FILES);
    fixture.app.borrow_mut().slow = true;
    fixture.go_to("quote for mail");
    fixture.press(Key::Return);
    fixture.press(Key::Tab);
    answer(
        &fixture.frame,
        &mut fixture.app.borrow_mut(),
        &fixture.model,
    );
    fixture.settle();
    assert!(fixture.frame.get_previewing());
    fixture.press(Key::Escape);
    assert!(!fixture.frame.get_previewing());
}

#[test]
fn leaving_the_screen_closes_the_question() {
    let fixture = asking_here("// use: demand\nskip();\n");
    leave(&fixture.frame, &mut fixture.app.borrow_mut());
    fixture.settle();
    assert!(!fixture.frame.get_previewing());
}

fn asking_here(script: &'static str) -> Fixture {
    i_slint_backend_testing::init_no_event_loop();
    asking(script)
}

#[test]
fn the_question_names_its_clip_also_when_another_is_selected() {
    let fixture = Fixture::new(&[demand("s.rhai", "// use: demand\nskip();\n")]);
    fixture.app.borrow_mut().slow = true;
    fixture.press(Key::Return);
    let mut app = fixture.app.borrow_mut();
    let other = ScriptClip {
        text: Some("a second clip".into()),
        ..app.clips[&1].clone()
    };
    app.clips.insert(2, other);
    app.selected = Some(2);
    app.formatted = true;
    answer(&fixture.frame, &mut app, &fixture.model);
    drop(app);
    fixture.settle();
    assert!(
        fixture
            .find("Clip: Could we move Thursday's call to 14:00?")
            .is_some()
    );
    assert!(lost(&fixture).is_empty());
}

#[test]
fn a_picture_that_gets_a_text_is_said_to_be_removed() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = asking("// use: demand\nclip.text = \"caption\";\n");
    fixture.press(Key::Escape);
    let mut app = fixture.app.borrow_mut();
    app.clips.get_mut(&1).unwrap().text = None;
    (app.picture, app.formatted) = (true, true);
    drop(app);
    fixture.press(Key::Return);
    assert_eq!(lost(&fixture), ["The picture is removed."]);
    assert!(fixture.list().get_unseen());
}

#[test]
fn an_emptied_clip_is_said_to_keep_nothing() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = asking("// use: demand\nclip.text = \"\";\n");
    assert_eq!(lost(&fixture), ["Nothing is left in the clip."]);
    assert!(fixture.list().get_unseen());
}

#[test]
fn everything_that_is_said_is_in_view_above_the_lines() {
    i_slint_backend_testing::init_no_event_loop();
    let script =
        "// use: demand\nclip.title = \"Mail\";\nclip.group = \"Work\";\nclip.text += \"!\";\n";
    let fixture = asking(script);
    fixture.press(Key::Escape);
    fixture.app.borrow_mut().formatted = true;
    fixture.press(Key::Return);
    let lines = fixture.rows_in_view()[0].absolute_position().y;
    for said in lost(&fixture)
        .into_iter()
        .chain(["Group, afterwards: Work".into()])
    {
        let found = fixture.find(&said).unwrap();
        let end = found.absolute_position().y + found.size().height;
        assert!(end <= lines, "{said}: {end} {lines}");
    }
}

#[test]
fn a_long_head_scrolls_with_the_arrows() {
    i_slint_backend_testing::init_no_event_loop();
    let script =
        "// use: demand\nlet t = \"word \";\nfor i in 0..10 { t += t; }\nclip.title = t;\n";
    let fixture = asking(script);
    let heading = || {
        let found = fixture.find("\u{201c}s\u{201d} would change the clip like this.");
        // Out of the tree once it has left the view.
        found.map_or(-1.0, |found| found.absolute_position().y)
    };
    let start = heading();
    assert!(start > 0.0);
    fixture.press(Key::DownArrow);
    assert!(heading() < start);
}

#[test]
fn a_title_that_differs_by_a_blank_and_a_clip_deleted_meanwhile_are_said() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = asking("// use: demand\nclip.title = \"Mail \";\n");
    fixture.press(Key::Escape);
    fixture.app.borrow_mut().clips.get_mut(&1).unwrap().title = Some("Mail".into());
    fixture.press(Key::Return);
    assert_eq!(
        says(&fixture),
        ["Title: only the spaces at the start or end differ."]
    );
    fixture.app.borrow_mut().clips.clear();
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    let said = "The clip was deleted meanwhile, so nothing was done.";
    assert!(fixture.find(said).is_some());
}

#[test]
fn counts_of_lines_read_as_sentences() {
    let fixture = Fixture::new(&[]);
    for (language, said) in [
        (
            "en",
            [
                "It changes and keeps its 150,000 lines.",
                "from 1 line to 200,001 lines.",
                "gets a text of 200,001 lines",
            ],
        ),
        (
            "de",
            [
                "behält seine 150.000 Zeilen.",
                "Aus 1 Zeile werden 200.001 Zeilen.",
                "einen Text mit 200.001 Zeilen",
            ],
        ),
    ] {
        fixture.app.borrow_mut().lang = Lang::new(language, &[]);
        let app = fixture.app.borrow();
        let many = "a\n".repeat(200_001);
        let same = "a\n".repeat(150_000);
        for (old, new, part) in [
            (same.as_str(), same.as_str(), said[0]),
            ("a", many.as_str(), said[1]),
            ("", many.as_str(), said[2]),
        ] {
            let sentence = too_many(&app, old, new);
            assert!(sentence.contains(part), "{sentence}");
        }
    }
}

#[test]
fn an_empty_text_for_a_picture_does_not_take_the_picture_away() {
    let script = "// use: demand\nclip.title = \"Harbour\";\nclip.text = \"\";\n";
    let fixture = asking_here(script);
    fixture.press(Key::Escape);
    fixture.app.borrow_mut().clips.get_mut(&1).unwrap().text = None;
    fixture.app.borrow_mut().picture = true;
    fixture.press(Key::Return);
    let said = lost(&fixture);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.clip().title.as_deref(), Some("Harbour"));
    assert!(fixture.app.borrow().picture || !said.is_empty());
}

#[test]
fn what_a_clip_without_text_loses_is_not_called_formatting() {
    let fixture = asking_here("// use: demand\nclip.text = \"caption\";\n");
    fixture.press(Key::Escape);
    // Copied files, for example.
    fixture.app.borrow_mut().clips.get_mut(&1).unwrap().text = None;
    fixture.app.borrow_mut().formatted = true;
    fixture.press(Key::Return);
    let said = lost(&fixture);
    assert!(!said[0].contains("formatting"), "{said:?}");
    assert!(fixture.list().get_unseen());
}

#[test]
fn the_keyboard_keeps_its_place_when_the_last_script_goes() {
    let fixture = Fixture::new(&FILES);
    std::fs::remove_dir_all(fixture.folder.path().join("scripts")).unwrap();
    fixture.refill();
    assert_eq!(fixture.model.row_count(), 0);
    fixture.press(Key::Escape);
    assert_eq!(*fixture.asked.borrow(), ["escaped"]);
    fixture.press(Key::Return);
    assert_eq!(fixture.model.row_count(), 1);
}

#[test]
fn a_second_press_on_the_example_does_nothing_to_the_new_script() {
    i_slint_backend_testing::init_no_event_loop();
    for text in [SharedString::from(Key::Return), " ".into()] {
        let fixture = Fixture::on_this_platform("en", &[], true);
        for _ in 0..2 {
            fixture.send(WindowEvent::KeyPressed { text: text.clone() });
            fixture.send(WindowEvent::KeyReleased { text: text.clone() });
            wait(100);
        }
        assert_eq!(fixture.model.row_count(), 1);
        assert_eq!(fixture.marked().result, "");
        assert!(fixture.app.borrow().off.is_empty());
    }
}

#[test]
fn a_question_starts_at_its_top_after_another_was_scrolled() {
    let script =
        "// use: demand\nlet t = \"word \";\nfor i in 0..10 { t += t; }\nclip.title = t;\n";
    let fixture = asking_here(script);
    let heading = || {
        let found = fixture.find("\u{201c}s\u{201d} would change the clip like this.");
        found.map_or(-1.0, |found| found.absolute_position().y)
    };
    let start = heading();
    for _ in 0..3 {
        fixture.press(Key::PageDown);
    }
    assert!(heading() < start);
    fixture.press(Key::Escape);
    fixture.press(Key::Return);
    assert!(fixture.frame.get_previewing());
    assert_eq!(heading(), start);
}

/// The answer of a script comes while another clip than the one it was given is selected.
fn answer_beside_another(fixture: &Fixture) {
    let mut app = fixture.app.borrow_mut();
    let other = ScriptClip {
        text: Some("a second clip".into()),
        ..app.clips[&1].clone()
    };
    app.clips.insert(2, other);
    app.selected = Some(2);
    (app.formatted, app.picture) = (true, false);
    answer(&fixture.frame, &mut app, &fixture.model);
    drop(app);
    fixture.settle();
}

#[test]
fn the_picture_that_goes_is_that_of_the_clip_that_was_asked_about() {
    let fixture = Fixture::new(&[demand("s.rhai", "// use: demand\nclip.text = \"x\";\n")]);
    {
        let mut app = fixture.app.borrow_mut();
        app.clips.get_mut(&1).unwrap().text = None;
        (app.slow, app.picture) = (true, true);
    }
    fixture.press(Key::Return);
    answer_beside_another(&fixture);
    assert_eq!(lost(&fixture), ["The picture is removed."]);
    fixture.press(Key::Tab);
    fixture.press(Key::Return);
    assert_eq!(fixture.clip().text.as_deref(), Some("x"));
    assert!(fixture.app.borrow().formatted, "that of the other clip");
}

#[test]
fn a_new_title_for_a_picture_says_nothing_of_a_loss() {
    let fixture = asking_here("// use: demand\nclip.title = \"Harbour\";\n");
    fixture.press(Key::Escape);
    fixture.app.borrow_mut().clips.get_mut(&1).unwrap().text = None;
    fixture.app.borrow_mut().picture = true;
    fixture.press(Key::Return);
    assert!(fixture.frame.get_previewing());
    assert!(lost(&fixture).is_empty());
}

#[test]
fn what_is_lost_stands_directly_below_the_question_and_the_lines_keep_their_room() {
    let script = "// use: demand\nlet t = \"word \";\nfor i in 0..9 { t += t; }\nclip.title = t;\nclip.text += \"!\";\n";
    let fixture = asking_here(script);
    fixture.press(Key::Escape);
    fixture.app.borrow_mut().formatted = true;
    fixture.press(Key::Return);
    let top = |label: &str| fixture.find(label).unwrap().absolute_position().y;
    let clip = fixture.list().get_asked();
    assert!(top(&lost(&fixture)[0]) < top(&clip));
    let lines = fixture.rows_in_view()[0].absolute_position().y;
    assert!(top("Leave it") - lines > 60.0);
}

#[test]
fn a_failed_example_says_what_to_check() {
    let fixture = Fixture::new(&[]);
    write(fixture.folder.path(), &[demand("trim.rhai", "mine")]);
    fixture.press(Key::Return);
    let message = fixture.list().get_message();
    assert!(message.contains("Check that the folder"), "{message}");
}

#[test]
fn copied_files_that_go_are_said_also_beside_a_text() {
    let fixture = asking_here("// use: demand\nclip.text += \"!\";\n");
    fixture.press(Key::Escape);
    fixture.app.borrow_mut().files = true;
    fixture.press(Key::Return);
    assert_eq!(
        lost(&fixture),
        ["What is in the clip now, such as copied files, is removed."]
    );
    assert!(fixture.list().get_unseen());
}

#[test]
fn a_title_and_a_group_that_go_are_said_to_be_lost() {
    let fixture = asking_here("// use: demand\nclip.title = \"\";\nclip.group = \"\";\n");
    fixture.press(Key::Escape);
    let mut app = fixture.app.borrow_mut();
    let clip = app.clips.get_mut(&1).unwrap();
    (clip.title, clip.group) = (Some("Harbour".into()), Some("Work".into()));
    drop(app);
    fixture.press(Key::Return);
    assert_eq!(
        lost(&fixture),
        ["The title is removed.", "The group is removed."]
    );
}

#[test]
fn a_picture_is_named_by_its_preview_line() {
    let fixture = asking_here("// use: demand\nskip();\n");
    fixture.press(Key::Escape);
    let mut app = fixture.app.borrow_mut();
    app.clips.get_mut(&1).unwrap().text = None;
    app.previews.insert(1, "Image 640x480".into());
    drop(app);
    fixture.press(Key::Return);
    assert_eq!(fixture.list().get_asked(), "Clip: Image 640x480");
}

#[test]
fn the_footer_is_told_when_the_marked_script_changes() {
    let fixture = Fixture::new(&FILES);
    let told = Rc::new(std::cell::Cell::new(0));
    let count = told.clone();
    fixture
        .list()
        .on_marked_changed(move || count.set(count.get() + 1));
    fixture.press(Key::DownArrow);
    assert_eq!(told.get(), 1);
}

fn draw(screen: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    slint::platform::update_timers_and_animations();
    screen.request_redraw();
    let size = screen.size();
    let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
    screen.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, size.width as usize);
    });
    pixels
}

fn save(screen: &MinimalSoftwareWindow, path: std::path::PathBuf) {
    let size = screen.size();
    let pixels = draw(screen);
    let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
    let file = std::fs::File::create(path).unwrap();
    let mut picture = png::Encoder::new(file, size.width, size.height);
    picture.set_color(png::ColorType::Rgb);
    let mut picture = picture.write_header().unwrap();
    picture.write_image_data(&bytes).unwrap();
}

const TITLE: [(&str, &str); 1] = [(
    "name the minutes.rhai",
    "// use: demand\nclip.title = \"Minutes of the meeting about the new heating in the library and the school\";\n",
)];
const MORE: [(&str, &str); 1] = [(
    "file it.rhai",
    "// use: demand\nclip.title = \"Minutes of the meeting about the new heating\";\nclip.group = \"Work\";\nclip.text += \"!\";\n",
)];
const DROP: [(&str, &str); 1] = [("throw away.rhai", "// use: demand\nskip();\n")];
const CAPTION: [(&str, &str); 1] = [(
    "caption.rhai",
    "// use: demand\nclip.text = \"A photo of the harbour\";\n",
)];

/// PICTURES=<folder> cargo test -p hoardling --test scripts_screen -- --ignored
#[test]
#[ignore = "draws pictures for a person to look at"]
fn pictures() {
    let folder = std::path::PathBuf::from(std::env::var_os("PICTURES").expect("PICTURES is set"));
    std::fs::create_dir_all(&folder).unwrap();
    let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Screen(screen.clone()))).unwrap();

    type Set = fn(&Fixture);
    type State = (
        &'static str,
        &'static str,
        u32,
        u32,
        &'static [(&'static str, &'static str)],
        bool,
        Set,
    );
    let states: [State; 21] = [
        ("switched", "en", 720, 360, &FILES, true, |f| {
            f.go_to("quote for mail");
            f.press(" ");
        }),
        ("rest", "en", 720, 360, &FILES, true, |_| ()),
        ("failed", "en", 720, 360, &FILES, true, |f| {
            f.go_to("sort lines");
            f.press(Key::Return);
        }),
        ("question", "en", 720, 360, &FILES, true, |f| {
            f.go_to("quote for mail");
            f.press(Key::Return);
        }),
        ("hover", "en", 720, 360, &FILES, true, |f| {
            let row = &f.rows_in_view()[2];
            let at = row.absolute_position();
            f.send(WindowEvent::PointerMoved {
                position: LogicalPosition::new(at.x + 80.0, at.y + 10.0),
            });
            wait(600);
        }),
        ("long", "en", 720, 360, &FILES, true, |f| {
            let rows: Vec<_> = f.model.iter().collect();
            f.model
                .set_vec(rows.iter().cloned().cycle().take(20).collect::<Vec<_>>());
            wait(2);
            f.go_to("quote for mail");
        }),
        ("question-long", "en", 480, 260, &FILES, true, |f| {
            f.set_text(CLIP.repeat(8));
            f.go_to("quote for mail");
            f.press(Key::Return);
        }),
        ("title", "en", 480, 260, &TITLE, true, |f| {
            f.press(Key::Return);
        }),
        ("german-title", "de", 480, 260, &TITLE, true, |f| {
            f.press(Key::Return);
        }),
        ("german-formatting", "de", 480, 260, &MORE, true, |f| {
            f.app.borrow_mut().formatted = true;
            f.press(Key::Return);
        }),
        ("drop", "en", 720, 360, &DROP, true, |f| {
            f.press(Key::Return)
        }),
        ("german-drop", "de", 480, 260, &DROP, true, |f| {
            f.press(Key::Return)
        }),
        ("picture-text", "en", 720, 360, &CAPTION, true, |f| {
            f.app.borrow_mut().picture = true;
            f.app.borrow_mut().clips.get_mut(&1).unwrap().text = None;
            f.press(Key::Return);
        }),
        ("german-picture-text", "de", 480, 260, &CAPTION, true, |f| {
            f.app.borrow_mut().picture = true;
            f.app.borrow_mut().clips.get_mut(&1).unwrap().text = None;
            f.press(Key::Return);
        }),
        ("empty", "en", 720, 360, &[], true, |_| ()),
        ("off", "en", 720, 360, &FILES, false, |_| ()),
        ("german-narrow", "de", 480, 180, &FILES, true, |f| {
            f.go_to("tidy code")
        }),
        ("german-question", "de", 480, 260, &FILES, true, |f| {
            f.go_to("quote for mail");
            f.press(Key::Return);
        }),
        ("german-low-question", "de", 480, 178, &MORE, true, |f| {
            f.app.borrow_mut().formatted = true;
            f.press(Key::Return);
        }),
        ("german-files", "de", 480, 260, &CAPTION, true, |f| {
            f.app.borrow_mut().files = true;
            f.app.borrow_mut().clips.get_mut(&1).unwrap().text = None;
            f.app
                .borrow_mut()
                .previews
                .insert(1, "report.pdf, photo.jpg".into());
            f.press(Key::Return);
        }),
        ("german-kept", "de", 480, 260, &FILES, true, |f| {
            f.go_to("quote for mail");
            f.press(Key::Return);
            wait(600);
            f.press(Key::Escape);
            wait(2);
            let row = &f.rows_in_view()[2];
            let at = row.absolute_position();
            f.send(WindowEvent::PointerMoved {
                position: LogicalPosition::new(at.x + 80.0, at.y + 10.0),
            });
            wait(600);
        }),
    ];
    for (theme, scheme) in [("light", ColorScheme::Light), ("dark", ColorScheme::Dark)] {
        for scale in [1, 2] {
            for (name, language, width, height, files, on, set) in states {
                let fixture = Fixture::on_this_platform(language, files, on);
                let scale_factor = scale as f32;
                fixture.send(WindowEvent::ScaleFactorChanged { scale_factor });
                screen.set_size(PhysicalSize::new(width * scale, height * scale));
                fixture.frame.global::<Theme>().set_wanted(scheme);
                wait(2);
                set(&fixture);
                wait(2);
                save(
                    &screen,
                    folder.join(format!("{name}-{theme}-{scale}00.png")),
                );
            }
        }
    }
}
