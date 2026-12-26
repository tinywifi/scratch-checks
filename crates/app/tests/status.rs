//! What the status screen says and does in the app itself.

mod desk;

use desk::*;
use hoardling::health::{NotSaved, OpenFolder, Problem};
use hoardling::keymap::readable;
use hoardling::settings::{Loaded, PatternRule, Settings};
use hoardling::startup::LoginEntry;
use hoardling::worker::{ENDED_EARLY, Job};
use hoardling::{Commands, Condition, Frame, Screen};
use hoardling_core::{Rescue, Store};
use hoardling_sys::fake::Fake;
use hoardling_sys::{Blocked, Event};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, mock_elapsed_time};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;

const WELL: &str = "Everything works.";

/// Until a second Enter or click counts again.
fn pause() {
    mock_elapsed_time(Duration::from_millis(501));
}

impl App {
    fn arrived(&self, at: Screen) {
        self.until(&format!("the screen {at:?}"), |app| {
            let window = app.window();
            app.view.shown() == at && window.global::<Frame>().get_shown() == at
        });
        let event = WindowEvent::WindowActiveChanged(true);
        self.window().window().dispatch_event(event);
        settle();
        pause();
    }

    /// Opens the status screen and waits until the drive and the system have answered.
    fn see(&self) {
        self.view.go(Screen::Status, "");
        self.arrived(Screen::Status);
        let asking = |app: &App| {
            app.headline() == "Hoardling is still starting."
                || ["history", "backup"]
                    .map(|id| app.fact(id))
                    .contains(&"being looked up".into())
        };
        self.until("every answer", |app| !asking(app));
        pause();
    }

    fn headline(&self) -> String {
        let window = self.window();
        window.global::<Condition>().get_headline().into()
    }

    /// Without the one that says how the machine runs its tests.
    fn points(&self) -> Vec<String> {
        let window = self.window();
        let points = window.global::<Condition>().get_points();
        let ids = points.iter().map(|point| point.id.into());
        ids.filter(|id| id != "administrator").collect()
    }

    /// Empty if there is no such fact.
    fn fact(&self, id: &str) -> String {
        let window = self.window();
        let facts = window.global::<Condition>().get_facts();
        let found = facts.iter().find(|fact| fact.id == id);
        found.map_or(String::new(), |fact| fact.value.into())
    }

    fn notice(&self) -> String {
        self.window().get_notice().into()
    }

    fn footer(&self) -> Vec<(String, String)> {
        let keys = self.window().get_keys();
        keys.iter()
            .map(|k| (k.key.into(), k.action.into()))
            .collect()
    }

    fn click(&self, label: &str) {
        self.resize(720, 1200);
        let window = self.window();
        let screen = ElementHandle::find_by_element_type_name(&window, "StatusScreen").next();
        let buttons = screen.expect("the status screen").query_descendants();
        let buttons = buttons
            .match_accessible_role(AccessibleRole::Button)
            .find_all();
        let mut buttons = buttons.into_iter();
        let is_it = |part: &ElementHandle| part.accessible_label().is_some_and(|l| l == label);
        let button = buttons
            .find(is_it)
            .unwrap_or_else(|| panic!("no button {label}"));
        pause();
        let (at, size) = (button.absolute_position(), button.size());
        let position = LogicalPosition::new(at.x + size.width / 2.0, at.y + size.height / 2.0);
        let button = PointerEventButton::Left;
        for event in [
            WindowEvent::PointerMoved { position },
            WindowEvent::PointerPressed { position, button },
            WindowEvent::PointerReleased { position, button },
        ] {
            window.window().dispatch_event(event);
        }
        mock_elapsed_time(Duration::from_millis(5));
    }

    /// What the history in use answers.
    fn history<T: Send + 'static>(&self, ask: fn(&Store) -> T) -> T {
        let (answer, answers) = mpsc::channel();
        self.view.send(Job::With(Box::new(move |store| {
            let _ = answer.send(ask(store));
            Box::new(|_| {})
        })));
        answers.recv_timeout(PATIENCE).unwrap()
    }

    /// The labels of the question that is asked, once there is one.
    fn question(&self) -> Vec<String> {
        self.arrived(Screen::Commands);
        let window = self.window();
        let rows = window.global::<Commands>().get_rows();
        rows.iter().map(|row| row.label.into()).collect()
    }

    /// Picks this row of the question.
    fn choose(&self, index: usize) {
        for _ in 0..index {
            self.press(Key::DownArrow);
        }
        pause();
        self.press(Key::Return);
    }
}

fn app(settings: Settings) -> App {
    App::with(Store::in_memory().unwrap(), settings)
}

fn damaged_settings(text: &str) -> Loaded {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("settings.toml"), text).unwrap();
    Settings::load(dir.path())
}

#[test]
fn everything_works_and_the_facts_are_those_of_this_app() {
    let app = App::open_with(&["one", "two"]);
    app.see();
    assert_eq!(app.headline(), WELL);
    assert_eq!(app.points(), [""; 0]);
    assert_eq!(app.fact("recording"), "on");
    assert!(app.fact("history").starts_with("2 clips, "));
    app.copy("three");
    app.until("the new number", |app| {
        app.fact("history").starts_with("3 clips, ")
    });
    // Esc goes back to the clips.
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    app.until("the new clip", |app| app.lines() == ["three", "two", "one"]);
}

#[test]
fn the_command_list_leads_to_the_status_screen() {
    let app = App::open_with(&["one"]);
    app.type_text(">status");
    app.arrived(Screen::Commands);
    app.press(Key::Return);
    app.arrived(Screen::Status);
}

#[test]
fn a_pause_is_said_and_ends_with_its_button() {
    let app = app(Settings::default());
    app.view.pause(true);
    app.see();
    assert_eq!(app.headline(), "Recording is paused.");
    assert_eq!(
        (app.points(), app.fact("recording")),
        (vec!["paused".into()], String::new())
    );
    let window = app.window();
    let point = window
        .global::<Condition>()
        .get_points()
        .row_data(0)
        .unwrap();
    assert!(
        point.sentence.contains("paused since"),
        "{}",
        point.sentence
    );

    app.click("Resume recording");
    app.until("the end of the pause", |app| app.headline() == WELL);
    assert_eq!(app.fact("recording"), "on");
    app.view.on_event(Event::TrayPause);
    app.until("the next pause", |app| {
        app.headline() == "Recording is paused."
    });
}

#[test]
fn a_pause_that_does_not_end_is_still_one() {
    let app = app(Settings::default());
    app.view.pause(true);
    app.see();
    app.fake.refuse("resume");
    app.click("Resume recording");
    app.until("the reason", |app| {
        app.notice().contains("still not recorded")
    });
    app.until("both", |app| app.points() == ["not-started", "paused"]);
    assert_eq!(app.fact("recording"), "");
    app.fake.refuse_nothing();
    app.click("Resume recording");
    app.until("the end of the pause", |app| app.headline() == WELL);
}

#[test]
fn only_record_anyway_goes_on_without_the_settings() {
    let loaded = damaged_settings("skip_apps = ['Vault', 7]");
    let app = App::loaded(Fake::default(), Store::in_memory().unwrap(), loaded);
    app.see();
    assert_eq!(app.points()[0], "settings");
    assert_eq!(app.fact("recording"), "");
    // A pause and its end change nothing about it.
    app.view.pause(true);
    app.view.pause(false);
    app.wait();
    assert!(app.view.is_paused());
    assert_eq!(
        (app.points()[0].as_str(), app.fact("recording").as_str()),
        ("settings", "")
    );

    app.fake.refuse("resume");
    app.click("Record anyway");
    app.until("the listener", |app| {
        app.points().contains(&"not-started".into())
    });
    assert_eq!(app.points()[0], "settings");
    assert!(app.view.is_paused());
    app.fake.refuse_nothing();
    app.click("Record anyway");
    app.until("the way without them", |app| {
        app.points()[0] == "records-without"
    });
    assert!(!app.view.is_paused());
    assert_ne!(app.headline(), WELL);
    assert_eq!(app.fact("recording"), "");
}

/// The person has paused it after they had chosen to record anyway, and before that was done.
#[test]
fn a_pause_that_comes_after_record_anyway_is_one_of_the_person() {
    let loaded = damaged_settings("skip_apps = ['Vault', 7]");
    let app = App::loaded(Fake::default(), Store::in_memory().unwrap(), loaded);
    app.view.record_anyway();
    app.view.pause(true);
    app.see();
    assert!(
        app.headline().starts_with("Recording is paused, and"),
        "{}",
        app.headline()
    );
}

#[test]
fn broken_rules_lead_to_their_setting_and_back() {
    let app = app(Settings {
        skip_patterns: vec![PatternRule {
            pattern: "(".into(),
            app: None,
        }],
        ..Settings::default()
    });
    app.see();
    assert_eq!(app.points(), ["rules"]);
    assert_eq!(app.fact("recording"), "");
    app.click("Open the setting");
    app.arrived(Screen::Settings);
    let window = app.window();
    assert_eq!(window.global::<Frame>().get_at(), "skip-patterns");
    drop(window);
    app.view.change_settings(Settings::default());
    app.press(Key::Escape);
    app.arrived(Screen::Status);
    app.until("the end of the pause", |app| app.headline() == WELL);
}

#[test]
fn a_hotkey_that_is_taken_leads_to_the_keys() {
    let app = app(Settings::default());
    app.fake.refuse("set_hotkey");
    app.view.change_settings(Settings {
        hotkey: "Ctrl+Alt+H".into(),
        ..Settings::default()
    });
    app.see();
    assert_eq!(app.points(), ["hotkey hotkey"]);
    app.click("Choose other keys");
    app.arrived(Screen::Keys);
    assert_eq!(app.window().global::<Frame>().get_at(), "hotkey");
}

#[test]
fn win_v_that_waits_for_a_sign_in_is_not_yet_all() {
    let fake = Fake::default();
    fake.hold_win_v();
    let settings = Settings {
        win_v: true,
        ..Settings::default()
    };
    let app = App::on(fake, Store::in_memory().unwrap(), settings);
    app.see();
    assert!(app.headline().starts_with("Everything works, but Win+V"));
    app.view.change_settings(Settings::default());
    app.until("the news", |app| app.headline() == WELL);
}

#[test]
fn settings_that_are_not_saved_can_be_saved_again() {
    let app = app(Settings::default());
    app.see();
    // Nothing can be read or written there.
    let file = app.dir.path().join("settings.toml");
    fs::create_dir(&file).unwrap();
    // Not a limit: a stricter one that cannot be saved is taken back.
    let changed = Settings {
        sound_on_copy: true,
        ..Settings::default()
    };
    app.view.change_settings(changed);
    app.until("the news", |app| app.points() == ["settings-not-saved"]);
    app.click("Try again");
    app.wait();
    assert_eq!(app.points(), ["settings-not-saved"]);
    fs::remove_dir(&file).unwrap();
    app.click("Try again");
    app.until("the end of it", |app| app.headline() == WELL);
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .contains("sound_on_copy = true")
    );
}

#[test]
fn a_data_folder_that_takes_nothing_is_said_until_a_copy_was_saved() {
    let app = app(Settings::default());
    let dir = app.dir.path();
    fs::remove_dir_all(dir).unwrap();
    fs::write(dir, "in its place").unwrap();
    app.see();
    app.until("the answer", |app| app.points() == ["data-folder"]);
    assert_eq!(app.fact("recording"), "");
    fs::remove_file(dir).unwrap();
    app.copy("one");
    app.until("the end of it", |app| app.headline() == WELL);
}

#[test]
fn a_fact_that_cannot_be_looked_up_does_not_stay_open() {
    let app = app(Settings::default());
    // Nothing can be read there.
    fs::create_dir(app.dir.path().join("backup-id")).unwrap();
    app.see();
    assert_eq!(app.fact("backup"), "could not be looked up");
}

#[test]
fn a_copy_that_nobody_told_of_is_read_when_the_window_opens() {
    let app = app(Settings::default());
    app.copy("one");
    app.wait();
    app.fake.copy(capture("two"), vec![source("notepad.exe")]);
    app.view.on_event(HOTKEY);
    app.until("the copy", |app| app.lines() == ["two", "one"]);
    app.see();
    assert_eq!(app.headline(), WELL);
}

#[test]
fn a_copy_from_a_pause_is_neither_read_nor_missed() {
    let app = App::open_with(&["one"]);
    let reads = app.fake.reads();
    app.view.pause(true);
    app.fake
        .copy(capture("secret"), vec![source("notepad.exe")]);
    for _ in 0..2 {
        app.view.close();
        app.wait();
        app.view.on_event(HOTKEY);
        app.wait();
        app.view.pause(false);
    }
    assert_eq!((app.lines(), app.fake.reads()), (vec!["one".into()], reads));
    app.see();
    assert_eq!(app.headline(), WELL);
}

/// It can still be one from the pause, so it is not read.
#[test]
fn a_copy_that_nobody_told_of_after_a_pause_is_read_too() {
    let app = app(Settings::default());
    let copy = |text| app.fake.copy(capture(text), vec![source("notepad.exe")]);
    app.view.pause(true);
    copy("secret");
    app.resume();
    copy("two");
    app.view.on_event(HOTKEY);
    app.until("the copy", |app| app.lines() == ["two"]);
    app.see();
    assert_eq!(app.headline(), WELL);
}

#[test]
fn the_facts_go_to_the_clipboard_and_not_into_the_history() {
    let app = App::open_with(&["one"]);
    app.see();
    app.click("Copy the facts");
    app.until("the answer", |app| app.notice() == "Copied.");
    let written = app.fake.written();
    let text = String::from_utf8_lossy(&written[0].data).into_owned();
    assert!(text.starts_with("Hoardling "), "{text}");
    assert!(
        text.contains("History: 1 clip, ") && text.contains("Faults: none"),
        "{text}"
    );
    app.view.close();
    app.wait();
    app.view.on_event(HOTKEY);
    app.until("the list", |app| app.lines() == ["one"]);
    app.see();
    assert_eq!(app.headline(), WELL);
}

#[test]
fn a_paste_that_was_kept_out_is_said_until_the_next_copy() {
    let app = App::open_with(&["one"]);
    app.fake.block(Blocked::ElevatedTarget);
    app.press(Key::Return);
    app.until("the paste", |app| !app.fake.written().is_empty());
    app.wait();
    app.see();
    assert_eq!(app.points(), ["elevated-target"]);
    app.copy("two");
    app.until("the next copy", |app| app.headline() == WELL);
}

/// Windows has no such permission, and a copy that runs as administrator there offers no button.
#[cfg(not(windows))]
#[test]
fn a_permission_that_is_missing_can_be_asked_for() {
    let fake = Fake::default();
    fake.let_use_apps(false);
    let app = App::on(fake, Store::in_memory().unwrap(), Settings::default());
    app.see();
    assert_eq!(app.points(), ["needs-permission"]);
    let before = app.fake.calls().len();
    app.click("Ask for permission");
    assert_eq!(app.fake.calls()[before..], ["ask_to_paste"]);
    app.fake.let_use_apps(true);
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    app.see();
    assert_eq!(app.headline(), WELL);
}

#[test]
fn a_login_entry_that_could_not_be_written_is_said_with_the_reason() {
    let app = app(Settings {
        autostart: true,
        ..Settings::default()
    });
    app.fake.refuse("start at login");
    app.view.on_login_entry(Ok(LoginEntry::Missing));
    app.see();
    assert_eq!(app.points(), ["login-not-set"]);
    app.click("Open the setting");
    app.arrived(Screen::Settings);
    assert_eq!(app.window().global::<Frame>().get_at(), "autostart");
}

#[test]
fn an_end_that_cut_off_work_is_said_at_the_next_start() {
    let app = app(Settings::default());
    let line = format!("2026-12-26T06:00:00Z history: {ENDED_EARLY}\n");
    let log = app.dir.path().join("log.txt");
    fs::write(&log, line).unwrap();
    hoardling::log::keep_in(app.dir.path());
    app.view.on_start(None, None, SystemTime::now());
    // The start after this one stays quiet.
    let log = fs::read_to_string(log).unwrap();
    assert!(log.contains("The start after it has said so."), "{log}");
    assert!(!app.view.is_open());
    app.view.open();
    let said = "The last copies and changes from then may be missing.";
    assert!(app.notice().ends_with(said), "{}", app.notice());
    app.see();
    assert_eq!(app.points(), ["ended-early"]);
}

#[test]
fn a_data_folder_that_was_open_stays_said() {
    let app = app(Settings::default());
    app.view
        .on_start(Some(OpenFolder::WasOpen), None, SystemTime::now());
    assert!(!app.view.is_open());
    app.see();
    assert_eq!(app.points(), ["folder-was-open"]);
}

#[cfg(not(any(windows, target_os = "macos")))]
#[test]
fn saved_copies_are_counted_in_a_notice_if_the_person_wants_that() {
    let app = app(Settings::default());
    app.view.open();
    for (n, shows) in [(1, false), (2, true), (3, true)] {
        app.view.change_settings(Settings {
            notice_on_copy: shows,
            ..Settings::default()
        });
        app.copy(&n.to_string());
        app.until("the copy", |app| app.lines().len() == n);
    }
    assert_eq!(hoardling_sys::notice::last(), "2 clips saved");
}

/// The mark on the icon asks for a look, and this is where the answer stands.
#[test]
fn a_click_on_the_marked_icon_opens_the_status_screen() {
    let loaded = damaged_settings("theme = [");
    let app = App::loaded(Fake::default(), Store::in_memory().unwrap(), loaded);
    app.view.on_event(Event::TrayOpen);
    app.arrived(Screen::Status);
}

#[test]
fn a_click_on_the_icon_opens_the_clips_as_long_as_only_the_person_has_paused() {
    let app = app(Settings::default());
    app.view.pause(true);
    app.view.on_event(Event::TrayOpen);
    app.arrived(Screen::Clips);
}

#[test]
fn a_history_that_is_gone_marks_the_icon_and_is_not_recorded_into() {
    let app = app(Settings::default());
    let (tell, told) = mpsc::channel();
    app.view.send(Job::Reopen(Box::new(move || {
        (None, Box::new(move |_| _ = tell.send(())))
    })));
    // A copy from before that waits for the next history.
    app.until("the end of the work", |_| told.try_recv().is_ok());
    app.copy("one");
    app.until("the mark", |app| app.fake.calls().ends_with(&["pause"]));
    assert!(!app.view.is_open());
    #[cfg(not(any(windows, target_os = "macos")))]
    assert_eq!(
        hoardling_sys::notice::last(),
        "Nothing is recorded. The Hoardling icon says why."
    );
    // Nothing would be saved, so the menu cannot take the mark away.
    app.view.on_event(Event::TrayPause);
    app.wait();
    assert!(app.view.is_paused());
    // It is left out as in a pause, and nobody missed it.
    app.copy("two");
    app.view.on_event(Event::TrayOpen);
    app.arrived(Screen::Status);
    app.wait();
    assert_eq!(app.points(), ["not-saved"]);
    assert_eq!(app.fact("recording"), "");
    assert_eq!(app.fact("history"), "could not be looked up");
}

#[test]
fn the_footer_names_the_button_in_focus() {
    let app = App::open_with(&["one"]);
    app.view.pause(true);
    app.see();
    let next = ("Tab".to_string(), "next".to_string());
    assert_eq!(app.footer()[0], next);
    app.press(Key::Tab);
    let keys = app.footer();
    assert_eq!(keys[0], (readable("Enter"), "Resume recording".into()));
    assert_eq!((&keys[1], keys[2].1.as_str()), (&next, "back"));
}

// The history that was set aside.

struct Old {
    dir: TempDir,
    path: PathBuf,
    /// Before the damage was found.
    began: SystemTime,
}

impl Old {
    fn new() -> Old {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hoardling.db");
        let began = SystemTime::now();
        Old { dir, path, began }
    }

    fn add(&self, texts: &[&str]) {
        let mut store = Store::open(&self.path).unwrap().store;
        for text in texts {
            store.add(&capture(text)).unwrap();
        }
    }

    /// Sets it aside as `Store::open` does with a damaged one, and gives its new name.
    fn set_aside_at(&self, ms: u128) -> PathBuf {
        let kept = Store::set_aside(&self.path).unwrap();
        let old = self.dir.path().join(format!("hoardling.db.damaged-{ms}"));
        fs::rename(kept, &old).unwrap();
        let store = Store::open(&self.path).unwrap().store;
        drop(Rescue::open(&old, &store).unwrap());
        old
    }

    fn now(&self) -> u128 {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        now.unwrap().as_millis()
    }

    /// The start of the app on this folder.
    fn start(self) -> App {
        let loaded = Settings::load(self.dir.path());
        let opened = Store::open(&self.path).unwrap();
        let app = App::in_dir(self.dir, Fake::default(), opened.store, loaded);
        app.view.on_start(None, opened.recovered_from, self.began);
        app
    }
}

fn sql(path: &Path, statement: &str) {
    let other = rusqlite::Connection::open(path).unwrap();
    other.execute_batch(statement).unwrap();
}

#[test]
fn a_damaged_history_gives_its_clips_back_and_goes_only_after_a_yes() {
    let old = Old::new();
    old.add(&["one", "two"]);
    let file = old.set_aside_at(old.now());
    let app = old.start();
    assert!(!app.view.is_open());
    app.see();
    assert!(app.notice().is_empty() || app.notice().contains("can get your clips back"));
    assert_eq!(app.points(), ["damaged-history"]);
    app.click("Get my clips back");
    assert_eq!(app.question(), ["Keep the old file", "Delete the old file"]);
    let told = "2 clips of the old history are in this one now. Its copy buffers";
    assert!(app.notice().starts_with(told), "{}", app.notice());
    assert!(file.exists());

    app.choose(1);
    app.arrived(Screen::Status);
    app.until("the answer", |app| {
        app.notice() == "The old file is deleted."
    });
    assert!(!file.exists());
    app.until("the end of it", |app| app.headline() == WELL);
    assert!(app.fact("history").starts_with("2 clips"));
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    app.until("the clips", |app| app.lines() == ["two", "one"]);
}

#[test]
fn the_first_answer_and_no_answer_keep_the_old_file() {
    for answer in [Key::Return, Key::Escape] {
        let old = Old::new();
        old.add(&["one"]);
        let file = old.set_aside_at(old.now());
        let app = old.start();
        app.see();
        app.click("Get my clips back");
        app.question();
        app.press(answer);
        app.arrived(Screen::Status);
        app.wait();
        // Nor is it asked again and again.
        assert_eq!(app.view.shown(), Screen::Status);
        assert!(file.exists());
        assert_eq!(app.headline(), WELL);
    }
}

#[test]
fn a_file_with_clips_that_were_not_copied_is_offered_only_with_their_number() {
    let old = Old::new();
    old.add(&["one", "two", "three"]);
    // The format of one clip is gone.
    sql(&old.path, "DELETE FROM formats WHERE clip_id = 2");
    let _file = old.set_aside_at(old.now());
    let app = old.start();
    app.see();
    app.click("Get my clips back");
    let rows = app.question();
    assert_eq!(
        rows[1],
        "Delete the old file with 1 clip that was not copied whole"
    );
    assert!(
        app.notice().contains("1 clip could not be read whole."),
        "{}",
        app.notice()
    );
}

#[test]
fn an_empty_history_gets_the_old_clips_only_after_a_question() {
    let old = Old::new();
    old.add(&["one"]);
    // It was found at an earlier start.
    let file = old.set_aside_at(1_700_000_000_000);
    let app = old.start();
    app.see();
    app.click("Get my clips back");
    assert_eq!(app.question(), ["Get my clips back", "Leave them out"]);
    app.choose(1);
    app.arrived(Screen::Status);
    app.until("the end of it", |app| app.headline() == WELL);
    assert!(app.fact("history").starts_with("0 clips"));
    assert!(file.exists());
    // Nor does the next start name it.
    assert_eq!(app.history(|store| store.recovered_from().unwrap()), None);
}

#[test]
fn the_question_leads_to_the_copy_too() {
    let old = Old::new();
    old.add(&["one"]);
    old.set_aside_at(1_700_000_000_000);
    let app = old.start();
    app.see();
    app.click("Get my clips back");
    app.question();
    app.choose(0);
    app.until("the copy", |app| {
        app.view.shown() == Screen::Commands && app.notice().starts_with("1 clip of the old")
    });
}

#[test]
fn a_copy_that_was_cut_short_goes_on_at_the_next_start_without_a_window() {
    let old = Old::new();
    let texts: Vec<String> = (0..300).map(|n| n.to_string()).collect();
    old.add(&texts.iter().map(String::as_str).collect::<Vec<_>>());
    let kept = Store::set_aside(&old.path).unwrap();
    {
        let mut store = Store::open(&old.path).unwrap().store;
        let mut rescue = Rescue::open(&kept, &store).unwrap();
        while rescue.copied == 0 {
            assert!(rescue.step(&mut store).unwrap());
        }
    }
    let app = old.start();
    app.until("the rest", |app| {
        app.history(|store| store.clips().unwrap()) == 300
    });
    assert!(!app.view.is_open());
    // The question waits for the screen that it belongs to.
    app.view.go(Screen::Status, "");
    assert_eq!(app.question().len(), 2);
    assert!(kept.exists());
}

#[test]
fn a_file_that_holds_no_history_is_not_offered_again() {
    let old = Old::new();
    old.add(&["one"]);
    let file = old.set_aside_at(old.now());
    fs::write(&file, "nothing of ours").unwrap();
    let app = old.start();
    app.see();
    app.click("Get my clips back");
    app.until("the answer", |app| {
        app.notice()
            .starts_with("Nothing could be read from hoardling.db.damaged-")
    });
    app.until("the end of it", |app| app.headline() == WELL);
    assert!(file.exists());
}

#[test]
fn a_damaged_history_in_use_makes_room_for_a_new_one_with_its_clips() {
    let old = Old::new();
    old.add(&["one", "two"]);
    // As the store notes it when it meets the damage.
    sql(
        &old.path,
        "INSERT INTO meta (key, value) VALUES ('damaged', 1)",
    );
    let dir = old.dir.path().to_path_buf();
    let app = old.start();
    app.see();
    app.until("the news", |app| app.points() == ["damaged-in-use"]);
    app.click("Begin a new history");
    // A copy from meanwhile waits for the new one.
    app.copy("three");
    let rows = app.question();
    assert_eq!(rows, ["Keep the old file", "Delete the old file"]);
    let kept = |dir: &Path| {
        let files = fs::read_dir(dir).unwrap().flatten();
        let names = files.map(|file| file.file_name().into_string().unwrap());
        names
            .filter(|name| name.contains(".kept-") && !name.contains("db-"))
            .count()
    };
    assert!(kept(&dir) >= 1);
    app.press(Key::Return);
    app.arrived(Screen::Status);
    app.until("the end of it", |app| app.headline() == WELL);
    app.until("the number", |app| {
        app.fact("history").starts_with("3 clips")
    });
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    app.until("all of them", |app| app.lines() == ["three", "two", "one"]);
}

#[test]
fn a_history_that_cannot_be_set_aside_stays_in_use() {
    let old = Old::new();
    old.add(&["one"]);
    sql(
        &old.path,
        "INSERT INTO meta (key, value) VALUES ('damaged', 1)",
    );
    // Another Hoardling is at work on it.
    let lock = old.dir.path().join("hoardling.db.lock");
    let lock = hoardling_core::lock::hold_lock(fs::File::create(lock).unwrap()).unwrap();
    let app = old.start();
    app.see();
    app.until("the news", |app| app.points() == ["damaged-in-use"]);
    app.click("Begin a new history");
    app.until("the answer", |app| {
        app.notice().starts_with("No new history was begun: ")
    });
    drop(lock);
    app.copy("two");
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    app.until("both", |app| app.lines() == ["two", "one"]);
    let saving = app.view.health.borrow().status().saving.clone();
    assert_ne!(saving, Some(Problem::NotSaved(NotSaved::Other)));
}

/// A copy turned out to be private, and another program does not let Hoardling remove it.
#[test]
fn a_new_history_that_may_not_begin_yet_is_said_and_can_be_tried_again() {
    let old = Old::new();
    old.add(&["one"]);
    sql(
        &old.path,
        "INSERT INTO meta (key, value) VALUES ('damaged', 1)",
    );
    let other = rusqlite::Connection::open(&old.path).unwrap();
    let app = old.start();
    app.see();
    app.until("the news", |app| app.points() == ["damaged-in-use"]);
    let has = |app: &App, clips: &str| app.fact("history").starts_with(clips);
    app.copy("secret");
    app.until("the copy", |app| has(app, "2 clips"));
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    app.fake.add_mark(vec![source("notepad.exe")]);
    app.view.on_event(Event::ClipboardChanged);
    app.click("Begin a new history");
    let why = "This was not done, because another program locks the history";
    app.until("the answer", |app| app.notice().starts_with(why));
    app.until("the button", |app| app.points() == ["damaged-in-use"]);
    other.execute_batch("COMMIT").unwrap();
    // Windows renames no file that is open.
    drop(other);
    app.until("the removal", |app| has(app, "1 clip"));
    app.click("Begin a new history");
    app.question();
    app.press(Key::Return);
    app.arrived(Screen::Status);
    app.until("the end of it", |app| app.headline() == WELL);
    app.press(Key::Escape);
    app.arrived(Screen::Clips);
    app.until("the other one", |app| app.lines() == ["one"]);
}

#[test]
fn a_new_history_after_one_that_was_gone_records_again() {
    let old = Old::new();
    old.add(&["one"]);
    sql(
        &old.path,
        "INSERT INTO meta (key, value) VALUES ('damaged', 1)",
    );
    let app = old.start();
    app.see();
    app.until("the news", |app| app.points() == ["damaged-in-use"]);
    // As after work on the history that could not open it again.
    let (done, closed) = mpsc::channel();
    app.view.send(Job::Reopen(Box::new(move || {
        (
            None,
            Box::new(move |_| {
                let _ = done.send(());
            }),
        )
    })));
    // A copy from before this would wait for the work to end.
    app.until("the work", |_| closed.try_recv().is_ok());
    app.copy("lost");
    app.until("the history is gone", |app| app.view.is_paused());
    app.click("Begin a new history");
    app.question();
    app.until("the end of the pause", |app| !app.view.is_paused());
    app.copy("two");
    app.until("the copy", |app| {
        app.history(|store| store.clips().unwrap()) == 2
    });
}

#[test]
fn a_private_clip_that_stayed_is_named_when_the_clips_come_back() {
    let old = Old::new();
    old.add(&["one"]);
    sql(
        &old.path,
        "INSERT INTO meta (key, value) VALUES ('damaged', 1)",
    );
    let path = old.path.clone();
    let app = old.start();
    app.see();
    app.until("the news", |app| app.points() == ["damaged-in-use"]);
    let at = Instant::now();
    app.copy("secret");
    app.until("the copy", |app| {
        app.history(|store| store.clips().unwrap()) == 2
    });
    sql(
        &path,
        "CREATE TRIGGER refuse BEFORE DELETE ON clips
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END",
    );
    let vault = Box::new(source("notepad.exe"));
    app.view.send(Job::MarkedPrivate(vault, at, None));
    // Its notice waits behind the one of the damage.
    app.history(|_| ());
    app.click("Begin a new history");
    app.question();
    assert!(
        app.notice().contains("may be among them"),
        "{}",
        app.notice()
    );
}

#[test]
fn a_lost_history_is_not_called_damaged() {
    let old = Old::new();
    old.add(&["one"]);
    let kept = Store::set_aside(&old.path).unwrap();
    let copy = old
        .dir
        .path()
        .join("hoardling.db.before-update-1700000000000");
    fs::rename(kept, &copy).unwrap();
    let app = old.start();
    app.see();
    assert_eq!(app.points(), ["lost-history"]);
    app.click("Get my clips back");
    app.question();
    app.choose(0);
    app.until("the copy", |app| {
        app.notice().starts_with("1 clip of the old")
    });
}
