//! The editor, the comparison and the code to scan, from the command to what the history has after it.

mod desk;

use desk::*;
use hoardling::commands::Here;
use hoardling::external;
use hoardling::keymap::readable;
use hoardling::lang::Lang;
use hoardling::notice_queue::Cause;
use hoardling::screens::editor::{self, EditorPage};
use hoardling::settings::{OutsideEditor, Settings};
use hoardling::worker::Job;
use hoardling::{Compare, Editor, EditorAct, Frame, Qr, Screen};
use hoardling_core::{Capture, Row, Store};
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model};
use std::path::Path;
use std::sync::mpsc;

const NOT_SAVED: &str = "The text you changed is not saved yet, and Hoardling keeps it only until it quits. Edit the clip again to save it.";
const CTRL: &str = if cfg!(target_os = "macos") {
    "Cmd"
} else {
    "Ctrl"
};

impl App {
    /// The window on a history with these clips, the last one on top.
    fn on_clips(texts: &[&str], settings: Settings) -> App {
        let mut store = Store::in_memory().unwrap();
        fill(&mut store, texts);
        let app = App::with(store, settings);
        app.view.open();
        app.until("the clips", |app| app.lines().len() == texts.len());
        app
    }

    fn arrived(&self, at: Screen) {
        self.until(&format!("the screen {at:?}"), |app| {
            let frame = |app: &App| app.window().global::<Frame>().get_shown();
            app.view.is_open() && app.view.shown() == at && frame(app) == at
        });
        let event = WindowEvent::WindowActiveChanged(true);
        self.window().window().dispatch_event(event);
        settle();
    }

    /// The page was left, and what it has sent is done.
    fn left(&self) {
        self.until("the page is left", |app| app.view.shown() != Screen::Editor);
        self.look(|_| ());
        self.wait();
    }

    fn look<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Store) -> T + Send + 'static,
    ) -> Option<T> {
        let (tell, told) = mpsc::channel();
        self.view.send(Job::Read(Box::new(move |store| {
            let _ = tell.send(store.map(work));
            Box::new(|_| {})
        })));
        told.recv_timeout(PATIENCE).unwrap()
    }

    fn read<T: Send + 'static>(&self, work: impl FnOnce(&Store) -> T + Send + 'static) -> T {
        self.look(work).expect("an open history")
    }

    fn change<T>(&self, work: impl FnOnce(&mut Store) -> T + Send + 'static) {
        self.view.send(Job::With(Box::new(|store| {
            work(store);
            Box::new(|_| {})
        })));
        self.wait();
    }

    /// Every clip with its title, the newest first.
    fn saved(&self) -> Vec<(String, String)> {
        self.read(saved)
    }

    fn row(&self, text: &str) -> Row {
        let text = text.to_string();
        let rows = self.read(|store| store.recent(99, None).unwrap());
        rows.into_iter().find(|row| row.preview == text).unwrap()
    }

    fn run(&self, id: &str, texts: &[&str]) -> bool {
        let here = Here {
            clips: texts.iter().map(|text| self.row(text)).collect(),
            ..Here::default()
        };
        self.view.run_on(id, &here)
    }

    fn edit(&self, text: &str) {
        assert!(self.run("edit", &[text]));
        self.arrived(Screen::Editor);
    }

    fn set_title(&self, title: &str) {
        let window = self.window();
        let editor = window.global::<Editor>();
        editor.set_title(title.into());
        editor.invoke_titled();
    }

    /// The text in the editor.
    fn text(&self) -> String {
        let window = self.window();
        let part = window.global::<Editor>().invoke_act(EditorAct::Show, 1000);
        part.text.into()
    }

    /// With Ctrl, or with Cmd on a Mac.
    fn chord(&self, key: char) {
        let window = self.window();
        let text = slint::SharedString::from(Key::Control);
        let event = WindowEvent::KeyPressed { text: text.clone() };
        window.window().dispatch_event(event);
        self.press(key);
        let event = WindowEvent::KeyReleased { text };
        window.window().dispatch_event(event);
        settle();
    }

    fn notice(&self) -> String {
        self.window().get_notice().into()
    }

    /// What the window says when it opens the next time.
    fn notice_later(&self) -> String {
        self.view.open();
        self.until("the window", |app| app.view.is_open());
        self.notice()
    }

    /// Each key in the footer with what it does.
    fn footer(&self) -> Vec<String> {
        let keys = self.window().get_keys();
        let hints = keys.iter();
        hints
            .map(|hint| format!("{} {}", hint.key, hint.action))
            .collect()
    }

    fn has_no_page(&self) -> bool {
        self.view.find_page(|_: &EditorPage| true).is_none()
    }

    fn close_the_history(&self) {
        self.view
            .send(Job::Reopen(Box::new(|| (None, Box::new(|_| {})))));
        self.wait();
        self.window().set_notice("".into());
    }

    fn open_a_history(&self, texts: &[&str]) {
        let mut store = Store::in_memory().unwrap();
        fill(&mut store, texts);
        self.view
            .send(Job::Reopen(Box::new(|| (Some(store), Box::new(|_| {})))));
        self.wait();
    }
}

fn fill(store: &mut Store, texts: &[&str]) {
    for (n, text) in texts.iter().enumerate() {
        let clip = Capture {
            at: 1_760_000_000_000 + n as i64 * 60_000,
            ..capture(text)
        };
        store.add(&clip).unwrap();
    }
}

fn saved(store: &Store) -> Vec<(String, String)> {
    let rows = store.recent(99, None).unwrap();
    let rows = rows.into_iter().map(|row| {
        let mut formats = store.formats(row.id).unwrap().into_iter();
        let text = formats.find(|format| format.name == "text/plain").unwrap();
        let text = String::from_utf8(text.data).unwrap();
        (text, row.title.unwrap_or_default())
    });
    rows.collect()
}

fn clips(clips: &[(&str, &str)]) -> Vec<(String, String)> {
    let clips = clips.iter();
    clips
        .map(|(text, title)| (text.to_string(), title.to_string()))
        .collect()
}

#[test]
fn an_edit_is_saved_whichever_way_the_editor_is_left() {
    let ways: [fn(&App); 5] = [
        |app| app.view.go(Screen::Status, ""),
        |app| app.press(Key::Escape),
        |app| app.view.on_event(HOTKEY),
        |app| app.view.close(),
        |app| {
            let event = WindowEvent::CloseRequested;
            app.window().window().dispatch_event(event);
        },
    ];
    for (at, leave) in ways.into_iter().enumerate() {
        let app = App::on_clips(&["one", "two"], Settings::default());
        app.edit("one");
        assert_eq!(app.text(), "one");
        app.type_text("not ");
        app.set_title("Title");
        leave(&app);
        app.left();
        let expected = clips(&[("two", ""), ("not one", "Title")]);
        assert_eq!(app.saved(), expected, "{at}");
        assert!(app.has_no_page(), "{at}");
        // Nothing of it stays in the window.
        app.view.open();
        let window = app.window();
        assert_eq!(window.global::<Editor>().get_title(), "", "{at}");
        assert_eq!(app.notice(), "", "{at}");
    }
}

#[test]
fn an_edit_is_saved_when_hoardling_ends() {
    let ways: [fn(&App); 2] = [|app| app.view.quit(), |app| app.view.finish()];
    for end in ways {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let mut store = Store::open(&path).unwrap().store;
        fill(&mut store, &["one"]);
        let app = App::with(store, Settings::default());
        app.view.open();
        app.until("the clip", |app| app.lines() == ["one"]);
        app.edit("one");
        app.type_text("not ");
        end(&app);
        app.until("the edit is saved", |_| {
            let now = Store::open(&path).unwrap().store;
            saved(&now) == clips(&[("not one", "")])
        });
    }
}

#[test]
fn an_edit_of_a_clip_that_is_gone_becomes_a_new_one() {
    for text in ["not ", ""] {
        let app = App::on_clips(&["one"], Settings::default());
        app.edit("one");
        app.type_text(text);
        app.set_title("Title");
        let id = app.row("one").id;
        app.change(move |store| store.delete(&[id]).unwrap());
        app.press(Key::Escape);
        app.left();
        let expected = format!("{text}one");
        assert_eq!(app.saved(), clips(&[(&expected, "Title")]));
        assert_eq!(app.notice(), "");
    }

    // Nothing was changed, so the clip stays deleted.
    let app = App::on_clips(&["one"], Settings::default());
    app.edit("one");
    let id = app.row("one").id;
    app.change(move |store| store.delete(&[id]).unwrap());
    app.press(Key::Escape);
    app.left();
    assert_eq!(app.saved(), []);
}

#[test]
fn an_edit_leaves_a_text_alone_that_the_clip_got_meanwhile() {
    let app = App::on_clips(&["one"], Settings::default());
    app.edit("one");
    app.type_text("not ");
    let id = app.row("one").id;
    app.change(move |store| store.set_text(id, "from somewhere else").unwrap());
    app.press(Key::Escape);
    app.left();
    let expected = clips(&[("not one", ""), ("from somewhere else", "")]);
    assert_eq!(app.saved(), expected);
}

// The two become one clip with another number, and the title goes there.
#[test]
fn an_edit_that_ends_in_the_text_of_another_clip_keeps_its_title() {
    let app = App::on_clips(&["one", "ne"], Settings::default());
    let id = app.row("ne").id;
    app.change(move |store| store.set_title(id, Some("Title")).unwrap());
    app.edit("ne");
    app.type_text("o");
    app.press(Key::Escape);
    app.left();
    assert_eq!(app.saved(), clips(&[("one", "Title")]));
}

#[test]
fn an_empty_text_is_not_saved_but_the_title_is() {
    let app = App::on_clips(&["one"], Settings::default());
    app.edit("one");
    app.chord('a');
    app.press(Key::Delete);
    assert_eq!(app.text(), "");
    app.set_title("Title");
    app.press(Key::Escape);
    app.left();
    assert_eq!(app.saved(), clips(&[("one", "Title")]));
    assert!(app.has_no_page());
}

#[test]
fn an_edit_without_a_history_stays_until_there_is_one() {
    let app = App::on_clips(&["one"], Settings::default());
    app.edit("one");
    app.type_text("not ");
    app.set_title("Title");
    app.close_the_history();
    app.press(Key::Escape);
    app.wait();
    assert_eq!(app.notice(), NOT_SAVED);
    assert!(!app.has_no_page());

    app.open_a_history(&["one"]);
    app.edit("one");
    assert_eq!(app.text(), "not one");
    let window = app.window();
    assert_eq!(window.global::<Editor>().get_title(), "Title");
    app.press(Key::Escape);
    app.left();
    assert_eq!(app.saved(), clips(&[("not one", "Title")]));
    assert!(app.has_no_page());
}

#[test]
fn a_draft_is_not_shown_for_the_clip_of_another_history() {
    let app = App::on_clips(&["one"], Settings::default());
    app.edit("one");
    app.type_text("not ");
    app.close_the_history();
    app.press(Key::Escape);
    app.wait();
    app.open_a_history(&["other"]);
    app.edit("other");
    assert_eq!(app.text(), "other");
}

// Nobody edits the clip again before the end.
#[test]
fn an_edit_that_was_not_saved_is_tried_again_at_the_end() {
    let app = App::on_clips(&["one"], Settings::default());
    app.edit("one");
    app.type_text("not ");
    app.close_the_history();
    app.view.close();
    app.left();
    assert!(app.notice_later().contains(NOT_SAVED));
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    fill(&mut store, &["one"]);
    app.view
        .send(Job::Reopen(Box::new(|| (Some(store), Box::new(|_| {})))));
    app.wait();
    app.view.quit();
    app.until("the edit is saved", |_| {
        let now = Store::open(&path).unwrap().store;
        saved(&now) == clips(&[("not one", "")])
    });
}

#[test]
fn a_text_that_is_too_large_stays_in_the_editor() {
    let settings = Settings {
        max_clip_mb: 1,
        ..Settings::default()
    };
    let app = App::on_clips(&["one"], settings);
    app.edit("one");
    let long = "word ".repeat((1 << 20) / 5);
    app.fake.copy(capture(&long), vec![source("notepad.exe")]);
    app.chord('v');
    app.type_text("more ");
    app.until("the paste", |app| app.text().len() > 100);
    app.press(Key::Escape);
    app.left();
    assert_eq!(app.notice(), NOT_SAVED);
    assert_eq!(app.saved(), clips(&[("one", "")]));

    app.edit("one");
    assert!(app.text().contains("word word"));
    app.chord('a');
    app.type_text("short");
    app.press(Key::Escape);
    app.left();
    assert_eq!(app.notice(), "");
    assert_eq!(app.saved(), clips(&[("short", "")]));
    assert!(app.has_no_page());
}

// The second save goes on from the first one, though the window has not heard of that yet.
#[test]
fn an_edit_that_is_still_being_saved_can_go_on() {
    let app = App::on_clips(&["one"], Settings::default());
    let row = app.row("one");
    app.edit("one");
    app.type_text("not ");
    let (go, wait) = mpsc::channel::<()>();
    app.view.send(Job::With(Box::new(move |_| {
        let _ = wait.recv_timeout(PATIENCE);
        Box::new(|_| {})
    })));
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    let here = Here {
        clips: vec![row],
        ..Here::default()
    };
    assert!(app.view.run_on("edit", &here));
    app.arrived(Screen::Editor);
    assert_eq!(app.text(), "not one");
    app.type_text("or ");
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    go.send(()).unwrap();
    app.left();
    let saved = app.saved();
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert!(saved[0].0.contains("or ") && saved[0].0.contains("not "));
    assert!(app.has_no_page());
}

#[test]
fn a_field_copies_cuts_and_pastes_and_makes_no_clip_of_it() {
    let app = App::on_clips(&["one"], Settings::default());
    app.edit("one");
    app.chord('a');
    app.chord('c');
    app.until("the copy", |app| app.fake.calls().contains(&"write"));
    assert_eq!(app.fake.written(), [format("text/plain", "one")]);
    assert_eq!(app.text(), "one");
    app.chord('x');
    app.until("the cut", |app| app.text().is_empty());
    app.chord('v');
    app.chord('v');
    app.until("the paste", |app| app.text() == "oneone");
    app.press(Key::Escape);
    app.left();
    assert_eq!(app.saved(), clips(&[("oneone", "")]));
}

#[test]
fn nothing_is_cut_that_the_clipboard_did_not_take() {
    let app = App::on_clips(&["one"], Settings::default());
    app.edit("one");
    app.chord('a');
    app.fake.keep_busy(u32::MAX);
    app.chord('x');
    app.until("the reason", |app| app.notice().starts_with("Not copied"));
    assert_eq!(app.text(), "one");
    app.fake.refuse("text");
    app.chord('v');
    app.until("the reason", |app| app.notice().starts_with("Not pasted"));
    assert_eq!(app.text(), "one");
}

#[test]
fn a_paste_that_comes_after_the_editor_was_left_is_saved() {
    let app = App::on_clips(&["one"], Settings::default());
    app.edit("one");
    app.fake.copy(capture("late "), vec![source("notepad.exe")]);
    // Nothing that the clipboard answers is heard before the page is left.
    app.chord('v');
    app.view.close();
    app.left();
    assert_eq!(app.saved(), clips(&[("late one", "")]));
    assert!(app.has_no_page());
}

#[test]
fn a_command_tells_that_its_clip_is_gone() {
    let app = App::on_clips(&["one", "two"], Settings::default());
    let here = Here {
        clips: vec![app.row("one")],
        ..Here::default()
    };
    let id = here.clips[0].id;
    app.change(move |store| store.delete(&[id]).unwrap());
    for command in ["edit", "qr-code", "counts"] {
        app.view.end_notice(Cause::NotDone);
        assert!(app.view.run_on(command, &here));
        app.until("the reason", |app| {
            app.notice() == "That clip is no longer there."
        });
        assert_eq!(app.view.shown(), Screen::Clips);
    }
}

#[test]
fn the_commands_take_only_the_clips_that_they_can_use() {
    let app = App::on_clips(&["one", "two", "three"], Settings::default());
    for id in ["edit", "edit-outside", "find-replace", "qr-code", "counts"] {
        assert!(!app.run(id, &[]), "{id}");
        assert!(!app.run(id, &["one", "two"]), "{id}");
    }
    assert!(!app.run("compare", &["one"]));
    assert!(!app.run("compare", &["one", "two", "three"]));
    app.wait();
    assert_eq!(app.view.shown(), Screen::Clips);
}

#[test]
fn find_and_replace_opens_the_editor_or_goes_to_its_search() {
    let app = App::on_clips(&["one two"], Settings::default());
    assert!(app.run("find-replace", &["one two"]));
    app.arrived(Screen::Editor);
    let is_finding = |app: &App| app.window().global::<Editor>().get_searching();
    app.until("the search", is_finding);
    app.until("its keys", |app| {
        app.footer()
            == [
                format!("{} next place", readable("Enter")),
                format!("{} previous place", readable("Shift+Enter")),
                "Esc back".into(),
            ]
    });
    app.type_text("two");
    let window = app.window();
    assert_eq!(window.global::<Editor>().get_wanted(), "two");

    app.press(Key::Escape);
    app.until("the text", |app| !is_finding(app));
    app.until("its keys", |app| {
        app.footer()
            == [
                format!("{CTRL}+F find"),
                format!("{CTRL}+Z undo"),
                "Esc back".into(),
            ]
    });
    assert!(app.view.run_on("find-replace", &Here::default()));
    app.until("the search", is_finding);
    app.press(Key::Escape);
    app.press(Key::Escape);
    app.left();
    assert_eq!(app.saved(), clips(&[("one two", "")]));
}

#[test]
fn two_clips_are_compared_with_the_older_one_on_the_left() {
    let app = App::on_clips(&["same\nold", "same\nnew"], Settings::default());
    let rows = app.read(|store| store.recent(9, None).unwrap());
    let id = rows[1].id;
    app.change(move |store| store.set_title(id, Some("Before")).unwrap());
    let here = Here {
        clips: app.read(|store| store.recent(9, None).unwrap()),
        ..Here::default()
    };
    assert!(app.view.run_on("compare", &here));
    app.arrived(Screen::Compare);
    let window = app.window();
    let compare = window.global::<Compare>();
    app.until("the lines", |_| compare.get_rows().row_count() == 2);
    assert_eq!(compare.get_sentence(), "");
    assert_eq!(compare.get_changes().row_count(), 1);
    assert_eq!(compare.get_left_name(), "Before");
    let offset = hoardling_sys::utc_offset_minutes(rows[0].used_at);
    let moment = Lang::new("en", &[]).moment(rows[0].used_at, offset);
    assert_eq!(compare.get_right_name(), moment.as_str());
    assert_eq!(
        app.footer(),
        ["Down next change", "Up previous change", "Esc back"]
    );

    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    assert_eq!(compare.get_rows().row_count(), 0);
    assert_eq!(compare.get_left_name(), "");

    // Without clips, as after a question.
    app.view.go(Screen::Compare, "");
    app.arrived(Screen::Compare);
    let why = "Only text can be compared, and at least one of the two clips has none.";
    assert_eq!(compare.get_sentence(), why);
    assert_eq!(app.footer(), ["Esc back"]);
}

#[test]
fn a_clip_is_shown_as_a_code() {
    let app = App::on_clips(&["https://example.org/"], Settings::default());
    assert!(app.run("qr-code", &["https://example.org/"]));
    app.arrived(Screen::Qr);
    let window = app.window();
    let qr = window.global::<Qr>();
    app.until("the code", |_| qr.get_code().size().width > 0);
    assert_eq!(qr.get_text(), "https://example.org/");
    assert_eq!(qr.get_sentence(), "");
    assert_eq!(app.footer(), ["Esc back"]);

    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    assert_eq!(qr.get_code().size().width, 0);
    assert_eq!(qr.get_text(), "");
    qr.invoke_resized(400);
    assert_eq!(qr.get_code().size().width, 0);
}

#[test]
fn the_counts_of_a_clip_are_told() {
    let app = App::on_clips(&["one two"], Settings::default());
    assert!(app.run("counts", &["one two"]));
    app.until("the counts", |app| {
        app.notice() == "7 characters, 2 words, 1 line, 7 bytes"
    });
}

#[test]
fn what_an_earlier_run_left_in_another_program_is_told_at_the_start() {
    let app = App::new();
    let file = external::folder(app.dir.path()).join("editing/old/clip.txt");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "not taken over").unwrap();
    editor::sweep(&app.view);
    app.view.open();
    let notice = app.notice();
    assert!(notice.contains("clip.txt"), "{notice}");
    assert!(file.exists());
}

fn with_programs(text: Option<&Path>, image: Option<&Path>) -> Settings {
    let name = |path: &Path| path.to_str().unwrap().to_string();
    Settings {
        outside_editor: OutsideEditor {
            text: text.map(name),
            image: image.map(name),
        },
        ..Settings::default()
    }
}

// The machines that run the tests for Windows do so as administrator, a person's own mostly does not.
#[cfg(windows)]
#[test]
fn an_administrator_opens_no_other_program() {
    let missing = Path::new("C:\\no such program.exe");
    let app = App::on_clips(&["one"], with_programs(Some(missing), None));
    assert!(app.run("edit-outside", &["one"]));
    app.until("the reason", |app| !app.notice().is_empty());
    let lang = Lang::new("en", &[]);
    if app.notice() == lang.say("external.elevated", &[]) {
        assert_eq!(app.view.shown(), Screen::Clips);
    } else {
        assert_eq!(app.notice(), lang.say("external.no-program", &[]));
    }
}

#[cfg(unix)]
mod outside {
    use super::*;
    use i_slint_backend_testing::mock_elapsed_time;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    use tempfile::TempDir;

    /// A program that gets the file as `$1`.
    fn program(script: &str) -> (TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pencil");
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o700)).unwrap();
        (dir, path)
    }

    impl App {
        /// `until` while the seconds go by in which the file is looked at.
        fn in_time(&self, what: &str, done: impl Fn(&App) -> bool) {
            self.until(what, |app| {
                mock_elapsed_time(Duration::from_millis(100));
                done(app)
            });
        }

        fn is_outside(&self) -> bool {
            !self.window().global::<Editor>().get_outside().is_empty()
        }
    }

    #[test]
    fn what_another_program_saves_is_taken_over_also_while_the_window_is_hidden() {
        for hides in [false, true] {
            let (_dir, pencil) = program("printf outside > \"$1\"");
            let app = App::on_clips(&["one"], with_programs(Some(&pencil), None));
            assert!(app.run("edit-outside", &["one"]));
            app.arrived(Screen::Editor);
            app.until("the program", App::is_outside);
            let window = app.window();
            let outside = window.global::<Editor>().get_outside();
            assert!(outside.contains("pencil"), "{outside}");
            app.until("no other key", |app| app.footer() == ["Esc back"]);
            if hides {
                app.view.close();
                app.until("the page is left", |app| app.view.shown() == Screen::Clips);
                app.in_time("the end", App::has_no_page);
            } else {
                app.in_time("the end", |app| !app.is_outside());
                assert_eq!(app.text(), "outside");
                app.type_text("from ");
                app.press(Key::Escape);
                app.left();
            }
            let text = if hides { "outside" } else { "from outside" };
            assert_eq!(app.saved(), clips(&[(text, "")]));
            assert!(app.has_no_page());
            assert!(!app.dir.path().join("editing").exists());
        }
    }

    #[test]
    fn an_edit_goes_to_the_other_program_and_nothing_can_be_typed_until_it_is_finished() {
        let (_dir, pencil) = program("exec sleep 5");
        let app = App::on_clips(&["one"], with_programs(Some(&pencil), None));
        app.edit("one");
        app.type_text("not ");
        assert!(app.view.run_on("edit-outside", &Here::default()));
        app.until("the program", App::is_outside);
        assert_eq!(app.saved(), clips(&[("not one", "")]));
        let folder = app.dir.path().join("editing");
        let sessions = std::fs::read_dir(&folder).unwrap().flatten();
        let mut files = sessions.map(|entry| entry.path().join("clip.txt"));
        let file = files.find(|file| file.exists()).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "not one");
        app.type_text("x");
        assert_eq!(app.text(), "not one");

        app.window().global::<Editor>().invoke_finished();
        app.in_time("the end", |app| !app.is_outside());
        assert!(!folder.exists());
        app.type_text("x");
        assert!(app.text().contains('x'));
    }

    #[test]
    fn what_another_program_saved_is_named_when_there_was_no_history_for_it() {
        let (_dir, pencil) = program("sleep 1; printf outside > \"$1\"");
        let app = App::on_clips(&["one"], with_programs(Some(&pencil), None));
        assert!(app.run("edit-outside", &["one"]));
        app.arrived(Screen::Editor);
        app.until("the program", App::is_outside);
        app.close_the_history();
        app.view.close();
        app.in_time("the end", App::has_no_page);
        // That the history is not open stands in front of it.
        app.notice_later();
        app.view.end_notice(Cause::HistoryTrouble);
        let notice = app.notice();
        assert!(notice.contains("clip.txt"), "{notice}");
    }

    #[test]
    fn a_picture_comes_back_to_the_list_when_the_other_program_is_done() {
        let mut png = Vec::new();
        let picture = png::Encoder::new(&mut png, 1, 1).write_header();
        picture.unwrap().write_image_data(&[9]).unwrap();
        let mut store = Store::in_memory().unwrap();
        let clip = Capture {
            formats: vec![hoardling_core::Format {
                name: "image/png".into(),
                data: png,
            }],
            ..capture("")
        };
        store.add(&clip).unwrap();
        let (_dir, brush) = program("exec sleep 5");
        let app = App::with(store, with_programs(None, Some(&brush)));
        app.view.open();
        app.until("the clip", |app| app.lines().len() == 1);
        app.select(0);
        assert!(app.view.run_on("edit-outside", &app.view.marked()));
        app.arrived(Screen::Editor);
        app.until("the program", |app| app.dir.path().join("editing").exists());
        app.window().global::<Editor>().invoke_finished();
        app.in_time("the end", |app| app.view.shown() == Screen::Clips);
        app.arrived(Screen::Clips);
        app.wait();
        assert!(app.window().get_searching());
        assert!(app.has_no_page());
        assert_eq!(app.read(|store| store.clips().unwrap()), 1);
    }

    #[test]
    fn a_program_that_does_not_start_is_told_and_the_text_stays_here() {
        let missing = Path::new("/no/such/program");
        let app = App::on_clips(&["one"], with_programs(Some(missing), None));
        assert!(app.run("edit-outside", &["one"]));
        app.arrived(Screen::Editor);
        let why = Lang::new("en", &[]).say("external.no-program", &[]);
        app.until("the reason", |app| app.notice() == why);
        assert!(!app.is_outside());
        assert_eq!(app.text(), "one");
        app.press(Key::Escape);
        app.left();
        assert!(app.has_no_page());
    }
}
