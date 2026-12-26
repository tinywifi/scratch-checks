//! The app without a system: the real window, worker and store, on a clipboard in memory.

mod desk;

use desk::*;
use hoardling::cli::Command;
use hoardling::commands;
use hoardling::health::{self, Action, NotSaved, Problem};
use hoardling::instance::Answer;
use hoardling::log;
use hoardling::notice_queue::Cause;
use hoardling::settings::{PatternRule, Settings, Theme};
use hoardling::settings_view::Unsaved;
use hoardling::startup::{LoginEntry, open_history};
use hoardling::view;
use hoardling::worker::Job;
use hoardling::{Clips, PreviewKind};
use hoardling_core::{Capture, Format, Origin, Source, Store};
use hoardling_sys::fake::Fake;
use hoardling_sys::{Blocked, Error, Event, Platform};
use i_slint_backend_testing::ElementHandle;
use slint::language::ColorScheme;
use slint::platform::{Key, WindowEvent};
use slint::{ComponentHandle, Model, ModelRc, PhysicalSize, SharedString};
use std::cell::{Cell, RefCell};
use std::fs;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[test]
fn copy_shows_up_in_the_list() {
    let app = App::new();
    app.view.on_event(HOTKEY);
    app.copy("one");
    app.until("the copy", |app| app.lines() == ["one"]);
    let row = app.window().get_rows().row_data(0).unwrap();
    assert_eq!(row.source, "notepad");
    assert!(!row.size.is_empty());
    app.until("its preview", |app| {
        app.window().get_preview().text == "one"
    });
    let preview = app.window().get_preview();
    assert_eq!(preview.source, "notepad");
    assert!(
        preview.detail.starts_with("3 characters, "),
        "{}",
        preview.detail
    );

    app.copy("two");
    app.until("the second copy", |app| app.lines() == ["two", "one"]);
    app.copy("one");
    app.until("the first one again", |app| app.lines() == ["one", "two"]);
}

// Well below the time that a program has for its mark. The machine can be busy with something else for
// longer now and then, so the tests that depend on it try again.
const SOON: Duration = Duration::from_millis(250);

#[test]
fn a_clip_that_is_marked_private_right_after_it_leaves_the_window() {
    let app = App::open_on_old(&["one"]);
    assert!((0..10).any(|number| {
        let start = Instant::now();
        let secret = app.copy_secret(number);
        app.until("its preview", |app| {
            app.window().get_preview().text == secret.as_str()
        });
        app.mark("notepad.exe");
        let in_time = start.elapsed() < SOON;
        if in_time {
            app.until("it is gone", |app| !app.lines().contains(&secret));
            app.until("another preview", |app| {
                let text = app.window().get_preview().text;
                !text.is_empty() && text != secret.as_str()
            });
        }
        in_time
    }));
    assert_eq!(app.window().get_notice(), "");
}

#[test]
fn a_clip_that_is_marked_private_is_still_pasted_if_that_has_begun() {
    let app = App::open_on_old(&["one"]);
    assert!((0..10).any(|number| {
        let start = Instant::now();
        let secret = app.copy_secret(number);
        // Its event has not come yet.
        app.fake.mark_private(vec![source("notepad.exe")]);
        app.press(Key::Return);
        app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
        let in_time = start.elapsed() < SOON;
        assert_eq!(app.fake.written()[0], format("text/plain", &secret));
        app.view.on_event(HOTKEY);
        app.until("the rows", |app| !app.lines().is_empty());
        if in_time {
            app.until("it is gone", |app| !app.lines().contains(&secret));
        }
        in_time
    }));
}

#[test]
fn a_mark_counts_only_for_a_new_clip_of_its_program_and_not_for_long() {
    let app = App::open_on_old(&["old", "other"]);
    app.copy("old");
    app.until("it moves up", |app| app.lines() == ["old", "other"]);
    app.mark("notepad.exe");

    app.copy("one");
    app.until("the copy", |app| app.lines().len() == 3);
    app.mark("vault.exe");

    app.copy("two");
    app.until("the next copy", |app| app.lines().len() == 4);
    thread::sleep(Duration::from_millis(501));
    app.mark("notepad.exe");
    app.copy("three");
    app.until("the last copy", |app| app.lines()[0] == "three");
    assert_eq!(app.lines(), ["three", "two", "one", "old", "other"]);
}

#[test]
fn a_look_with_no_preview_releases_it_until_it_is_needed() {
    let app = App::new();
    app.view.on_event(HOTKEY);
    app.copy("one");
    app.until("its preview", |app| {
        app.window().get_preview().text == "one"
    });
    let window = app.window();
    let theme = window.global::<hoardling::Theme>();
    theme.set_look(hoardling::LookName::Menu);
    app.until("no preview", |app| {
        app.window().get_preview().text.is_empty()
    });
    app.copy("two");
    app.until("second copy", |app| app.lines() == ["two", "one"]);
    assert!(window.get_preview().text.is_empty());
    theme.set_look(hoardling::LookName::Sheet);
    app.until("preview again", |app| {
        !app.window().get_preview().text.is_empty()
    });
}

#[test]
fn hotkey_opens_and_closes() {
    let app = App::new();
    app.copy("one");
    app.view.on_event(HOTKEY);
    assert_eq!(app.calls("remember_target"), ["come_forward"]);
    app.until("the rows", |app| app.lines() == ["one"]);
    assert!(app.window().window().is_visible());

    app.view.on_event(HOTKEY);
    assert!(!app.view.is_open());
    assert_eq!(app.calls("come_forward"), ["give_way"]);
}

#[test]
fn an_empty_list_waits_for_the_first_answer() {
    let app = App::new();
    app.view.on_event(HOTKEY);
    assert!(app.window().get_loading());
    app.until("an answer", |app| !app.window().get_loading());
}

#[test]
fn typing_searches_and_starts_at_the_top() {
    let app = App::open_with(&["apple", "pear", "apple pie"]);
    app.select(2);
    app.type_text("apple");
    app.until("the matches", |app| app.lines() == ["apple pie", "apple"]);
    assert_eq!(app.window().get_selected(), 0);
    app.press(Key::Escape);
    app.until("everything", |app| app.lines().len() == 3);
}

#[test]
fn selection_follows_its_clip() {
    let app = App::open_with(&["one", "two", "three"]);
    app.select(1);
    app.copy("four");
    app.until("the new copy", |app| app.lines().len() == 4);
    assert_eq!(app.selected_line(), "two");
    app.copy("two");
    app.until("the moved copy", |app| app.lines()[0] == "two");
    assert_eq!(app.selected_line(), "two");
}

#[test]
fn a_copy_during_a_search_does_not_move_the_new_selection() {
    let app = App::open_with(&["apple", "pear", "apple pie"]);
    app.select(2);
    app.type_text("apple");
    app.copy("apple tart");
    app.until("all matches", |app| {
        app.lines() == ["apple tart", "apple pie", "apple"]
    });
    // Which of the two depends on whether the copy came before the first matches.
    assert!(["apple tart", "apple pie"].contains(&app.selected_line().as_str()));
}

#[test]
fn deleting_goes_on_to_the_next_clip() {
    let app = App::open_with(&["one", "two", "three", "four"]);
    app.select(1);
    app.press(Key::Delete);
    assert_eq!(app.lines(), ["four", "two", "one"]);
    assert_eq!(app.selected_line(), "two");
    app.press(Key::Delete);
    app.press(Key::Delete);
    assert_eq!(app.lines(), ["four"]);
    app.copy("five");
    app.until("a new list", |app| app.lines() == ["five", "four"]);
    assert_eq!(app.selected_line(), "four");
}

#[test]
fn a_list_on_its_way_does_not_bring_a_deleted_clip_back() {
    let app = App::open_with(&["one", "two"]);
    app.until("its preview", |app| {
        app.window().get_preview().text == "two"
    });
    app.copy("three");
    let next = || app.calls.recv_timeout(PATIENCE).unwrap();
    next()(&app.view);
    let rows = next();
    app.press(Key::Delete);
    rows(&app.view);
    assert_eq!(app.lines(), ["one"]);
    app.until("a new list", |app| app.lines() == ["three", "one"]);
}

#[test]
fn paste_hides_first() {
    let app = App::open_with(&["one", "two"]);
    app.select(1);
    app.press(Key::Return);
    assert!(!app.view.is_open());
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    assert_eq!(app.calls("come_forward"), ["give_way", "write", "paste"]);
    assert_eq!(
        app.fake.written(),
        [format("text/plain", "one"), format("text/html", "one")]
    );
}

#[test]
fn plain_paste_keeps_only_text() {
    let app = App::open_with(&["one"]);
    app.hold(Key::Shift);
    app.press(Key::Return);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    assert_eq!(app.fake.written(), [format("text/plain", "one")]);
}

#[test]
fn own_paste_is_not_recorded_again() {
    let app = App::open_with(&["one", "two"]);
    app.select(1);
    app.press(Key::Return);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    // The system reports our own write like any other. The mark on it that the real reader goes by
    // is tested in hoardling-sys, since the Fake only forgets the copy from before.
    app.view.on_event(Event::ClipboardChanged);
    app.view.on_event(HOTKEY);
    app.until("the rows", |app| app.lines() == ["one", "two"]);
    app.copy("three");
    app.until("the next copy", |app| {
        app.lines() == ["three", "one", "two"]
    });
}

#[test]
fn a_blocked_paste_says_why() {
    let app = App::open_with(&["one"]);
    for (why, word) in [
        (Blocked::ElevatedTarget, "administrator"),
        (Blocked::NoTarget, "no window"),
        (Blocked::NotInFront, "front"),
    ] {
        app.fake.block(why);
        app.press(Key::Return);
        app.until("the window is back", |app| app.view.is_open());
        let notice = app.window().get_notice();
        assert!(notice.contains(word) && notice.ends_with('.'), "{notice}");
        // The time to read it does not run while the window is closed.
        app.view.close();
        app.view.open();
        assert_eq!(app.window().get_notice(), notice);
        app.until("the rows", |app| app.lines() == ["one"]);
    }
}

#[test]
fn a_late_paste_does_not_go_into_the_next_window() {
    let app = App::open_with(&["one"]);
    let held = app.fake.hold_reads();
    app.copy("slow");
    app.press(Key::Return);
    // The clip is there, but the thread for the clipboard still waits for the slow copy.
    app.until("the slow copy", |app| app.fake.reads() == 2);

    app.fake.put_in_front(Some(2));
    app.view.on_event(HOTKEY);
    app.until("the rows", |app| app.lines() == ["one"]);
    drop(held);
    app.until("a sentence", |app| !app.window().get_notice().is_empty());
    let notice = app.window().get_notice();
    assert!(notice.contains("Not pasted: another window"), "{notice}");
    // What the person has copied since stays on the clipboard.
    assert_eq!(app.fake.written(), []);
    assert!(!app.fake.calls().contains(&"paste"));
}

#[test]
fn a_late_paste_leaves_the_window_closed() {
    let app = App::open_with(&["one"]);
    let held = app.fake.hold_reads();
    app.copy("slow");
    app.press(Key::Return);
    thread::sleep(Duration::from_millis(2100));
    drop(held);
    app.wait();
    assert!(!app.view.is_open());
    assert!(!app.fake.calls().contains(&"paste"));
    app.view.open();
    let notice = app.window().get_notice();
    assert!(notice.contains("Not pasted: it took too long"), "{notice}");
}

#[test]
fn opening_the_window_again_ends_a_paste_that_still_waits() {
    let app = App::open_with(&["one", "two"]);
    let held = app.fake.hold_reads();
    app.copy("slow");
    app.press(Key::Return);
    app.until("the slow copy", |app| app.fake.reads() == 3);
    // The same app is still in front, since nothing happened there.
    app.view.on_event(HOTKEY);
    app.until("the rows", |app| app.lines().len() == 2);
    app.select(1);
    app.press(Key::Return);
    drop(held);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    app.wait();
    let pastes = app.fake.calls().iter().filter(|c| **c == "paste").count();
    assert_eq!(pastes, 1);
}

#[test]
fn without_an_app_in_front_a_paste_only_copies() {
    let app = App::open_with(&["one"]);
    app.view.on_event(HOTKEY);
    app.fake.put_in_front(None);
    app.view.on_event(HOTKEY);
    app.until("the rows", |app| app.lines() == ["one"]);
    app.press(Key::Return);
    app.until("the window is back", |app| app.view.is_open());
    let notice = app.window().get_notice();
    assert!(notice.contains("no window to paste into"), "{notice}");
    assert_eq!(app.fake.written()[0], format("text/plain", "one"));
    assert!(!app.fake.calls().contains(&"paste"));
}

#[test]
fn permission_is_asked_for_once_and_after_our_own_sentence() {
    let app = App::open_with(&["one"]);
    app.fake.block(Blocked::NeedsPermission);
    let asked = |app: &App| {
        app.fake
            .calls()
            .iter()
            .filter(|c| **c == "ask_to_paste")
            .count()
    };
    for _ in 0..2 {
        let before = asked(&app);
        app.press(Key::Return);
        app.until("the window is back", |app| app.view.is_open());
        assert!(app.window().get_notice().contains("Accessibility"));
        assert_eq!(asked(&app), before);
        app.view.close();
        assert_eq!(asked(&app), 1);
        app.view.open();
        app.until("the rows", |app| app.lines() == ["one"]);
    }
}

#[test]
fn a_busy_clipboard_is_tried_again() {
    let app = App::open_with(&["one"]);
    app.fake.keep_busy(5);
    app.press(Key::Return);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));

    app.view.open();
    app.until("the rows", |app| app.lines() == ["one"]);
    app.fake.keep_busy(6);
    app.press(Key::Return);
    app.until("the window is back", |app| app.view.is_open());
    let notice = app.window().get_notice();
    assert!(
        notice.contains("another program is using the clipboard"),
        "{notice}"
    );
    assert_eq!(app.calls("give_way")[..6], ["write"; 6]);
}

#[test]
fn closing_frees_the_rows_and_later_the_window() {
    let app = App::open_with(&["one", "two"]);
    app.until("the preview", |app| {
        !app.window().get_preview().text.is_empty()
    });
    let window = app.window();
    app.view.tell(Cause::SettingsProblem, "Something.");
    // What is still on its way must not bring anything back.
    app.copy("three");
    app.view.close();
    app.wait();
    assert_eq!(window.get_rows().row_count(), 0);
    assert_eq!(window.get_preview().text, "");
    assert_eq!(window.get_notice(), "");
    assert!(app.fake.reads() == 3 && app.view.window().is_none());

    let weak = window.as_weak();
    drop(window);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(50));
    app.wait();
    assert!(weak.upgrade().is_some());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(10));
    app.wait();
    assert!(weak.upgrade().is_none());
    assert_eq!(app.calls("give_way"), ["release_memory"]);
    app.view.on_event(HOTKEY);
    app.until("the rows", |app| app.lines() == ["three", "two", "one"]);
}

#[test]
fn a_window_that_opens_again_is_like_a_new_one() {
    let app = App::open_with(&["one", "two", "three"]);
    app.until("the keys", |app| app.window().get_keys().row_count() > 0);
    let first = app.window().as_weak();
    app.resize(800, 500);
    app.type_text("t");
    app.until("the matches", |app| app.lines() == ["three", "two"]);
    app.press(Key::DownArrow);
    app.view.tell(Cause::SettingsProblem, "Something.");
    app.view.close();
    // Not yet the time for it to go, and closing it again starts that time anew.
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(50));
    app.view.open();
    let window = app.window();
    assert!(first.upgrade().unwrap().window().is_visible());
    assert_eq!(window.get_query(), "");
    // What lasts is told again.
    assert_eq!(window.get_notice(), "Something.");
    assert_eq!(window.get_selected(), 0);
    assert_eq!(window.get_rows().row_count(), 0);
    assert_eq!(window.get_keys().row_count(), 0);
    assert_eq!(window.get_preview().text, "");
    assert!(window.get_loading());
    assert_eq!(window.window().size(), PhysicalSize::new(800, 500));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(50));
    app.until("all the rows", |app| app.lines() == ["three", "two", "one"]);
    assert!(app.view.is_open());
    // The search field has the keyboard.
    app.type_text("one");
    app.until("the match", |app| app.lines() == ["one"]);
    assert_eq!(app.window().get_query(), "one");
    app.view.close();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(50));
    app.wait();
    assert!(first.upgrade().is_some());
}

#[test]
fn losing_the_focus_closes() {
    let app = App::open_with(&["one"]);
    let window = app.window();
    for active in [true, false] {
        window
            .window()
            .dispatch_event(WindowEvent::WindowActiveChanged(active));
        settle();
    }
    assert!(!app.view.is_open());
}

#[test]
fn closing_through_the_system_is_noticed() {
    let app = App::open_with(&["one"]);
    app.window()
        .window()
        .dispatch_event(WindowEvent::CloseRequested);
    assert!(!app.view.is_open());
}

#[test]
fn enter_waits_for_the_search() {
    let app = App::open_with(&["apple", "pear"]);
    app.type_text("apple");
    app.press(Key::Return);
    assert!(app.view.is_open());
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    assert_eq!(app.fake.written()[0], format("text/plain", "apple"));
}

#[test]
fn enter_right_after_the_hotkey_pastes_the_newest_clip() {
    let app = App::open_with(&["one"]);
    app.view.on_event(HOTKEY);
    app.view.on_event(HOTKEY);
    assert_eq!(app.lines(), [""; 0]);
    app.press(Key::Return);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    assert_eq!(app.fake.written()[0], format("text/plain", "one"));
}

#[test]
fn a_move_during_a_search_counts_for_its_rows() {
    let app = App::open_with(&["apple", "pear", "apple pie"]);
    app.type_text("apple");
    app.press(Key::DownArrow);
    // The list that is still there moves as well.
    assert_eq!(app.selected_line(), "pear");
    app.press(Key::Return);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    assert_eq!(app.fake.written()[0], format("text/plain", "apple"));
}

#[test]
fn down_and_enter_before_the_first_rows_paste_the_second_clip() {
    let app = App::open_with(&["one", "two"]);
    app.view.on_event(HOTKEY);
    app.view.on_event(HOTKEY);
    app.press(Key::DownArrow);
    app.press(Key::Return);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    assert_eq!(app.fake.written()[0], format("text/plain", "one"));
}

#[test]
fn escape_and_typing_forget_the_moves() {
    let app = App::open_with(&["one", "two", "three"]);
    app.type_text("e");
    app.press(Key::DownArrow);
    app.press(Key::Return);
    app.press(Key::Escape);
    app.until("the rows", |app| app.lines().len() == 3);
    app.wait();
    assert_eq!(app.window().get_selected(), 0);
    app.type_text("t");
    app.press(Key::DownArrow);
    app.press(Key::Return);
    app.type_text("w");
    app.until("the match", |app| app.lines() == ["two"]);
    app.wait();
    assert!(app.view.is_open());
    assert_eq!(app.fake.written(), []);
}

#[test]
fn closing_forgets_an_enter_that_waits() {
    let app = App::open_with(&["apple", "pear"]);
    app.type_text("apple");
    app.press(Key::Return);
    app.view.close();
    app.view.open();
    app.until("the rows", |app| app.lines().len() == 2);
    app.wait();
    assert!(app.view.is_open());
    assert_eq!(app.fake.written(), []);
}

#[test]
fn a_click_during_a_search_is_for_the_clip_that_was_clicked() {
    let app = App::open_with(&["apple", "pear"]);
    app.type_text("apple");
    app.window().global::<Clips>().invoke_chosen(0, false);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    assert_eq!(app.fake.written()[0], format("text/plain", "pear"));
}

#[test]
fn keys_after_a_click_during_a_search_are_for_the_rows_that_are_there() {
    let paste = |moves, clip| {
        let app = App::open_with(&["apple", "plum", "pear"]);
        app.type_text("apple");
        app.press(Key::DownArrow);
        app.select(0);
        for _ in 0..moves {
            app.press(Key::DownArrow);
        }
        app.press(Key::Return);
        app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
        assert_eq!(app.fake.written()[0], format("text/plain", clip));
    };
    // A thread has one app at most.
    thread::spawn(move || paste(0, "pear")).join().unwrap();
    paste(1, "plum");
}

#[test]
fn a_click_during_a_search_keeps_its_clip_when_the_rows_come() {
    let app = App::open_with(&["apple", "pear", "apple pie"]);
    app.type_text("apple");
    app.press(Key::DownArrow);
    app.press(Key::Return);
    app.select(2);
    assert_eq!(app.selected_line(), "apple");
    app.until("the rows", |app| app.lines().len() == 2);
    app.wait();
    assert_eq!(
        (app.selected_line().as_str(), app.fake.written()),
        ("apple", vec![])
    );
    app.press(Key::Return);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    assert_eq!(app.fake.written()[0], format("text/plain", "apple"));
}

#[test]
fn a_move_after_a_click_during_a_search_is_not_made_again_in_its_rows() {
    let app = App::open_with(&["apple", "apple pie", "pear"]);
    app.type_text("apple");
    app.select(0);
    app.press(Key::DownArrow);
    app.until("the rows", |app| app.lines().len() == 2);
    app.wait();
    assert_eq!(app.window().get_selected(), 0);
}

#[test]
fn enter_right_after_escape_waits_for_all_clips() {
    let paste = |click| {
        let app = App::open_with(&["apple", "apple pie", "pear"]);
        app.type_text("apple");
        app.until("the rows", |app| app.lines().len() == 2);
        if click {
            app.select(1);
        }
        app.press(Key::Escape);
        app.press(Key::Return);
        app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
        assert_eq!(app.fake.written()[0], format("text/plain", "pear"));
    };
    // A thread has one app at most.
    thread::spawn(move || paste(false)).join().unwrap();
    paste(true);
}

#[test]
fn keys_come_from_the_settings() {
    // Slint says Control for Cmd on macOS.
    let chord = if cfg!(target_os = "macos") {
        "Cmd+D"
    } else {
        "Ctrl+D"
    };
    let mut settings = Settings::default();
    settings.keys.bind("delete", Some(chord)).unwrap();
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.copy("one");
    app.view.open();
    app.until("the rows", |app| app.lines() == ["one"]);
    let hints: Vec<_> = app.window().get_keys().iter().collect();
    assert!(hints.iter().any(|h| h.key == chord && h.action == "Remove"));

    app.press(Key::Delete);
    assert_eq!(app.lines(), ["one"]);
    app.hold(Key::Control);
    app.press('d');
    assert_eq!(app.lines(), [""; 0]);
}

#[test]
fn images_are_made_for_the_room_they_have() {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 2000, 1000);
    encoder.set_color(png::ColorType::Grayscale);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[9; 2_000_000]).unwrap();
    writer.finish().unwrap();

    let app = App::new();
    app.view.open();
    app.until("no rows", |app| !app.window().get_loading());
    let capture = Capture {
        formats: vec![Format {
            name: "image/png".into(),
            data: png,
        }],
        source_app: None,
        at: 0,
        origin: Origin::default(),
    };
    app.fake.copy(capture, vec![Source::default()]);
    app.view.on_event(Event::ClipboardChanged);
    app.until("the row", |app| app.lines().len() == 1);
    // The first image is on its way, and made for the room there was until now.
    app.resize(1000, 600);
    let fits = |app: &App| {
        let window = app.window();
        let image = window.get_preview().image.size();
        image.width > 0 && image.width == window.get_preview_width() as u32
    };
    app.until("the image", fits);
    let before = app.window().get_preview().image.size();
    app.resize(1400, 900);
    app.until("a larger one", fits);
    assert!(app.window().get_preview().image.size().width > before.width);
}

#[test]
fn delete_during_a_search_is_for_the_clip_on_the_screen() {
    let app = App::open_with(&["apple", "pear", "apple pie"]);
    app.select(1);
    app.type_text("apple");
    app.press(Key::Delete);
    assert_eq!(app.lines(), ["apple pie", "apple"]);
    app.press(Key::Escape);
    app.wait();
    assert_eq!(app.lines(), ["apple pie", "apple"]);
}

#[test]
fn delete_before_the_first_rows_does_nothing() {
    let app = App::open_with(&["one"]);
    app.view.on_event(HOTKEY);
    app.view.on_event(HOTKEY);
    app.press(Key::Delete);
    app.wait();
    assert_eq!(app.lines(), ["one"]);
}

#[test]
fn a_failed_search_forgets_the_key() {
    let app = App::open_with(&["one"]);
    app.type_text("/[/");
    app.press(Key::Return);
    app.until("a sentence", |app| !app.window().get_notice().is_empty());
    app.press(Key::Escape);
    app.until("the rows again", |app| app.lines() == ["one"]);
    app.copy("two");
    app.until("the next copy", |app| app.lines().len() == 2);
    assert!(app.view.is_open());
    assert_eq!(app.fake.written(), []);
}

#[test]
fn after_a_failed_search_nothing_is_pasted() {
    let app = App::open_with(&["one", "two"]);
    app.type_text("/[/");
    app.until("a sentence", |app| !app.window().get_notice().is_empty());
    app.press(Key::DownArrow);
    assert_eq!(app.selected_line(), "one");
    app.press(Key::Return);
    // Another list of the same search must not wake the key up again.
    app.copy("three");
    app.wait();
    assert!(app.view.is_open());
    assert_eq!(app.fake.written(), []);
    // This one is for the rows that are still there.
    app.press(Key::Delete);
    assert_eq!(app.lines(), ["two"]);
    app.press(Key::Escape);
    app.until("all rows", |app| app.lines() == ["three", "two"]);
    assert_eq!(app.window().get_selected(), 0);
}

#[test]
fn a_held_key_does_not_wait_for_the_search() {
    let app = App::open_with(&["apple", "pear"]);
    app.type_text("apple");
    let text = Key::Return.into();
    app.window()
        .window()
        .dispatch_event(WindowEvent::KeyPressRepeated { text });
    app.until("the matches", |app| app.lines() == ["apple"]);
    app.wait();
    assert!(app.view.is_open());
    assert_eq!(app.fake.written(), []);
}

#[test]
fn a_problem_during_a_paste_is_not_the_one_of_the_paste() {
    let settings = Settings {
        max_clip_mb: 1,
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.copy("one");
    app.view.open();
    app.until("the rows", |app| app.lines() == ["one"]);
    let held = app.fake.hold_reads();
    app.copy(&"a".repeat((1 << 20) + 1));
    app.until("the slow copy", |app| app.fake.reads() == 2);
    app.press(Key::Return);
    drop(held);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    app.wait();
    assert!(!app.view.is_open());
    app.view.open();
    let why = "The text of the last copy is larger than 1 MB, so it was not saved.";
    assert_eq!(app.window().get_notice(), why);
}

#[test]
fn a_problem_does_not_forget_the_key_that_waits() {
    let settings = Settings {
        max_clip_mb: 1,
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.copy("apple");
    app.view.open();
    app.until("the rows", |app| app.lines() == ["apple"]);
    app.catch_up();
    app.copy(&"a".repeat((1 << 20) + 1));
    let problem = app.calls.recv_timeout(PATIENCE).unwrap();
    app.type_text("apple");
    app.press(Key::Return);
    problem(&app.view);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
}

#[test]
fn a_clip_that_is_gone_is_told_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hoardling.db");
    let app = App::with(Store::open(&path).unwrap().store, Settings::default());
    app.copy("one");
    app.view.open();
    app.until("the rows", |app| app.lines() == ["one"]);
    let mut other = Store::open(&path).unwrap().store;
    let id = other.recent(1, None).unwrap()[0].id;
    other.delete(&[id]).unwrap();
    app.press(Key::Return);
    app.until("the window is back", |app| app.view.is_open());
    let notice = app.window().get_notice();
    assert!(notice.contains("no longer there"), "{notice}");
}

#[test]
fn unreadable_settings_pause_recording() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("settings.toml"), "skip_apps = [").unwrap();
    let app = App::loaded(
        Fake::default(),
        Store::in_memory().unwrap(),
        Settings::load(dir.path()),
    );
    app.copy("secret");
    app.view.open();
    assert_eq!(app.window().get_notice(), UNREAD);
    app.view.end_notice(Cause::UnreadSettings);
    let notice = app.window().get_notice();
    assert!(notice.contains("could not be read: "), "{notice}");
    app.wait();
    assert_eq!(app.lines(), [""; 0]);
}

const UNREAD: &str = "Nothing is recorded, because your settings could not be read. Correct the file settings.toml and start Hoardling again, or choose “Record anyway” on the status screen.";

fn app_with_unread_settings() -> App {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("settings.toml"), "skip_apps = ['Vault', 7]").unwrap();
    let loaded = Settings::load(dir.path());
    let app = App::loaded(Fake::default(), Store::in_memory().unwrap(), loaded);
    app.view.open();
    app
}

fn still_records_nothing(app: &App, way: &str) {
    app.wait();
    let notice = app.window().get_notice();
    assert!(notice.ends_with(UNREAD), "{way}: {notice}");
    app.copy("secret");
    app.wait();
    assert!(app.view.is_paused() && app.lines().is_empty(), "{way}");
    assert!(!app.fake.calls().contains(&"resume"), "{way}");
}

#[test]
fn only_record_anyway_goes_on_without_the_settings_that_were_not_read() {
    type Way = fn(&App);
    let ways: [(&str, Way); 4] = [
        ("the tray", |app| app.view.on_event(Event::TrayPause)),
        ("the list of commands", |app| {
            let pause = commands::find("pause").unwrap();
            (pause.run)(&app.view, &app.view.marked());
        }),
        ("the command line", |app| {
            assert!(app.answer(Command::Resume).is_err());
        }),
        ("a mended rule", |app| {
            app.view.change_settings(broken_rule());
            // It fails because of the rule.
            app.view.record_anyway();
            app.until("the reason", |app| {
                app.window().get_notice().contains(BROKEN_RULE)
            });
            app.view.change_settings(Settings::default());
        }),
    ];
    let app = app_with_unread_settings();
    for (name, way) in ways {
        way(&app);
        still_records_nothing(&app, name);
    }

    app.view.record_anyway();
    app.until("the end of the pause", |app| !app.view.is_paused());
    app.copy("two");
    app.until("the copy", |app| app.lines() == ["two"]);
    // From now on a pause is one like any other.
    app.view.pause(true);
    app.resume();
    app.copy("three");
    app.until("the next copy", |app| app.lines() == ["three", "two"]);
}

#[test]
fn a_try_to_record_anyway_that_fails_changes_nothing() {
    let app = app_with_unread_settings();
    app.fake.refuse("resume");
    app.view.record_anyway();
    app.until("the reason", |app| {
        app.window().get_notice().contains("still not recorded")
    });
    app.fake.refuse_nothing();
    app.view.on_event(Event::TrayPause);
    app.wait();
    assert!(app.view.is_paused());
    assert_eq!(app.window().get_notice(), UNREAD);

    // Paused again before it had its turn.
    app.view.record_anyway();
    app.view.pause(true);
    app.wait();
    app.view.pause(false);
    app.wait();
    assert!(app.view.is_paused());
}

#[test]
fn a_start_with_the_computer_opens_no_window_even_if_nothing_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("settings.toml"), "theme = [").unwrap();
    let loaded = Settings::load(dir.path());
    let app = App::loaded(Fake::default(), Store::in_memory().unwrap(), loaded);
    app.view.start_hidden(|text| {
        assert_eq!(text, "Nothing is recorded. The Hoardling icon says why.");
        Ok(())
    });
    assert!(app.view.is_paused() && !app.view.is_open());

    app.view.on_event(Event::TrayOpen);
    // Why nothing is recorded comes first, and what is wrong with the file waits behind it.
    assert_eq!(app.window().get_notice(), UNREAD);
    app.view.end_notice(Cause::UnreadSettings);
    let notice = app.window().get_notice();
    assert!(notice.starts_with("About the settings: "), "{notice}");
}

#[test]
fn a_start_with_the_computer_opens_the_window_only_if_nothing_else_tells_of_the_trouble() {
    let refused = |_: &str| Err(Error::Os("no notice".into()));
    let app = App::new();
    app.view.start_hidden(refused);
    assert!(!app.view.is_open());

    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("settings.toml"), "theme = [").unwrap();
    let loaded = Settings::load(dir.path());
    let app = App::loaded(Fake::default(), Store::in_memory().unwrap(), loaded);
    app.view.start_hidden(refused);
    assert!(app.view.is_open());
}

#[test]
fn win_v_is_taken_before_it_is_registered() {
    let settings = Settings {
        win_v: true,
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    let calls = ["set_hotkey", "take_win_v", "set_hotkey"];
    assert_eq!(app.fake.calls(), calls);
    app.view.on_event(Event::Hotkey(2));
    assert!(app.view.is_open());
}

#[test]
fn win_v_is_left_alone() {
    assert_eq!(App::new().fake.calls(), ["set_hotkey"]);
}

fn app_that_starts_at_login() -> App {
    let settings = Settings {
        autostart: true,
        ..Settings::default()
    };
    App::with(Store::in_memory().unwrap(), settings)
}

#[test]
fn only_a_missing_login_entry_is_written() {
    let app = app_that_starts_at_login();
    for found in [LoginEntry::Current, LoginEntry::Other] {
        app.view.on_login_entry(Ok(found));
    }
    assert_eq!(app.fake.calls(), ["set_hotkey"]);
    app.view.on_login_entry(Ok(LoginEntry::Missing));
    assert_eq!(app.fake.calls(), ["set_hotkey", "start at login"]);
}

#[test]
fn only_our_own_login_entry_is_removed() {
    let app = App::new();
    for found in [LoginEntry::Missing, LoginEntry::Other] {
        app.view.on_login_entry(Ok(found));
    }
    assert_eq!(app.fake.calls(), ["set_hotkey"]);
    app.view.on_login_entry(Ok(LoginEntry::Current));
    assert_eq!(app.fake.calls(), ["set_hotkey", "stay out of login"]);
}

#[test]
fn a_start_at_login_that_fails_is_told() {
    let app = app_that_starts_at_login();
    app.fake.refuse("start at login");
    app.view.on_login_entry(Ok(LoginEntry::Missing));
    app.view.open();
    let notice = app.window().get_notice();
    assert!(
        notice.contains("could not be set up") && notice.contains("refused"),
        "{notice}"
    );
}

#[test]
fn commands_reach_the_window() {
    let app = App::new();
    let done = |command| {
        assert_eq!(app.answer(command), Ok(Vec::new()));
        app.wait();
    };
    done(Command::Start { hidden: true });
    assert!(!app.view.is_open());
    for (command, open) in [
        (Command::Show, true),
        (Command::Hide, false),
        (Command::Start { hidden: false }, true),
    ] {
        done(command);
        assert_eq!(app.view.is_open(), open);
    }
    for command in [Command::Pause, Command::Resume] {
        done(command);
    }
    assert_eq!(app.calls("come_forward"), ["pause", "resume"]);
    assert!(app.answer(Command::Copy(1)).is_err());
}

#[test]
fn a_pause_holds_once_it_is_answered_and_so_does_its_end() {
    let app = App::new();
    app.view.open();
    let held = app.fake.hold_reads();
    app.copy("slow");
    app.until("the read", |app| app.fake.reads() == 1);
    let waits = |answer: &JoinHandle<Answer>| {
        thread::sleep(Duration::from_millis(100));
        !answer.is_finished()
    };
    let answer = app.obey(Command::Pause);
    assert!(waits(&answer));
    app.until("the pause", |_| answer.is_finished());
    assert_eq!(answer.join().unwrap(), Ok(Vec::new()));
    app.fake.copy(capture("secret"), vec![source("Mail")]);
    drop(held);
    app.wait();
    assert_eq!(app.lines(), [""; 0]);

    let answer = app.obey(Command::Resume);
    assert!(waits(&answer));
    app.calls.recv_timeout(PATIENCE).unwrap()(&app.view);
    // The pause ends a turn later.
    assert!(app.view.is_paused() && waits(&answer));
    app.until("its end", |_| answer.is_finished());
    app.copy("wanted");
    app.until("the copy", |app| app.lines() == ["wanted"]);

    app.view.change_settings(broken_rule());
    assert!(app.answer(Command::Resume).is_err());
}

#[test]
fn nothing_is_promised_after_quit_in_the_tray() {
    let app = App::new();
    app.view.on_event(Event::TrayQuit);
    let commands = [
        Command::Show,
        Command::Start { hidden: false },
        Command::Start { hidden: true },
    ];
    let answers = commands.map(|command| app.obey(command));
    app.wait();
    assert!(!app.view.is_open());
    assert!(!answers.iter().any(JoinHandle::is_finished));
}

#[test]
fn the_rules_decide_what_is_recorded() {
    let settings = Settings {
        skip_apps: vec!["Vault".into()],
        max_clip_mb: 1,
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.open();
    app.fake
        .copy(capture("secret"), vec![source("Mail"), source("Vault")]);
    app.view.on_event(Event::ClipboardChanged);
    let notice = |app: &App| app.window().get_notice();
    app.until("the reason", |app| !notice(app).is_empty());
    let left_out = "A copy was left out by the rule \"Vault\".";
    assert_eq!(notice(&app), left_out);
    assert!(app.lines().is_empty());

    let mut copy = capture("one");
    copy.formats[1].data = vec![b'a'; 1 << 20];
    app.fake.copy(copy, vec![source("Mail")]);
    app.view.on_event(Event::ClipboardChanged);
    app.until("the copy", |app| app.lines() == ["one"]);
    let without =
        "A copy was saved without its formatting, because the whole copy is larger than 1 MB.";
    assert_eq!(notice(&app), without);
}

#[test]
fn a_rule_that_cannot_be_used_pauses_recording() {
    let settings = Settings {
        skip_patterns: vec![PatternRule {
            pattern: "(".into(),
            app: None,
        }],
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    assert!(app.view.is_paused());
    let why = "Nothing is recorded because of \"Text to leave out\", entry 1.";
    app.view.open();
    let notice = |app: &App| app.window().get_notice();
    assert!(notice(&app).starts_with(why), "{}", notice(&app));

    app.view.pause(false);
    app.wait();
    assert!(notice(&app).starts_with(why), "{}", notice(&app));
    assert_eq!(app.calls("come_forward"), ["pause"]);
    app.copy("secret");
    app.wait();
    assert!(app.lines().is_empty());
}

const BROKEN_RULE: &str = "Nothing is recorded because of";

fn broken_rule() -> Settings {
    Settings {
        skip_patterns: vec![PatternRule {
            pattern: "(".into(),
            app: None,
        }],
        ..Settings::default()
    }
}

#[test]
fn a_preview_of_code_is_not_empty() {
    let app = App::open_with(&["one"]);
    let code = "let one = 1;";
    // What the window shows is the answer to this.
    let shown =
        app.window()
            .global::<Clips>()
            .invoke_wrap_code(code.into(), ModelRc::default(), 40);
    assert_eq!(shown.text, code);
}

#[test]
fn changed_settings_count_at_once() {
    let app = App::open_with(&["one"]);
    app.until("its preview", |app| {
        app.window().get_preview().text == "one"
    });
    let gate = app.view.gate();
    assert_eq!(app.window().get_preview().kind, PreviewKind::Prose);
    assert!(!gate.control_on.load(Ordering::SeqCst));
    let mut settings = Settings {
        skip_apps: vec!["Vault".into()],
        hotkey: "Ctrl+Alt+H".into(),
        max_clip_mb: 1,
        fixed_width: true,
        command_line: true,
        look: hoardling::settings::Look::Workbench,
        theme: Theme::Dark,
        ..Settings::default()
    };
    settings.keys.bind("delete", Some("F8")).unwrap();
    settings.keys.bind("settings", Some("F9")).unwrap();
    settings.keys.bind("paste-row:2", Some("F10")).unwrap();
    let held = if cfg!(target_os = "macos") {
        "Cmd+,"
    } else {
        "Ctrl+,"
    };
    assert_eq!(app.window().get_settings().key, held);
    assert_eq!(app.window().get_row_keys().row_data(1).unwrap(), "2");
    app.view.change_settings(settings.clone());

    assert_eq!(app.window().get_settings().key, "F9");
    assert_eq!(app.window().get_row_keys().row_data(1).unwrap(), "");
    // The command line can do no more yet, whatever the settings say.
    assert!(!gate.control_on.load(Ordering::SeqCst));
    assert_eq!(app.fake.hotkeys()[&1], "Ctrl+Alt+H");
    let window = app.window();
    let theme = window.global::<hoardling::Theme>();
    assert_eq!(theme.get_look(), hoardling::LookName::Workbench);
    let wanted = theme.get_wanted();
    assert_eq!(wanted, ColorScheme::Dark);
    let hints: Vec<_> = app.window().get_keys().iter().collect();
    assert!(hints.iter().any(|h| h.key == "F8"));
    app.until("the preview in the other font", |app| {
        app.window().get_preview().kind == PreviewKind::Code
    });
    let secret = capture("secret");
    app.fake.copy(secret, vec![source("Vault")]);
    app.view.on_event(Event::ClipboardChanged);
    app.until("it is left out", |app| {
        app.window().get_notice().contains("Vault")
    });
    app.copy(&"x".repeat((1 << 20) + 1));
    app.until("it is too large", |app| {
        app.window().get_notice().contains("larger than 1 MB")
    });
    assert_eq!(app.lines(), ["one"]);
    let saved = Settings::load(app.dir.path());
    assert!(saved.settings == settings);

    app.view.change_settings(Settings::default());
    assert!(!gate.control_on.load(Ordering::SeqCst));
    let saved = Settings::load(app.dir.path());
    assert!(saved.settings == Settings::default());
}

#[test]
fn a_new_rule_counts_for_a_copy_that_a_slow_read_finds_after_it() {
    let app = App::open_with(&["one"]);
    let held = app.fake.hold_reads();
    app.copy("slow");
    app.until("the slow read", |app| app.fake.reads() == 2);
    app.view.change_settings(Settings {
        skip_apps: vec!["Vault".into()],
        ..Settings::default()
    });
    app.fake.copy(capture("secret"), vec![source("Vault")]);
    app.view.on_event(Event::ClipboardChanged);
    drop(held);
    app.wait();
    assert_eq!(app.lines(), ["one"]);
}

#[test]
fn changed_settings_reach_the_history() {
    let app = App::open_with(&["apple", "pear"]);
    app.view.change_settings(Settings {
        paste_moves_up: false,
        ..Settings::default()
    });
    app.select(1);
    app.press(Key::Return);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    app.wait();
    app.view.open();
    app.until("the rows", |app| app.lines().len() == 2);
    assert_eq!(app.lines(), ["pear", "apple"]);
}

#[test]
fn a_mended_rule_ends_its_own_pause() {
    let app = App::with(Store::in_memory().unwrap(), broken_rule());
    app.view.on_event(HOTKEY);
    app.view.change_settings(broken_rule());
    let notice = app.window().get_notice();
    assert!(
        app.view.is_paused() && notice.contains(BROKEN_RULE),
        "{notice}"
    );

    app.view.change_settings(Settings::default());
    app.until("the end of the pause", |app| !app.view.is_paused());
    assert_eq!(app.window().get_notice(), "");
    app.copy("one");
    app.until("the copy", |app| app.lines() == ["one"]);

    app.view.change_settings(broken_rule());
    assert!(app.view.is_paused());
    assert!(app.window().get_notice().contains(BROKEN_RULE));
    app.copy("two");
    app.wait();
    assert_eq!(app.lines(), ["one"]);
}

#[test]
fn a_mended_rule_ends_no_other_pause() {
    // The person has paused, before the rule broke or after it.
    let app = App::new();
    let is_still_paused = |app: &App| {
        app.view.change_settings(Settings::default());
        app.wait();
        app.view.is_paused()
    };
    app.view.pause(true);
    app.view.change_settings(broken_rule());
    assert!(is_still_paused(&app));
    app.resume();
    app.view.change_settings(broken_rule());
    app.view.pause(true);
    assert!(is_still_paused(&app));

    // They want it to go on, and only the rule is in the way.
    app.view.change_settings(broken_rule());
    app.view.pause(false);
    app.wait();
    assert!(app.view.is_paused());
    assert!(!is_still_paused(&app));
}

#[test]
fn a_mended_rule_does_not_stand_in_for_settings_that_were_not_read() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("settings.toml"), "skip_apps = [1]").unwrap();
    let mut loaded = Settings::load(dir.path());
    loaded.settings = broken_rule();
    let app = App::loaded(Fake::default(), Store::in_memory().unwrap(), loaded);
    app.view.change_settings(Settings::default());
    app.wait();
    assert!(app.view.is_paused());
}

#[test]
fn settings_that_cannot_be_saved_count_until_the_end() {
    let app = App::new();
    fs::create_dir(app.dir.path().join("settings.toml")).unwrap();
    app.view.change_settings(Settings {
        fixed_width: true,
        ..Settings::default()
    });
    assert!(app.view.settings().fixed_width);
    app.view.open();
    let notice = app.window().get_notice();
    assert!(notice.contains("could not be saved"), "{notice}");
}

#[test]
fn a_stricter_limit_that_cannot_be_saved_deletes_nothing() {
    let app = App::open_with(&["one", "two", "three"]);
    let file = app.dir.path().join("settings.toml");
    fs::create_dir(&file).unwrap();
    let old = Settings::default;
    let few = Settings {
        max_clips: Some(1),
        ..old()
    };
    let young = Settings {
        max_age_days: Some(1),
        ..old()
    };
    let small = Settings {
        max_history_mb: Some(1),
        ..old()
    };
    let mut young_images = old();
    young_images.kind_limits.image = Some(1);
    let mut one_backup = old();
    one_backup.scheduled_backup.keep = 1;
    for stricter in [one_backup, young, small, young_images, few.clone()] {
        assert!(!app.view.change_settings(stricter));
        assert!(app.view.settings() == old());
    }
    let stay = "The settings could not be saved, so the old limits stay and no clips are deleted.";
    let notice = app.window().get_notice();
    assert!(
        notice.starts_with(stay) && !notice.contains("quits"),
        "{notice}"
    );
    app.view.send(Job::Expire);
    app.wait();
    assert_eq!(app.lines(), ["three", "two", "one"]);

    // Something else in the same go counts until the end.
    let both = Settings {
        theme: Theme::Dark,
        ..few.clone()
    };
    assert!(!app.view.change_settings(both));
    let dark = Settings {
        theme: Theme::Dark,
        ..old()
    };
    assert!(app.view.settings() == dark);
    let others = "The other changes are lost when Hoardling quits.";
    let notice = app.window().get_notice();
    assert!(notice.starts_with(&format!("{stay} {others}")), "{notice}");
    let unsaved = app.view.unsaved();
    assert!(unsaved.clips && unsaved.others && !unsaved.backups);

    fs::remove_dir(&file).unwrap();
    assert!(app.view.change_settings(few));
    assert_eq!(app.view.unsaved(), Unsaved::default());
    app.view.send(Job::Expire);
    app.until("the clean-up", |app| app.lines() == ["three"]);
}

#[test]
fn win_v_is_taken_and_given_back_with_its_switch() {
    let app = App::new();
    app.view.change_settings(Settings {
        win_v: true,
        ..Settings::default()
    });
    assert_eq!(app.fake.hotkeys()[&2], "Win+V");
    app.view.change_settings(Settings::default());
    assert_eq!(app.fake.hotkeys().into_keys().collect::<Vec<_>>(), [1]);
    assert_eq!(app.calls("clear_hotkey"), ["give_back_win_v"]);
    app.view.open();
    assert!(app.window().get_notice().contains("after you sign out"));
}

#[test]
fn the_login_entry_follows_its_switch() {
    let app = App::new();
    app.view.change_settings(Settings {
        autostart: true,
        ..Settings::default()
    });
    app.view.change_settings(Settings::default());
    let calls = app.fake.calls();
    let set = calls.into_iter().filter(|call| call.contains("login"));
    assert_eq!(
        set.collect::<Vec<_>>(),
        ["start at login", "stay out of login"]
    );
}

#[test]
fn the_end_of_the_session_waits_for_the_last_copy() {
    let end = |is_told| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("clips.db");
        let app = App::with(Store::open(&path).unwrap().store, Settings::default());
        // The thread for the clipboard runs once it has read this.
        app.copy("first");
        app.until("the read", |app| app.fake.reads() == 1);
        app.wait();
        app.fake.copy(capture("last"), vec![source("Mail")]);
        if is_told {
            app.view.on_event(Event::ClipboardChanged);
        }
        // Nothing that they send is handled here.
        app.view.finish();
        assert_eq!(app.fake.calls().contains(&"read_last"), !is_told);
        let answer = app.obey(Command::Show);
        thread::sleep(Duration::from_millis(100));
        assert!(!answer.is_finished());
        let store = Store::open(&path).unwrap().store;
        assert_eq!(store.recent(10, None).unwrap()[0].preview, "last");
    };
    // A thread has one app at most.
    thread::spawn(move || end(true)).join().unwrap();
    end(false);
}

#[test]
fn a_slow_program_does_not_hold_up_the_end_of_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let app = App::with(Store::open(&path).unwrap().store, Settings::default());
    app.view.open();
    app.copy("one");
    app.until("the copy", |app| app.lines() == ["one"]);
    let _held = app.fake.hold_reads();
    app.copy("slow");
    let start = Instant::now();
    app.view.finish();
    // Waiting twice in vain would take this long.
    assert!(start.elapsed() < Duration::from_secs(4));
}

#[test]
fn what_the_end_of_the_session_loses_is_in_the_log() {
    let app = App::open_with(&["one"]);
    let (_go_on, may_go_on) = mpsc::channel::<()>();
    app.view.send(Job::With(Box::new(move |_| {
        let _ = may_go_on.recv();
        Box::new(|_| {})
    })));
    app.view.send(Job::With(Box::new(|store| {
        store.add(&capture("the edit")).unwrap();
        Box::new(|_| {})
    })));
    app.view.finish();
    let lines = log::recent();
    assert!(lines.iter().any(|line| line.contains("may be lost")));
}

#[test]
fn copies_that_wait_for_a_locked_history_get_time_at_the_end() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let app = App::with(Store::open(&path).unwrap().store, Settings::default());
    let other = rusqlite::Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    app.copy("one");
    app.until("the read", |app| app.fake.reads() == 1);
    app.wait();
    // The thread for the clipboard is stuck, so it never tells the worker to stop.
    let _held = app.fake.hold_reads();
    app.copy("slow");
    app.until("the slow read", |app| app.fake.reads() == 2);
    let freed = thread::spawn(move || {
        thread::sleep(Duration::from_secs(3));
        other.execute_batch("COMMIT").unwrap();
        other
    });
    app.view.finish();
    let clips = "SELECT count(*) FROM clips";
    let reader = rusqlite::Connection::open(&path).unwrap();
    let saved: u32 = reader.query_row(clips, [], |row| row.get(0)).unwrap();
    assert_eq!(saved, 1);
    freed.join().unwrap();
}

#[test]
fn a_history_that_cannot_be_opened_is_tried_again() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    // A folder in its place looks like a file that another program does not share.
    fs::create_dir(&path).unwrap();
    let opened = Rc::new(RefCell::new(None));
    let open = |patience| {
        let slot = opened.clone();
        let until = Instant::now() + patience;
        open_history(path.clone(), until, move |opened| {
            slot.replace(Some(opened.map(drop)));
        });
    };
    open(PATIENCE);
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(3));
    assert!(opened.borrow().is_none());
    fs::remove_dir(&path).unwrap();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(3));
    assert!(matches!(opened.take(), Some(Ok(()))));

    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    open(Duration::ZERO);
    assert!(matches!(opened.take(), Some(Err(_))));
}

#[test]
fn a_window_that_says_why_it_cannot_run_stays() {
    i_slint_backend_testing::init_no_event_loop();
    let ends = Rc::new(Cell::new(0));
    let end = {
        let ends = ends.clone();
        move || ends.set(ends.get() + 1)
    };
    let window = view::give_up("The disk is gone", end).unwrap();
    assert_eq!(window.get_notice(), "The disk is gone.");
    let send = |event| window.window().dispatch_event(event);
    let press = |key: Key| {
        send(WindowEvent::KeyPressed { text: key.into() });
        send(WindowEvent::KeyReleased { text: key.into() });
        settle();
    };
    settle();
    send(WindowEvent::WindowActiveChanged(true));
    settle();
    press(Key::Return);
    send(WindowEvent::WindowActiveChanged(false));
    settle();
    assert_eq!(ends.get(), 0);

    send(WindowEvent::WindowActiveChanged(true));
    press(Key::Escape);
    assert_eq!(ends.get(), 1);
    send(WindowEvent::CloseRequested);
    assert_eq!(ends.get(), 2);
}

#[test]
fn after_a_failed_paste_the_next_one_is_for_the_app_in_front() {
    let app = App::open_with(&["one"]);
    let paste = |why| {
        app.fake.block(why);
        app.press(Key::Return);
        app.until("the window", |app| {
            app.view.is_open() && !app.window().get_loading()
        });
        app.fake.target()
    };
    let first = app.fake.target();
    app.fake.put_in_front(Some(2));
    assert_eq!(paste(Blocked::NotInFront), first);
    let next = paste(Blocked::NoTarget);
    assert_ne!(next, first);
    assert!(next.is_some());
}

#[test]
fn a_hotkey_that_is_taken_is_tried_again() {
    let app = App::new();
    app.fake.refuse("set_hotkey");
    app.view.on_woke();
    let notice = |app: &App| {
        app.view.open();
        let notice = app.window().get_notice();
        app.view.close();
        notice
    };
    let taken = "The hotkey for the window does not work: another program or hotkey already uses it. Choose other keys in the settings.";
    assert_eq!(notice(&app), taken);
    // It is still so.
    assert_eq!(notice(&app), taken);

    app.fake.refuse_nothing();
    assert_eq!(notice(&app), "");
    assert_eq!(app.fake.calls().last(), Some(&"give_way"));
    assert!(app.calls("register_again").contains(&"set_hotkey"));
    let tries = |app: &App| {
        let calls = app.fake.calls();
        calls.iter().filter(|call| **call == "set_hotkey").count()
    };
    let before = tries(&app);
    notice(&app);
    assert_eq!(tries(&app), before);

    // It is news when it is lost once more.
    app.fake.refuse("set_hotkey");
    app.view.on_woke();
    assert_eq!(notice(&app), taken);

    // It goes as soon as the key works again, also in an open window.
    app.view.open();
    app.fake.refuse_nothing();
    app.view.on_woke();
    assert_eq!(app.window().get_notice(), "");
}

/// With Win+V on, and this call failing from the start.
fn app_that_cannot(call: &'static str) -> App {
    let settings = Settings {
        win_v: true,
        ..Settings::default()
    };
    let fake = Fake::default();
    fake.refuse(call);
    App::on(fake, Store::in_memory().unwrap(), settings)
}

#[test]
fn win_v_that_cannot_be_had_is_told() {
    let app = app_that_cannot("take_win_v");
    app.view.open();
    let why = "Win+V does not work: the system did not accept it. Turn “Open with Win+V” off and on again in the settings, then sign in to Windows again.";
    assert_eq!(app.window().get_notice(), why);
}

#[test]
fn a_hotkey_that_is_free_again_is_not_told_of() {
    let app = app_that_cannot("set_hotkey");
    app.fake.refuse_nothing();
    app.view.open();
    assert_eq!(app.window().get_notice(), "");
    app.view.on_event(Event::Hotkey(2));
    assert!(!app.view.is_open());
}

#[test]
fn a_clipboard_that_cannot_be_read_is_told() {
    let app = App::open_with(&["one"]);
    app.fake.refuse("read");
    app.copy("two");
    app.until("the reason", |app| !app.window().get_notice().is_empty());
    let why = "The last copy was not saved: refused for a test.";
    assert_eq!(app.window().get_notice(), why);
    app.fake.refuse_nothing();
    app.copy("three");
    app.until("the next copy", |app| app.lines() == ["three", "one"]);
}

#[test]
fn nothing_is_recorded_while_paused() {
    let app = App::open_with(&["one"]);
    app.view.on_event(Event::TrayPause);
    app.copy("secret");
    app.wait();
    assert_eq!(app.lines(), ["one"]);
    app.view.on_event(Event::TrayPause);
    app.until("both", |app| {
        app.calls("come_forward") == ["pause", "resume"]
    });
    app.copy("two");
    app.until("the next copy", |app| app.lines() == ["two", "one"]);
}

#[test]
fn a_read_without_a_copy_leaves_no_copy_missed() {
    use hoardling_sys::Clipboard;

    let app = App::open_with(&["one"]);
    let shown = |app: &App| {
        let change = app.fake.number();
        let shown = health::Event::Shown { change };
        app.view.health.borrow_mut().handle(shown)
    };
    assert_eq!(shown(&app), Action::Nothing);
    // Somebody empties the clipboard, and then our own paste is on it.
    for formats in [&[][..], &[format("text/plain", "ours")]] {
        app.fake.write(formats).unwrap();
        app.view.on_event(Event::ClipboardChanged);
        app.wait();
        assert_eq!(shown(&app), Action::Nothing);
    }
    // Without an event it is one.
    app.fake.write(&[]).unwrap();
    assert_eq!(shown(&app), Action::RestartListener);
}

#[test]
fn a_copy_that_a_closed_history_does_not_get_is_told() {
    let app = App::open_with(&["one"]);
    let stays_closed = || -> (Option<Store>, view::Call) { (None, Box::new(|_| {})) };
    app.view.send(Job::Reopen(Box::new(stays_closed)));
    app.wait();
    app.window().set_notice("".into());
    // Somebody has locked it, and the window asks for the key.
    app.view.set_no_history(true);
    app.copy("two");
    app.wait();
    assert_eq!(app.window().get_notice(), "");
    assert_eq!(app.view.health.borrow().status().saving, None);

    app.view.set_no_history(false);
    app.copy("three");
    let lost = "The last copy was not saved: the history is not open.";
    app.until("the reason", |app| app.window().get_notice() == lost);
    let saving = app.view.health.borrow().status().saving.clone();
    assert_eq!(saving, Some(Problem::NotSaved(NotSaved::Other)));
}

#[test]
fn a_pause_reaches_a_read_that_is_still_to_come() {
    let app = App::open_with(&["one"]);
    app.fake.set_unfinished(true);
    app.copy("two");
    app.view.pause(true);
    app.copy("secret");
    app.view.pause(false);
    app.wait();
    assert_eq!(app.lines(), ["one"]);
    assert_eq!(app.fake.reads(), 1);
}

#[test]
fn a_pause_reaches_a_read_that_is_under_way() {
    let app = App::open_with(&["one"]);
    let held = app.fake.hold_reads();
    app.copy("two");
    app.until("the read", |app| app.fake.reads() == 2);
    app.view.pause(true);
    app.copy("secret");
    app.view.pause(false);
    drop(held);
    app.wait();
    assert_eq!(app.lines(), ["one"]);
}

#[test]
fn the_first_copy_after_a_pause_is_recorded() {
    let app = App::open_with(&["one"]);
    let held = app.fake.hold_reads();
    app.copy("two");
    app.until("the read", |app| app.fake.reads() == 2);
    // This one waits behind the slow one, and the pause makes it worthless.
    app.copy("three");
    app.view.pause(true);
    app.resume();
    app.copy("four");
    drop(held);
    app.until("the copy", |app| app.lines() == ["four", "one"]);
}

#[test]
fn a_change_from_before_the_end_of_a_pause_is_not_read_after_it() {
    let app = App::open_with(&["one"]);
    app.view.pause(true);
    app.view.pause(false);
    // It was noticed before the calls for the pause had their turn.
    app.copy("secret");
    app.wait();
    assert_eq!(app.calls("come_forward"), ["pause", "resume"]);
    assert_eq!(app.lines(), ["one"]);
}

#[test]
fn a_pause_that_is_wanted_again_at_once_goes_on() {
    let app = App::open_with(&["one"]);
    for _ in 0..3 {
        app.view.on_event(Event::TrayPause);
    }
    app.copy("secret");
    app.wait();
    assert_eq!(app.calls("come_forward"), ["pause"]);
    assert_eq!(app.lines(), ["one"]);
}

#[test]
fn a_pause_that_cannot_end_goes_on() {
    let app = App::open_with(&["one"]);
    app.fake.refuse("resume");
    app.view.pause(true);
    app.view.pause(false);
    let calls = ["pause", "resume", "pause"];
    app.until("the try", |app| app.calls("come_forward") == calls);
    let notice = app.window().get_notice();
    assert!(notice.contains("still not recorded"), "{notice}");
    app.copy("secret");
    app.wait();
    assert_eq!(app.lines(), ["one"]);
}

#[test]
fn a_bad_query_is_explained_until_it_is_changed() {
    let app = App::open_with(&["one"]);
    app.type_text("/[/");
    app.until("a sentence", |app| {
        app.window().get_notice().contains("bad pattern")
    });
    app.press(Key::Backspace);
    assert_eq!(app.window().get_notice(), "");
}

#[test]
fn a_search_that_was_cut_short_says_so() {
    let mut store = Store::in_memory().unwrap();
    store.set_search_budget(Duration::ZERO);
    let app = App::with(store, Settings::default());
    app.copy("apple");
    app.view.open();
    app.until("the rows", |app| app.lines() == ["apple"]);
    assert_eq!(app.window().get_notice(), "");

    // Too short for the index, so every clip has to be read.
    app.type_text("ap");
    app.until("the notice", |app| {
        app.window().get_notice().contains("may be missing")
    });
    app.type_text("ple");
    app.until("the rows", |app| app.lines() == ["apple"]);
    assert_eq!(app.window().get_notice(), "");
}

#[test]
fn problems_wait_for_the_window() {
    let settings = Settings {
        max_clip_mb: 1,
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.copy(&"a".repeat((1 << 20) + 1));
    app.wait();
    assert!(!app.view.is_open());
    app.view.on_event(HOTKEY);
    assert!(app.window().get_notice().contains("larger than 1 MB"));
}

#[test]
fn a_problem_that_comes_again_is_told_once() {
    let app = App::new();
    let told = [
        (Cause::SettingsProblem, "One."),
        (Cause::HistoryTrouble, "Two."),
        (Cause::SettingsProblem, "One."),
    ];
    for (cause, text) in told {
        app.view.tell(cause, text);
    }
    app.view.open();
    // A failed operation before news.
    assert_eq!(app.window().get_notice(), "Two.");
    app.view.end_notice(Cause::HistoryTrouble);
    assert_eq!(app.window().get_notice(), "One.");
    app.view.end_notice(Cause::SettingsProblem);
    assert_eq!(app.window().get_notice(), "");
}

#[test]
fn the_preview_shows_when_the_clip_was_copied_again() {
    let app = App::new();
    let capture = Capture {
        formats: vec![format("text/plain", "one")],
        source_app: None,
        at: 0,
        origin: Origin::default(),
    };
    app.fake.copy(capture, vec![Source::default()]);
    app.view.on_event(Event::ClipboardChanged);
    app.view.open();
    let is_old = |app: &App| {
        let detail = app.window().get_preview().detail;
        detail.contains("1970") || detail.contains("1969")
    };
    app.until("the old time", is_old);
    app.copy("one");
    app.until("the new time", |app| !is_old(app));
    assert_eq!(app.lines(), ["one"]);
}

#[test]
fn quitting_keeps_the_last_copy() {
    let quit = |late, after_a_pause| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hoardling.db");
        let store = Store::open(&path).unwrap().store;
        let app = App::with(store, Settings::default());
        app.copy("first");
        app.until("the read", |app| app.fake.reads() == 1);
        app.wait();
        if after_a_pause {
            for command in [Command::Pause, Command::Resume] {
                assert_eq!(app.answer(command), Ok(Vec::new()));
            }
        }
        app.fake.copy(capture("last"), vec![source("Mail")]);
        let post = app.post.clone();
        thread::spawn(move || {
            thread::sleep(late);
            let _ = post.send(Box::new(|view| view.on_event(Event::ClipboardChanged)));
        });
        app.view.on_event(Event::TrayQuit);
        let reader = rusqlite::Connection::open(&path).unwrap();
        app.until("the last copy", |_| {
            let last = "SELECT count(*) FROM clips WHERE preview = 'last'";
            reader.query_row(last, [], |row| row.get(0)) == Ok(1)
        });
    };
    // On a Mac the event can come that late. A thread has one app at most.
    let late = Duration::from_millis(250);
    for (late, after_a_pause) in [(Duration::ZERO, false), (late, false), (late, true)] {
        thread::spawn(move || quit(late, after_a_pause))
            .join()
            .unwrap();
    }
}

#[test]
fn a_row_key_pastes_that_row() {
    let app = App::open_with(&["apple", "pear"]);
    app.view.run("paste-row:2", false);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    assert_eq!(app.fake.written()[0], format("text/plain", "apple"));
}

#[test]
fn a_row_key_during_a_search_pastes_no_old_row() {
    let app = App::open_with(&["apple", "pear"]);
    app.type_text("apple");
    app.view.run("paste-row:1", false);
    app.wait();
    assert_eq!(app.fake.written(), []);
    app.view.run("paste-row:1", false);
    app.until("the paste", |app| app.fake.calls().ends_with(&["paste"]));
    assert_eq!(app.fake.written()[0], format("text/plain", "apple"));
}

#[test]
fn a_row_key_pastes_nothing_after_a_failed_search() {
    let app = App::open_with(&["apple", "pear"]);
    app.type_text("/[/");
    app.until("the error", |app| !app.window().get_notice().is_empty());
    app.view.run("paste-row:1", false);
    app.wait();
    assert_eq!(app.fake.written(), []);
}

fn spoken(app: &App) -> String {
    let window = app.window();
    let mut found = ElementHandle::find_by_element_id(&window, "MainWindow::spoken");
    let label = found.next().expect("the spoken line").accessible_label();
    label.unwrap_or_default().into()
}

fn total(app: &App) -> SharedString {
    app.window().global::<Clips>().get_total()
}

fn half_a_second() {
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(500));
}

#[test]
fn after_a_search_a_screen_reader_hears_how_many_matches_there_are() {
    let app = App::open_with(&["apple", "pear", "apple pie"]);
    assert_eq!(
        (app.window().get_count(), total(&app)),
        ("".into(), "3".into())
    );
    app.press(Key::DownArrow);
    let before = spoken(&app);
    assert!(before.starts_with("pear"), "{before}");
    app.type_text("apple");
    app.until("the matches", |app| app.window().get_count() == "2 of 3");
    assert_eq!(spoken(&app), before);
    half_a_second();
    assert_eq!(spoken(&app), "2 matches");

    app.press(Key::DownArrow);
    assert!(spoken(&app).starts_with("apple"), "{}", spoken(&app));
    app.press(Key::Escape);
    app.until("everything", |app| total(app) == "3");
    half_a_second();
    assert!(!spoken(&app).contains("match"), "{}", spoken(&app));
}

#[test]
fn a_move_right_after_a_search_is_not_talked_over() {
    let app = App::open_with(&["apple", "pear", "apple pie"]);
    app.type_text("apple");
    app.until("the matches", |app| app.lines().len() == 2);
    app.press(Key::DownArrow);
    half_a_second();
    assert_eq!(app.window().get_status(), "");
}

#[test]
fn the_matches_are_told_in_the_language_of_the_window() {
    let settings = Settings {
        language: "de".into(),
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.on_event(HOTKEY);
    app.copy("apple");
    app.until("the copy", |app| app.lines().len() == 1);
    app.type_text("apple");
    app.until("the match", |app| app.window().get_count() == "1 von 1");
    half_a_second();
    assert_eq!(app.window().get_status(), "1 Treffer");
}

// The clock of the worker stands still while a Mac sleeps.
#[test]
fn what_had_to_leave_during_sleep_leaves_when_the_computer_wakes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clips.db");
    let mut store = Store::open(&path).unwrap().store;
    store.add(&capture("one")).unwrap();
    let app = App::with(store, Settings::default());
    app.view.on_event(HOTKEY);
    app.until("the clip", |app| app.lines() == ["one"]);
    app.press(Key::Delete);
    app.until("an empty list", |app| total(app).is_empty());
    app.wait();
    let other = rusqlite::Connection::open(&path).unwrap();
    let long_ago = "UPDATE clips SET deleted_at = 1";
    assert_eq!(other.execute(long_ago, []).unwrap(), 1);
    app.wait();
    let count = || -> u32 {
        let clips = "SELECT count(*) FROM clips";
        other.query_row(clips, [], |row| row.get(0)).unwrap()
    };
    assert_eq!(count(), 1);
    app.view.on_woke();
    app.until("it to leave the file", |_| count() == 0);
}

#[test]
fn a_private_mark_leaves_no_copy_missed() {
    let app = App::open_with(&["one"]);
    app.fake.mark_private(vec![source("notepad.exe")]);
    app.view.on_event(Event::ClipboardChanged);
    app.wait();
    let change = hoardling_sys::Clipboard::number(&app.fake);
    let shown = health::Event::Shown { change };
    assert_eq!(app.view.health.borrow_mut().handle(shown), Action::Nothing);
    assert_eq!(app.window().get_notice(), "");
}
