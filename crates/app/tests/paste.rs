//! Pasting with the real window, worker, store and thread of the clipboard, on a clipboard in memory.

mod desk;

use desk::*;
use hoardling::commands::Here;
use hoardling::settings::{ClickDoes, DoubleClickDoes, EnterDoes, Settings};
use hoardling::worker::Job;
use hoardling::{Commands, Frame, Screen, help};
use hoardling_core::{Capture, Format, Store};
use hoardling_sys::keystroke::Keystroke;
use hoardling_sys::{Blocked, Event, Platform};
use i_slint_backend_testing::{AccessibleRole, ElementQuery, mock_elapsed_time};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, Global};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

const PASTE: &str = if cfg!(target_os = "macos") {
    "Cmd+V"
} else {
    "Ctrl+V"
};

fn with(change: impl FnOnce(&mut Settings)) -> Settings {
    let mut settings = Settings::default();
    change(&mut settings);
    settings
}

/// The window is open on these clips, the last one on top and marked.
fn open(settings: Settings, texts: &[&str]) -> App {
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.on_event(HOTKEY);
    for (n, text) in texts.iter().enumerate() {
        app.copy(text);
        app.until("the copy", |app| app.lines().len() == n + 1);
    }
    app.window().set_selected(0);
    // Clicks and Enter count again.
    pause();
    app
}

fn pause() {
    mock_elapsed_time(Duration::from_millis(501));
}

fn keys(name: &str) -> Vec<Keystroke> {
    vec![Keystroke::parse(name).unwrap()]
}

impl App {
    /// These clips, in this order.
    fn here(&self, lines: &[&str]) -> Here {
        let (window, all) = (self.window(), self.lines());
        let row = |line: &&str| {
            let at = all.iter().position(|one| one == line).unwrap();
            window.set_selected(at as i32);
            self.view.marked().clips.remove(0)
        };
        Here {
            clips: lines.iter().map(row).collect(),
            ..Here::default()
        }
    }

    fn run(&self, id: &str, lines: &[&str]) {
        assert!(self.view.run_on(id, &self.here(lines)), "{id}");
    }

    /// The text on the clipboard at each paste so far.
    fn pasted(&self) -> Vec<String> {
        let mut sent = self.fake.sent();
        sent.retain(|sent| sent.keys == keys(PASTE));
        let text = |formats: &[Format]| {
            let text = formats.iter().find(|format| format.name == "text/plain");
            text.map(|format| String::from_utf8(format.data.clone()).unwrap())
        };
        let texts = sent.iter().map(|sent| text(&sent.clipboard));
        texts.map(Option::unwrap_or_default).collect()
    }

    /// These and nothing else.
    fn pastes(&self, texts: &[&str]) {
        self.until("the paste", |app| app.pasted().len() >= texts.len());
        self.wait();
        assert_eq!(self.pasted(), texts);
    }

    fn pastes_nothing(&self) {
        self.wait();
        assert!(self.fake.sent().is_empty());
        assert_eq!(self.fake.written(), []);
    }

    fn says(&self, words: &str) {
        self.until(words, |app| {
            let window = app.view.window();
            window.is_some_and(|window| window.get_notice().contains(words))
        });
    }

    /// With the pointer, in the middle of the row.
    fn click(&self, row: usize) {
        let window = self.window();
        let rows = ElementQuery::from_root(&window)
            .match_accessible_role(AccessibleRole::ListItem)
            .find_all();
        let mut rows = rows.into_iter();
        let row = rows
            .find(|found| found.accessible_item_index() == Some(row))
            .expect("a row");
        let (at, size) = (row.absolute_position(), row.size());
        let position =
            slint::LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            window.window().dispatch_event(event);
        }
        settle();
    }

    /// A question has taken the place of the clips.
    fn asks(&self, hint: &str) {
        self.until(hint, |app| {
            // It opens for the question if it is closed.
            let hints = app.view.window().map(|w| Frame::get(&w).get_hint());
            app.view.shown() == Screen::Commands && hints.is_some_and(|at| at == hint)
        });
        self.press(Key::Shift);
        pause();
    }

    /// The history does nothing until the answer is dropped, as during an import.
    fn hold_history(&self) -> Sender<()> {
        let (held, wait) = mpsc::channel();
        self.view.send(Job::Read(Box::new(move |_| {
            let _ = wait.recv();
            Box::new(|_| {})
        })));
        held
    }

    /// The person clicks into another program, and our window stays open.
    fn go_elsewhere(&self) {
        self.view.on_focus(false);
        self.fake.put_in_front(Some(2));
    }

    /// Enter on the command in the command list, for the marked clip.
    fn choose_command(&self, id: &str) {
        let lang = self.view.lang();
        let name = lang.label(help::entry(id).unwrap());
        self.type_text(&format!(">{name}"));
        self.until(id, |app| {
            let marked = Commands::get(&app.window()).get_marked_id();
            app.view.shown() == Screen::Commands && marked == id
        });
        pause();
        self.press(Key::Return);
    }

    /// An empty history takes the place of this one.
    fn change_history(&self) {
        self.view.send(Job::Reopen(Box::new(|| {
            let store = Store::in_memory().unwrap();
            (Some(store), Box::new(|_| {}))
        })));
    }

    fn open_again(&self, lines: usize) {
        self.view.on_event(HOTKEY);
        self.until("the rows", |app| app.lines().len() == lines);
        pause();
    }
}

#[test]
fn enter_does_what_the_setting_says() {
    for does in [
        EnterDoes::Paste,
        EnterDoes::PastePlain,
        EnterDoes::PasteEnter,
        EnterDoes::CopyOnly,
    ] {
        let app = open(with(|s| s.enter_does = does), &["one", "two"]);
        app.press(Key::DownArrow);
        app.press(Key::Return);
        assert!(!app.view.is_open(), "{does:?}");
        app.until("the clip", |app| !app.fake.written().is_empty());
        app.wait();
        let formats = if does == EnterDoes::PastePlain { 1 } else { 2 };
        assert_eq!(app.fake.written().len(), formats, "{does:?}");
        assert_eq!(app.fake.written()[0], format("text/plain", "one"));
        let sent: Vec<_> = app.fake.sent().into_iter().map(|sent| sent.keys).collect();
        let expected = match does {
            EnterDoes::CopyOnly => vec![],
            EnterDoes::PasteEnter => vec![keys(PASTE), keys("Enter")],
            _ => vec![keys(PASTE)],
        };
        assert_eq!(sent, expected, "{does:?}");
    }
}

#[test]
fn the_key_for_plain_text_and_the_number_of_a_row_paste_whatever_enter_does() {
    let settings = with(|s| s.enter_does = EnterDoes::CopyOnly);
    let app = open(settings, &["one", "two"]);
    app.hold(Key::Shift);
    app.press(Key::Return);
    app.pastes(&["two"]);
    assert_eq!(app.fake.written().len(), 1);
    app.open_again(2);
    app.release(Key::Shift);
    // On macOS Slint says Control for Cmd.
    app.hold(Key::Control);
    app.press('2');
    app.pastes(&["two", "one"]);
}

#[test]
fn a_click_does_what_the_setting_says_and_an_arrow_key_only_moves() {
    for does in [ClickDoes::Select, ClickDoes::CopyOnly, ClickDoes::Paste] {
        let app = open(with(|s| s.click_does = does), &["one", "two", "three"]);
        app.press(Key::DownArrow);
        app.press(Key::DownArrow);
        app.pastes_nothing();
        app.click(1);
        match does {
            ClickDoes::Select => app.pastes_nothing(),
            ClickDoes::CopyOnly => {
                app.says("Copied.");
                assert_eq!(app.fake.written()[0], format("text/plain", "two"));
                assert!(app.fake.sent().is_empty());
            }
            ClickDoes::Paste => {
                assert!(!app.view.is_open());
                app.pastes(&["two"]);
                continue;
            }
        }
        // The next click has to find every clip in its place.
        app.wait();
        assert!(app.view.is_open());
        assert_eq!(app.lines(), ["three", "two", "one"]);
    }
}

#[test]
fn a_double_click_does_what_the_setting_says_with_the_clip_that_was_clicked() {
    for (click, twice) in [
        (ClickDoes::Select, DoubleClickDoes::Paste),
        (ClickDoes::CopyOnly, DoubleClickDoes::Paste),
        (ClickDoes::Select, DoubleClickDoes::CopyOnly),
    ] {
        let settings = with(|s| {
            s.click_does = click;
            s.double_click_does = twice;
        });
        let app = open(settings, &["one", "two", "three"]);
        app.click(1);
        app.click(1);
        assert!(!app.view.is_open());
        if twice == DoubleClickDoes::Paste {
            app.pastes(&["two"]);
        } else {
            app.until("the clip", |app| !app.fake.written().is_empty());
            app.wait();
            assert!(app.fake.sent().is_empty());
        }
        assert_eq!(app.fake.written()[0], format("text/plain", "two"));
    }
}

#[test]
fn several_clips_go_in_the_order_in_which_they_were_picked() {
    let settings = with(|s| s.paste_separator = " + ".into());
    let app = open(settings, &["one", "two", "three", "four"]);
    app.run("paste", &["two", "four", "one"]);
    assert!(!app.view.is_open());
    app.pastes(&["two", "four", "one"]);
    let to = Platform::target(&app.fake).unwrap();
    assert!(app.fake.sent().iter().all(|sent| sent.to == to));

    app.open_again(4);
    app.run("paste-joined", &["three", "two"]);
    app.pastes(&["two", "four", "one", "three + two"]);
}

#[test]
fn enter_comes_once_after_several_clips() {
    let app = open(Settings::default(), &["one", "two"]);
    app.run("paste-enter", &["one", "two"]);
    app.until("Enter", |app| app.fake.sent().len() == 3);
    app.pastes(&["one", "two"]);
    assert_eq!(app.fake.sent()[2].keys, keys("Enter"));
}

#[test]
fn plain_by_default_swaps_the_two_commands() {
    let app = open(with(|s| s.plain_by_default = true), &["one"]);
    app.run("paste", &["one"]);
    app.pastes(&["one"]);
    assert_eq!(app.fake.written().len(), 1);
    app.open_again(1);
    app.run("paste-plain", &["one"]);
    app.pastes(&["one", "one"]);
    assert_eq!(app.fake.written().len(), 2);
}

#[test]
fn a_paste_that_misses_its_window_is_said_and_the_text_stays() {
    let settings = with(|s| s.paste_delay = 500);
    let app = open(settings, &["one", "two", "three"]);
    app.run("paste", &["one", "two", "three"]);
    app.until("the first one", |app| app.pasted().len() == 1);
    app.fake.put_in_front(Some(2));
    let tries = |app: &App| app.fake.calls().iter().filter(|c| **c == "paste").count();
    app.until("the second one", |app| tries(app) == 2);
    app.pastes(&["one"]);
    // The person may be typing there by now.
    assert!(!app.view.is_open());
    app.view.on_event(HOTKEY);
    app.says("not pasted");
    app.says("Pasted 1 of 3 clips.");
    assert_eq!(app.fake.written()[0], format("text/plain", "two"));
}

#[test]
fn a_command_without_our_window_is_for_the_app_in_front_and_leaves_the_window_closed() {
    let app = open(Settings::default(), &["one"]);
    let here = app.here(&["one"]);
    app.view.close();
    app.fake.put_in_front(Some(2));
    assert!(app.view.run_on("paste", &here));
    app.pastes(&["one"]);
    let second = Platform::target(&app.fake).unwrap();
    assert_eq!(app.fake.sent()[0].to, second);
    assert!(!app.view.is_open());

    app.fake.block(Blocked::NotInFront);
    let writes = |app: &App| app.fake.calls().iter().filter(|c| **c == "write").count();
    assert!(app.view.run_on("paste", &here));
    app.until("the clip", |app| writes(app) == 2);
    app.wait();
    assert!(!app.view.is_open());
    // Whoever missed the words on the screen finds them here.
    app.view.on_event(Event::TrayOpen);
    app.says("not pasted");
}

#[test]
fn a_copy_leaves_the_other_app_alone_and_the_clip_in_its_place() {
    let app = open(Settings::default(), &["one", "two"]);
    app.run("copy-only", &["one"]);
    assert!(!app.view.is_open());
    app.until("the clip", |app| !app.fake.written().is_empty());
    app.open_again(2);
    app.wait();
    assert_eq!(app.lines(), ["two", "one"]);
    assert_eq!(app.fake.written()[0], format("text/plain", "one"));
    assert!(app.fake.sent().is_empty());
    app.run("copy-only", &["one", "two"]);
    app.says("one clip at a time");
}

#[test]
fn a_line_pastes_one_clip_for_each_press() {
    let app = open(Settings::default(), &["one", "two", "three"]);
    app.run("paste-next", &["one"]);
    app.says("No clip is in line.");
    app.run("paste-in-turn", &["two", "one", "three"]);
    app.says("Clips in line: 3.");
    app.pastes_nothing();
    app.view.close();
    let next = |app: &App| assert!(app.view.run_on("paste-next", &Here::default()));
    next(&app);
    app.pastes(&["two"]);
    app.fake.put_in_front(Some(2));
    next(&app);
    app.pastes(&["two", "one"]);
    let to = |at: usize| app.fake.sent()[at].to.clone();
    assert_ne!(to(0), to(1));

    // Another line takes the place of the one before it.
    app.open_again(3);
    app.run("paste-in-turn", &["three"]);
    app.view.close();
    next(&app);
    app.pastes(&["two", "one", "three"]);
    next(&app);
    app.wait();
    assert_eq!(app.pasted().len(), 3);
}

/// Makes a template of the clip on top.
fn template(app: &App) {
    let here = app.view.marked();
    assert!(app.view.run_on("make-template", &here));
    app.until("the template", |app| app.view.marked().clips[0].template);
}

#[test]
fn a_template_asks_while_the_window_is_open_and_is_filled_in() {
    let written = "{=ask:Name} and {=ask:Name}";
    let app = open(Settings::default(), &["one", written]);
    app.press(Key::Return);
    app.pastes(&[written]);

    app.open_again(2);
    template(&app);
    app.says("filled in");
    app.press(Key::Return);
    app.asks("Name?");
    app.type_text("Ada");
    app.press(Key::Return);
    app.pastes(&[written, "Ada and Ada"]);
    assert!(!app.view.is_open());

    app.open_again(2);
    template_off(&app);
    app.press(Key::Return);
    app.until("the paste", |app| app.pasted().len() == 3);
    assert_eq!(app.pasted()[2], written);
}

fn template_off(app: &App) {
    let here = app.view.marked();
    assert!(app.view.run_on("make-template", &here));
    app.until("the text", |app| !app.view.marked().clips[0].template);
}

#[test]
fn one_question_follows_another_and_the_answers_go_where_they_belong() {
    let app = open(Settings::default(), &["{=ask:Name} from {=ask:Town}"]);
    template(&app);
    app.choose_command("paste-plain");
    for (hint, answer) in [("Name?", "Ada"), ("Town?", "London")] {
        app.asks(hint);
        assert_eq!(app.window().get_query(), "");
        app.type_text(answer);
        app.press(Key::Return);
    }
    app.pastes(&["Ada from London"]);
    assert!(!app.view.is_open());

    // Esc at the second one goes back to the clips.
    app.open_again(1);
    app.press(Key::Return);
    app.asks("Name?");
    app.press(Key::Return);
    app.asks("Town?");
    app.press(Key::Escape);
    app.until("the clips", |app| app.view.shown() == Screen::Clips);
    app.wait();
    assert_eq!(app.pasted().len(), 1);
}

#[test]
fn leaving_the_question_pastes_nothing() {
    let app = open(Settings::default(), &["{=ask:Name}"]);
    template(&app);
    app.press(Key::Return);
    app.asks("Name?");
    app.press(Key::Escape);
    app.until("the clips", |app| app.view.shown() == Screen::Clips);
    app.pastes_nothing();
    assert!(app.view.is_open());
}

#[test]
fn a_question_that_comes_after_the_window_has_closed_is_not_asked() {
    let app = open(Settings::default(), &["{=ask:Name}"]);
    template(&app);
    app.press(Key::Return);
    app.view.close();
    app.pastes_nothing();
    assert!(!app.view.is_open());
    // The last command counts.
    app.open_again(1);
    app.view.run_on("paste", &app.view.marked());
    app.view.run_on("paste-in-turn", &app.view.marked());
    app.asks("Name?");
    app.press(Key::Return);
    app.says("Clips in line: 1.");
    app.pastes_nothing();
}

#[test]
fn the_questions_for_a_line_come_before_its_first_clip() {
    let app = open(Settings::default(), &["one", "Dear {=ask:Name}"]);
    template(&app);
    app.run("paste-in-turn", &["one", "Dear {=ask:Name}"]);
    app.asks("Name?");
    app.type_text("Ada");
    app.press(Key::Return);
    app.says("Clips in line: 2.");
    app.view.close();
    for count in 1..=2 {
        app.view.run_on("paste-next", &Here::default());
        app.until("the paste", |app| app.pasted().len() == count);
    }
    app.pastes(&["one", "Dear Ada"]);
}

#[test]
fn a_clip_with_line_breaks_is_typed_after_a_yes() {
    let app = open(Settings::default(), &["one", "two\nthree"]);
    app.choose_command("type-out");
    app.asks("Type the clip?");
    app.press(Key::DownArrow);
    app.press(Key::Return);
    app.until("the clips", |app| app.view.shown() == Screen::Clips);
    app.wait();
    assert_eq!(app.fake.typed(), "");

    pause();
    app.choose_command("type-out");
    app.asks("Type the clip?");
    app.press(Key::Return);
    app.until("the text", |app| app.fake.typed() == "two\nthree");
    assert!(!app.view.is_open());
    // Nothing else has to be asked first.
    app.open_again(2);
    app.run("type-out", &["one"]);
    app.until("the text", |app| app.fake.typed() == "two\nthreeone");
    app.pastes_nothing();
}

#[test]
fn files_are_pasted_as_paths_and_names() {
    let app = open(Settings::default(), &["one"]);
    let files = Capture {
        formats: vec![format("text/uri-list", "file:///home/a%20b.txt")],
        ..capture("")
    };
    app.fake.copy(files, vec![source("files.exe")]);
    app.view.on_event(Event::ClipboardChanged);
    app.until("the file", |app| app.lines().len() == 2);
    app.window().set_selected(0);
    let here = app.view.marked();
    app.view.run_on("paste-paths", &here);
    app.pastes(&["/home/a b.txt"]);
    app.view.run_on("paste-names", &here);
    app.pastes(&["/home/a b.txt", "a b.txt"]);

    app.open_again(2);
    let text = app.here(&["one"]);
    for id in ["paste-paths", "paste-names", "open-folder"] {
        assert!(!app.view.run_on(id, &text), "{id}");
    }
}

const MOVED: &str = "Not pasted: another window was chosen meanwhile. Try again.";
const CLOSED: &str = "Not pasted: the window of Hoardling was closed meanwhile. Try again.";
const TOO_LATE: &str = "Not pasted: it took too long. Try again.";

#[test]
fn a_template_that_was_ready_late_goes_into_no_other_app() {
    for written in ["{=ask:Name}", "<{=clipboard}>"] {
        for closes in [true, false] {
            let app = open(Settings::default(), &[written]);
            template(&app);
            let held = app.hold_history();
            app.press(Key::Return);
            if closes {
                app.view.close();
                app.fake.put_in_front(Some(2));
                app.view.on_event(HOTKEY);
            } else {
                app.go_elsewhere();
            }
            drop(held);
            app.says(if closes { CLOSED } else { MOVED });
            app.pastes_nothing();
            assert_eq!(app.view.shown(), Screen::Clips);
        }
    }
}

#[test]
fn an_answer_goes_into_no_other_app() {
    let app = open(Settings::default(), &["{=ask:Name}"]);
    template(&app);
    app.press(Key::Return);
    app.asks("Name?");
    // The window learns which app comes to the front meanwhile.
    app.go_elsewhere();
    app.fake.remember_target();
    app.view.on_focus(true);
    app.type_text("Ada");
    app.press(Key::Return);
    app.says(MOVED);
    app.pastes_nothing();
    assert_eq!(app.view.shown(), Screen::Clips);

    // Clips in line are for any window.
    app.view.run_on("paste-in-turn", &app.view.marked());
    app.asks("Name?");
    app.go_elsewhere();
    app.fake.remember_target();
    app.view.on_focus(true);
    app.press(Key::Return);
    app.says("Clips in line: 1.");
}

#[test]
fn the_time_counts_from_enter_and_after_a_question_from_the_answer() {
    let late = Duration::from_millis(2100);
    let app = open(Settings::default(), &["{=ask:Name}"]);
    template(&app);
    app.press(Key::Return);
    app.asks("Name?");
    thread::sleep(late);
    app.type_text("Ada");
    app.press(Key::Return);
    app.pastes(&["Ada"]);

    let app = open(Settings::default(), &["{=date}"]);
    template(&app);
    let held = app.hold_history();
    app.press(Key::Return);
    thread::sleep(late);
    drop(held);
    app.says(TOO_LATE);
    app.pastes_nothing();
    // The same key works again.
    app.press(Key::Return);
    app.until("the paste", |app| app.pasted().len() == 1);
}

#[test]
fn a_question_does_not_come_late_over_something_else() {
    let app = open(Settings::default(), &["{=ask:Name}"]);
    template(&app);
    let held = app.hold_history();
    app.press(Key::Return);
    app.type_text("abc");
    thread::sleep(Duration::from_millis(2100));
    drop(held);
    app.says(TOO_LATE);
    app.wait();
    assert_eq!(app.view.shown(), Screen::Clips);
    assert_eq!(app.window().get_query(), "abc");
}

#[test]
fn a_clip_that_is_given_up_with_esc_is_told_as_that() {
    for (id, said) in [("paste", "Not pasted"), ("copy-only", "Not copied")] {
        let app = open(Settings::default(), &["{=ask:Name}"]);
        template(&app);
        let held = app.hold_history();
        assert!(app.view.run_on(id, &app.view.marked()));
        app.press(Key::Escape);
        assert!(!app.view.is_open());
        drop(held);
        app.wait();
        app.view.on_event(HOTKEY);
        let why = CLOSED.trim_start_matches("Not pasted");
        app.says(&format!("{said}{why}"));
        app.pastes_nothing();
    }
}

#[test]
fn what_goes_wrong_after_an_answer_brings_our_window_back() {
    let app = open(Settings::default(), &["{=ask:Name}"]);
    template(&app);
    let here = app.view.marked();
    app.view.close();
    assert!(app.view.run_on("paste", &here));
    app.asks("Name?");
    app.fake.block(Blocked::NoTarget);
    app.type_text("Ada");
    app.press(Key::Return);
    app.says("there is no window to paste into");
}

#[test]
fn a_question_for_a_command_without_our_window_opens_it() {
    let app = open(Settings::default(), &["{=ask:Name}"]);
    template(&app);
    let here = app.view.marked();
    app.view.close();
    assert!(app.view.run_on("paste", &here));
    app.asks("Name?");
    app.type_text("Ada");
    app.press(Key::Return);
    app.pastes(&["Ada"]);
    assert!(!app.view.is_open());
}

#[test]
fn a_key_that_waits_for_the_rows_is_for_the_app_that_was_in_front_then() {
    let app = open(Settings::default(), &["one"]);
    let enter_too_soon = || {
        app.view.close();
        let held = app.hold_history();
        app.view.on_event(HOTKEY);
        app.press(Key::Return);
        held
    };
    let held = enter_too_soon();
    app.go_elsewhere();
    drop(held);
    app.until("the rows", |app| app.lines().len() == 1);
    app.pastes_nothing();
    assert!(app.view.is_open());

    let held = enter_too_soon();
    thread::sleep(Duration::from_millis(2100));
    drop(held);
    app.says(TOO_LATE);
    app.pastes_nothing();
    assert!(app.view.is_open());

    drop(enter_too_soon());
    app.pastes(&["one"]);
}

/// Also the key that a person has given to a command.
#[test]
fn every_command_that_sends_a_clip_waits_for_the_one_that_is_searched() {
    for id in ["paste", "paste-enter", "copy-only", "type-out"] {
        let app = open(
            with(|s| s.keys.bind(id, Some("F6")).unwrap()),
            &["alpha", "beta"],
        );
        let press_too_soon = || {
            let held = app.hold_history();
            app.type_text("alpha");
            app.press(Key::F6);
            // The window closes for the first one, so this has nothing to do any more.
            app.press(Key::F6);
            held
        };
        let held = press_too_soon();
        thread::sleep(Duration::from_millis(2100));
        drop(held);
        app.until("a sentence", |app| {
            app.window().get_notice().contains("it took too long")
        });
        app.pastes_nothing();
        assert_eq!(app.fake.typed(), "", "{id}");
        assert!(app.view.is_open());

        app.view.close();
        app.open_again(2);
        drop(press_too_soon());
        app.until(id, |app| {
            !app.fake.typed().is_empty() || !app.fake.written().is_empty()
        });
        app.wait();
        let written = app.fake.written();
        let got = written.first().map(|format| format.data.clone());
        let got = got.unwrap_or_else(|| app.fake.typed().into_bytes());
        assert_eq!(String::from_utf8(got).unwrap(), "alpha", "{id}");
        assert!(app.pasted().len() <= 1, "{id}");
    }
}

#[test]
fn a_move_that_waits_for_the_rows_is_no_click() {
    let app = open(with(|s| s.click_does = ClickDoes::Paste), &["one", "two"]);
    app.view.close();
    let held = app.hold_history();
    app.view.on_event(HOTKEY);
    app.press(Key::DownArrow);
    drop(held);
    app.until("the rows", |app| app.lines().len() == 2);
    assert_eq!(app.selected_line(), "one");
    app.pastes_nothing();
    assert!(app.view.is_open());
}

#[test]
fn a_click_with_a_key_held_only_selects() {
    let app = open(with(|s| s.click_does = ClickDoes::Paste), &["one", "two"]);
    for key in [Key::Shift, Key::Control] {
        app.hold(key);
        app.click(1);
        app.release(key);
        app.pastes_nothing();
        assert!(app.view.is_open());
        pause();
    }
    app.click(1);
    app.pastes(&["one"]);
}

#[test]
fn without_the_permission_our_window_opens_and_the_system_asks() {
    for (id, said) in [
        ("paste", "Copied, but Hoardling may not press"),
        ("type-out", "Nothing was typed: Hoardling does not have"),
    ] {
        let app = open(Settings::default(), &["one"]);
        let here = app.view.marked();
        app.view.close();
        app.fake.block(Blocked::NeedsPermission);
        assert!(app.view.run_on(id, &here));
        app.says(said);
        app.view.close();
        assert!(app.fake.calls().contains(&"ask_to_paste"), "{id}");
    }
}

#[test]
fn a_line_ends_when_another_takes_its_place_also_for_a_press_that_waits() {
    let settings = with(|s| s.paste_delay = 500);
    let app = open(settings, &["one", "two", "three"]);
    app.run("paste-in-turn", &["two", "one"]);
    let next = app.here(&["three"]);
    app.view.close();
    assert!(app.view.run_on("paste-next", &Here::default()));
    app.until("the first one", |app| !app.fake.written().is_empty());
    assert!(app.view.run_on("paste-in-turn", &next));
    app.wait();
    app.wait();
    assert_eq!(app.pasted(), [""; 0]);
    assert!(app.view.run_on("paste-next", &Here::default()));
    app.pastes(&["three"]);
}

#[test]
fn nothing_is_said_about_a_paste_that_ends_with_hoardling() {
    let app = open(with(|s| s.paste_delay = 500), &["one"]);
    app.press(Key::Return);
    app.until("the clip", |app| !app.fake.written().is_empty());
    app.view.quit();
    for _ in 0..3 {
        app.wait();
    }
    assert!(!app.view.is_open());
    assert!(app.fake.sent().is_empty());
    app.view.open();
    assert_eq!(app.window().get_notice(), "");
}

#[test]
fn a_paste_under_way_changes_no_order_in_the_next_history() {
    let app = open(with(|s| s.paste_delay = 700), &["one", "two"]);
    app.run("paste-enter", &["one"]);
    app.until("the keys", |app| !app.fake.sent().is_empty());
    app.view.send(Job::Reopen(Box::new(|| {
        let mut store = Store::in_memory().unwrap();
        for (before, text) in [(9000, "older"), (8000, "newer")] {
            let mut capture = capture(text);
            capture.at -= before;
            store.add(&capture).unwrap();
        }
        (Some(store), Box::new(|_| {}))
    })));
    app.view.on_event(HOTKEY);
    app.until("the other history", |app| app.lines().len() == 2);
    for _ in 0..4 {
        app.wait();
    }
    assert_eq!(app.lines(), ["newer", "older"]);
}

#[test]
fn another_history_gets_nothing_of_what_was_meant_for_this_one() {
    let settings = with(|s| s.paste_delay = 500);
    let app = open(settings, &["{=ask:Name}", "two", "three"]);
    app.run("paste-in-turn", &["two", "three"]);
    let next = |app: &App| assert!(app.view.run_on("paste-next", &Here::default()));
    next(&app);
    app.until("the first one", |app| !app.fake.written().is_empty());
    app.change_history();
    app.wait();
    app.wait();
    assert!(app.fake.sent().is_empty());
    app.view.on_event(Event::TrayOpen);
    app.says("another history was opened meanwhile");
    app.view.run_on("paste-next", &Here::default());
    app.says("No clip is in line.");
    assert!(app.fake.sent().is_empty());

    // A template that is being looked at for its questions.
    app.copy("{=ask:Name}");
    app.until("the copy", |app| app.lines().len() == 1);
    template(&app);
    let held = app.hold_history();
    app.run("paste", &["{=ask:Name}"]);
    app.change_history();
    drop(held);
    app.wait();
    assert_eq!(app.view.shown(), Screen::Clips);
    assert!(app.fake.sent().is_empty());
}
