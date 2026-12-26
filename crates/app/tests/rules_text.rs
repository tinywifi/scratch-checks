//! The rules and the text tools in the app: the real view, worker and store.

mod desk;

use desk::{App, HOTKEY, settle};
use hoardling::settings::{PatternRule, Settings, TextChain};
use hoardling::{RuleSpot, Rules, Screen, TextTools};
use hoardling_core::Store;
use hoardling_sys::fake::Fake;
use i_slint_backend_testing::mock_elapsed_time;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, SharedString};
use std::path::Path;
use std::time::Duration;

/// Longer than any pause after a change.
fn look() {
    mock_elapsed_time(Duration::from_secs(6));
}

fn hit(app: &App, key: impl Into<SharedString>) {
    look();
    app.press(key);
}

fn open(app: &App, screen: Screen) {
    app.view.go(screen, "");
    app.until("the screen", |app| app.view.shown() == screen);
    // It takes the focus in a turn of its own.
    app.wait();
}

fn with_rule(pattern: &str) -> App {
    let settings = Settings {
        skip_patterns: vec![PatternRule {
            pattern: pattern.into(),
            app: None,
        }],
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.on_event(HOTKEY);
    app
}

fn patterns(app: &App) -> Vec<String> {
    let rules = app.view.settings().skip_patterns;
    rules.into_iter().map(|rule| rule.pattern).collect()
}

/// The first rule for text is open, and `typed` stands behind its pattern.
fn half_written(app: &App, typed: &str) {
    open(app, Screen::Rules);
    hit(app, Key::DownArrow);
    // To the first rule, and into it.
    hit(app, Key::Return);
    hit(app, Key::Return);
    hit(app, Key::RightArrow);
    for letter in typed.chars() {
        app.press(letter);
    }
    app.wait();
}

#[test]
fn a_change_of_a_rule_does_not_count_because_the_window_hides() {
    let app = with_rule("secret");
    half_written(&app, "x");
    app.view.close();
    app.wait();
    assert!(!app.view.is_open());
    assert_eq!(patterns(&app), ["secret"]);
    app.copy("a secret");
    app.copy("open");
    app.view.on_event(HOTKEY);
    app.until("the list", |app| app.lines() == ["open"]);
    // The change waits on the screen, and Enter brings it into force.
    open(&app, Screen::Rules);
    let lists = || app.window().global::<Rules>().get_lists();
    hit(&app, Key::DownArrow);
    hit(&app, Key::Return);
    let row = lists().row_data(0).unwrap().rules.row_data(0).unwrap();
    assert!(!row.pending.is_empty());
}

#[test]
fn a_change_of_a_rule_does_not_count_because_another_window_is_in_front() {
    let app = with_rule("secret");
    half_written(&app, "x");
    let window = app.window();
    window
        .window()
        .dispatch_event(WindowEvent::WindowActiveChanged(false));
    app.wait();
    assert_eq!(patterns(&app), ["secret"]);
}

#[test]
fn going_back_hands_a_change_over_and_the_next_copy_goes_by_it() {
    let app = with_rule("secret");
    half_written(&app, "s");
    app.view.go(Screen::Clips, "");
    app.until("the list", |app| app.view.shown() == Screen::Clips);
    assert_eq!(patterns(&app), ["secrets"]);
    app.copy("secrets");
    app.copy("a secret");
    app.until("only the second", |app| app.lines() == ["a secret"]);
}

fn tool(app: &App, command: &str) {
    assert!(app.view.run_on(command, &app.view.marked()), "{command}");
}

fn result(app: &App) -> String {
    let window = app.window();
    window.global::<TextTools>().get_result().text.into()
}

#[test]
fn a_tool_shows_its_result_and_enter_pastes_it_while_the_clip_stays() {
    let app = App::open_with(&["abc"]);
    tool(&app, "text-upper");
    app.until("the result", |app| {
        app.view.shown() == Screen::Text && result(app) == "ABC"
    });
    hit(&app, Key::Return);
    app.until("the paste", |app| app.fake.calls().contains(&"paste"));
    assert_eq!(app.fake.written(), [desk::format("text/plain", "ABC")]);
    app.view.on_event(HOTKEY);
    app.until("the list", |app| app.lines() == ["abc"]);
}

#[test]
fn a_new_clip_of_a_result_goes_by_the_rules() {
    let app = with_rule("ABC");
    app.copy("abc");
    app.until("the copy", |app| app.lines().len() == 1);
    app.select(0);
    tool(&app, "text-upper");
    app.until("the result", |app| {
        app.view.shown() == Screen::Text && result(app) == "ABC"
    });
    hit_new_clip(&app);
    app.wait();
    open(&app, Screen::Clips);
    assert_eq!(app.lines(), ["abc"]);
}

fn hit_new_clip(app: &App) {
    look();
    let window = app.window();
    for event in [
        WindowEvent::KeyPressed {
            text: Key::Control.into(),
        },
        WindowEvent::KeyPressed { text: "s".into() },
        WindowEvent::KeyReleased { text: "s".into() },
        WindowEvent::KeyReleased {
            text: Key::Control.into(),
        },
    ] {
        window.window().dispatch_event(event);
    }
    settle();
}

#[test]
fn splitting_makes_a_clip_of_each_line_without_those_that_are_left_out() {
    let app = with_rule("no");
    app.copy("x");
    app.until("the copy", |app| app.lines().len() == 1);
    // A clip from before the rule would be the other way to get such a line in.
    let settings = Settings::default();
    app.view.change_settings(settings);
    app.copy("one\nno\ntwo");
    app.until("the copy", |app| app.lines().len() == 2);
    let mut settings = app.view.settings();
    settings.skip_patterns = vec![PatternRule {
        pattern: "^no$".into(),
        app: None,
    }];
    app.view.change_settings(settings);
    app.select(0);
    tool(&app, "text-split-lines");
    app.until("the parts", |app| app.lines().len() == 4);
    assert_eq!(app.lines()[..2], ["one", "two"]);
}

#[test]
fn leaving_the_screens_keeps_no_text_of_theirs() {
    let app = App::open_with(&["abc"]);
    tool(&app, "text-upper");
    app.until("the result", |app| {
        app.view.shown() == Screen::Text && result(app) == "ABC"
    });
    open(&app, Screen::Clips);
    assert_eq!(result(&app), "");
    let window = app.window();
    assert_eq!(window.global::<TextTools>().get_original().text, "");
    assert_eq!(
        app.window().global::<TextTools>().get_tools().row_count(),
        0
    );
    open(&app, Screen::Rules);
    open(&app, Screen::Clips);
    let rules = app.window();
    assert_eq!(rules.global::<Rules>().get_kinds().row_count(), 0);
    assert_eq!(rules.global::<Rules>().get_lists().row_count(), 0);
}

/// One for clean-up without its replacement would remove what it finds, so it waits.
#[test]
fn a_clean_up_rule_without_its_replacement_is_still_there_after_the_window_was_hidden() {
    let app = App::new();
    app.view.on_event(HOTKEY);
    let to_clean_up = |app: &App| {
        open(app, Screen::Rules);
        for _ in 0..4 {
            hit(app, Key::DownArrow);
        }
        hit(app, Key::Return);
    };
    to_clean_up(&app);
    // Over the four switches to the line that adds.
    for _ in 0..4 {
        hit(&app, Key::Tab);
    }
    hit(&app, Key::Return);
    app.wait();
    look();
    app.type_text("tel");
    app.wait();
    app.view.close();
    app.wait();
    assert_eq!(app.view.settings().clean_replace, []);
    app.view.on_event(HOTKEY);
    to_clean_up(&app);
    let lists = app.window().global::<Rules>().get_lists();
    assert_eq!(lists.row_data(0).unwrap().rules.row_count(), 1);
}

#[test]
fn a_change_of_the_settings_elsewhere_shows_on_the_open_rules() {
    let app = with_rule("secret");
    open(&app, Screen::Rules);
    hit(&app, Key::DownArrow);
    hit(&app, Key::Return);
    app.view.change_settings(Settings::default());
    app.wait();
    let lists = app.window().global::<Rules>().get_lists();
    assert_eq!(lists.row_data(0).unwrap().rules.row_count(), 0);
}

#[test]
fn the_rule_test_is_about_the_marked_clip() {
    let app = App::open_with(&["a secret"]);
    tool(&app, "rule-test");
    app.until("the test", |app| {
        app.view.shown() == Screen::Rules
            && app
                .window()
                .global::<Rules>()
                .get_tested()
                .contains("a secret")
    });
}

#[test]
fn a_text_is_split_by_a_pattern_that_is_asked_for() {
    let app = App::open_with(&["a,b"]);
    // As a person does it: the command list, the command, then its question.
    app.press('>');
    app.until("the commands", |app| app.view.shown() == Screen::Commands);
    app.type_text("split by");
    app.wait();
    hit(&app, Key::Return);
    app.until("the question", |app| app.view.shown() == Screen::Commands);
    app.wait();
    look();
    app.type_text(",");
    hit(&app, Key::Return);
    app.until("the parts", |app| {
        app.view.shown() == Screen::Clips && app.lines().len() == 3
    });
    assert_eq!(app.lines()[..2], ["a", "b"]);
}

#[test]
fn an_inserted_identifier_is_pasted() {
    let app = App::open_with(&["abc"]);
    tool(&app, "insert-guid");
    app.until("the paste", |app| app.fake.calls().contains(&"paste"));
    assert_eq!(app.fake.written()[0].data.len(), 36);
}

#[test]
fn go_on_on_the_rules_records_again_without_the_settings_that_were_not_read() {
    let mut loaded = Settings::load(Path::new("no such folder"));
    loaded.pause_recording = true;
    let app = App::loaded(Fake::default(), Store::in_memory().unwrap(), loaded);
    app.view.on_event(HOTKEY);
    assert!(app.view.is_paused());
    open(&app, Screen::Rules);
    app.window().global::<Rules>().invoke_went_on();
    app.until("recording again", |app| !app.view.is_paused());
}

#[test]
fn removing_an_own_tool_is_saved() {
    let settings = Settings {
        text_chain: vec![TextChain {
            name: "Mine".into(),
            steps: vec!["upper".into()],
        }],
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.on_event(HOTKEY);
    open(&app, Screen::Text);
    let window = app.window();
    let tools = window.global::<TextTools>();
    tools.invoke_removed("text-chain:Mine".into());
    assert_eq!(app.view.settings().text_chain, []);
}

/// The formats of the newest clip, by pasting it.
fn formats_of_the_top_clip(app: &App) -> Vec<String> {
    open(app, Screen::Clips);
    hit(app, Key::Return);
    app.until("the paste", |app| app.fake.calls().contains(&"paste"));
    app.fake.written().into_iter().map(|f| f.name).collect()
}

#[test]
fn a_new_clip_of_an_unchanged_result_keeps_the_formats_of_its_source() {
    let app = App::open_with(&["abc"]);
    tool(&app, "text-trim");
    app.until("the result", |app| {
        app.view.shown() == Screen::Text && result(app) == "abc"
    });
    hit_new_clip(&app);
    app.wait();
    assert_eq!(formats_of_the_top_clip(&app), ["text/plain", "text/html"]);
}

#[test]
fn splitting_a_clip_of_one_line_keeps_its_formats() {
    let app = App::open_with(&["abc"]);
    tool(&app, "text-split-lines");
    app.wait();
    app.wait();
    assert_eq!(formats_of_the_top_clip(&app), ["text/plain", "text/html"]);
}

#[test]
fn a_tool_is_not_offered_for_several_clips() {
    let app = App::open_with(&["a", "b"]);
    let mut here = app.view.marked();
    here.clips.push(here.clips[0].clone());
    assert!(!app.view.run_on("text-upper", &here));
}

#[test]
fn links_are_pasted_without_their_trackers() {
    let app = App::open_with(&["https://a.org/?id=1&utm_source=news"]);
    tool(&app, "text-strip-trackers");
    app.until("the paste", |app| app.fake.calls().contains(&"paste"));
    assert_eq!(app.fake.written()[0].data, b"https://a.org/?id=1");
}

#[test]
fn a_rule_that_is_written_in_and_removed_elsewhere_is_closed() {
    let app = with_rule("secret");
    half_written(&app, "s");
    let mut settings = app.view.settings();
    settings.skip_patterns.clear();
    app.view.change_settings(settings);
    app.wait();
    let window = app.window();
    assert!(window.global::<Rules>().get_spot() == RuleSpot::Kind);
}
