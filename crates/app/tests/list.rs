//! The list of clips in the real window: its places, what is picked, and what a search shows.

mod desk;

use desk::*;
use hoardling::settings::{Look, Settings};
use hoardling::worker::Job;
use hoardling::{ClipRow, Clips, PreviewKind};
use hoardling_core::{Capture, ClipId, GroupId, Origin, Store};
use slint::language::KeyboardModifiers;
use slint::platform::Key;
use slint::{ComponentHandle, Model};
use std::time::UNIX_EPOCH;

fn places(app: &App) -> Vec<(String, String)> {
    let places = app.window().global::<Clips>().get_places();
    let places = places.iter().map(|p| (p.label.into(), p.number.into()));
    places.collect()
}

fn visit(app: &App, id: &str) {
    app.window().global::<Clips>().invoke_visit(id.into());
}

fn click(app: &App, index: i32, control: bool, shift: bool) {
    let mut held = KeyboardModifiers::default();
    (held.control, held.shift) = (control, shift);
    let window = app.window();
    window.global::<Clips>().invoke_pick(index, held);
    settle();
}

fn picked(app: &App) -> Vec<String> {
    let picked = app.window().global::<Clips>().get_picked();
    picked.iter().map(|row| row.line.into()).collect()
}

fn rows(app: &App) -> Vec<ClipRow> {
    app.window().get_rows().iter().collect()
}

fn found(text: &str, spans: slint::ModelRc<hoardling::Span>) -> Vec<String> {
    let part = |s: hoardling::Span| text[s.start as usize..s.end as usize].to_string();
    spans.iter().map(part).collect()
}

/// Copied so many minutes ago. The one that is added last is the newest for the history.
fn add(store: &mut Store, minutes: i64, text: &str) -> ClipId {
    let now = UNIX_EPOCH.elapsed().unwrap().as_millis() as i64;
    let clip = Capture {
        formats: vec![format("text/plain", text)],
        source_app: Some("notepad.exe".into()),
        at: now - minutes * 60_000,
        origin: Origin::default(),
    };
    store.add(&clip).unwrap();
    store
        .recent(1000, None)
        .unwrap()
        .iter()
        .find(|row| row.preview == text)
        .unwrap()
        .id
}

#[test]
fn a_place_has_its_clips_and_keeps_the_search() {
    let app = App::open_with(&["pear", "https://pear.org/a", "let pear = apple();"]);
    let labels: Vec<_> = places(&app).into_iter().map(|(label, _)| label).collect();
    let fixed = ["All", "Kept", "Text", "Code", "Links", "Pictures", "Files"];
    assert_eq!(labels, fixed);
    assert_eq!(places(&app)[0].1, "3");

    visit(&app, "link");
    app.until("the links", |app| app.lines() == ["https://pear.org/a"]);
    visit(&app, "code");
    app.until("the code", |app| app.lines() == ["let pear = apple();"]);
    app.type_text("pear");
    app.until("the search", |app| app.window().get_count() == "1 of 3");
    assert!(places(&app).iter().all(|(_, number)| number.is_empty()));
    visit(&app, "all");
    app.until("all of them", |app| app.lines().len() == 3);
    assert_eq!(app.window().get_query(), "pear");
    assert_eq!(app.window().get_count(), "3 of 3");

    app.view.close();
    app.view.open();
    assert_eq!(app.window().global::<Clips>().get_place(), "all");
}

#[test]
fn kept_clips_can_be_opened_with_one_command_and_closed_with_the_same() {
    let mut store = Store::in_memory().unwrap();
    let kept = add(&mut store, 9, "kept");
    add(&mut store, 1, "other");
    store.set_keep(&[kept], true).unwrap();
    let app = App::with(store, Settings::default());
    app.view.open();
    app.until("the rows", |app| app.lines() == ["other", "kept"]);
    assert_eq!(app.window().global::<Clips>().get_kept(), "1");
    assert!(app.view.run("show-kept", false));
    app.until("the kept one", |app| app.lines() == ["kept"]);
    assert!(app.view.run("show-kept", false));
    app.until("both", |app| app.lines().len() == 2);
}

#[test]
fn a_group_that_is_gone_gives_way_to_all_clips() {
    let mut store = Store::in_memory().unwrap();
    let one = add(&mut store, 2, "one");
    add(&mut store, 1, "two");
    let work = store.add_group(None, "Work").unwrap();
    let inside = store.add_group(Some(work), "Letters").unwrap();
    store.set_group(&[one], Some(inside)).unwrap();
    let app = App::with(store, Settings::default());
    app.view.open();
    app.until("the rows", |app| app.lines().len() == 2);
    let shown = app.window().global::<Clips>().get_places();
    let shown: Vec<_> = shown.iter().skip(7).collect();
    let shown: Vec<_> = shown
        .iter()
        .map(|p| (p.label.as_str(), p.depth, p.group))
        .collect();
    assert_eq!(shown, [("Work", 0, true), ("Letters", 1, true)]);

    visit(&app, &inside.0.to_string());
    app.until("its clip", |app| app.lines() == ["one"]);
    remove_group(&app, inside);
    app.until("the others", |app| app.lines().len() == 2);
    assert_eq!(app.window().global::<Clips>().get_place(), "all");
}

fn remove_group(app: &App, id: GroupId) {
    app.view.send(Job::With(Box::new(move |store| {
        store.remove_group(id, false).unwrap();
        Box::new(|_| {})
    })));
    // The app lists the clips again after a copy.
    app.copy("two");
}

#[test]
fn clips_are_picked_in_the_order_of_the_clicks() {
    let app = App::open_with(&["one", "two", "three", "four"]);
    assert_eq!(app.lines(), ["four", "three", "two", "one"]);
    click(&app, 2, true, false);
    click(&app, 1, true, false);
    assert_eq!(picked(&app), ["four", "two", "three"]);
    let order: Vec<_> = rows(&app).iter().map(|row| row.order.to_string()).collect();
    assert_eq!(order, ["1", "3", "2", ""]);
    assert_eq!(app.window().get_status(), "3 clips selected");
    let actions = app.window().get_keys();
    assert!(actions.iter().any(|hint| hint.action == "Remove 3"));

    // Out again, and the one that was picked last is open.
    click(&app, 1, true, false);
    assert_eq!(picked(&app), ["four", "two"]);
    assert_eq!(app.window().get_selected(), 2);
    click(&app, 2, true, false);
    assert_eq!(picked(&app), [""; 0]);
    assert!(
        rows(&app)
            .iter()
            .all(|row| !row.marked && row.order.is_empty())
    );
    assert_eq!(app.selected_line(), "four");
}

#[test]
fn the_keys_follow_the_open_clip() {
    let mut store = Store::in_memory().unwrap();
    let files = Capture {
        formats: vec![format("text/uri-list", "file:///home/mira/lease.pdf")],
        ..capture("")
    };
    store.add(&files).unwrap();
    add(&mut store, 1, "words");
    let app = App::with(store, Settings::default());
    app.view.open();
    app.until("the rows", |app| app.lines().len() == 2);
    let plain = || {
        let keys = app.window().get_keys();
        let hint = keys.iter().find(|hint| hint.id == "paste-plain");
        hint.unwrap().action.to_string()
    };
    let at = |line: &str| app.lines().iter().position(|l| l == line).unwrap() as i32;
    for _ in 0..2 {
        click(&app, at("lease.pdf"), false, false);
        assert_eq!(plain(), "Paste paths");
        click(&app, at("words"), false, false);
        assert_eq!(plain(), "Paste plain");
    }
}

#[test]
fn shift_picks_everything_between_and_a_plain_click_ends_it() {
    let app = App::open_with(&["one", "two", "three", "four"]);
    click(&app, 2, false, false);
    click(&app, 0, false, true);
    assert_eq!(picked(&app), ["two", "three", "four"]);
    click(&app, 3, false, true);
    assert_eq!(picked(&app), ["two", "one"]);
    click(&app, 1, false, false);
    assert_eq!(picked(&app), [""; 0]);
}

#[test]
fn what_is_picked_leaves_together_and_outlives_a_new_copy() {
    let app = App::open_with(&["one", "two", "three", "four"]);
    click(&app, 1, false, false);
    click(&app, 2, true, false);
    app.copy("five");
    app.until("the copy", |app| app.lines().len() == 5);
    assert_eq!(picked(&app), ["three", "two"]);
    assert_eq!(app.selected_line(), "two");
    app.press(Key::Delete);
    assert_eq!(app.lines(), ["five", "four", "one"]);
    assert_eq!(app.selected_line(), "one");
    assert_eq!(picked(&app), [""; 0]);
    app.wait();
    assert_eq!(app.lines(), ["five", "four", "one"]);
}

#[test]
fn a_search_is_marked_in_the_row_and_in_the_preview() {
    let app = App::open_with(&["one", "a line\nof an apple tree and another apple"]);
    app.type_text("apple");
    app.until("the match", |app| app.lines().len() == 1);
    let row = rows(&app).remove(0);
    assert_eq!(found(&row.line, row.matches), ["apple", "apple"]);
    app.until("its preview", |app| {
        !app.window().get_preview().position.is_empty()
    });
    let preview = app.window().get_preview();
    assert_eq!(preview.position, "Match 1 of 2");
    assert_eq!(found(&preview.text, preview.matches), ["apple", "apple"]);

    app.type_text(" tree");
    app.until("the longer one", |app| {
        app.window().get_preview().position == "Match 1 of 1"
    });
    for _ in 0..10 {
        app.press(Key::Backspace);
    }
    app.until("no search", |app| app.lines().len() == 2);
    app.until("no marks", |app| {
        app.window().get_preview().position.is_empty()
    });
}

#[test]
fn a_match_far_down_in_a_text_is_what_its_row_shows() {
    let text = format!(
        "{}and then the needle at last",
        "hay and more hay\n".repeat(500)
    );
    let app = App::open_with(&[&text]);
    assert!(app.lines()[0].starts_with("hay and"));
    app.type_text("needle");
    app.until("the part with the match", |app| {
        app.lines()[0].contains("needle")
    });
    let row = rows(&app).remove(0);
    assert!(row.line.starts_with('…'), "{}", row.line);
    assert_eq!(found(&row.line, row.matches), ["needle"]);
}

#[test]
fn the_first_page_has_older_clips_that_are_kept() {
    for (look, first) in [(Look::Sheet, true), (Look::Workbench, false)] {
        let mut store = Store::in_memory().unwrap();
        let kept: Vec<_> = (0..5)
            .rev()
            .map(|n| add(&mut store, 1000 + n, &format!("kept {n}")))
            .collect();
        store.set_keep(&kept, true).unwrap();
        for n in (0..50).rev() {
            add(&mut store, n, &format!("clip {n}"));
        }
        let settings = Settings {
            look,
            ..Settings::default()
        };
        let app = App::with(store, settings);
        app.view.open();
        app.until("the rows", |app| app.lines().len() == 55);
        // Until the window is there, the app only guesses how much of the list is in sight.
        app.copy("clip 0");
        app.wait();
        let page = app.window().global::<Clips>().get_page() as usize;
        assert!(page > 6, "{page} rows");
        let rows = rows(&app);
        let at = if first { 0 } else { page - 3 };
        let lines: Vec<_> = rows[at..at + 3]
            .iter()
            .map(|row| row.line.as_str())
            .collect();
        assert_eq!(lines, ["kept 0", "kept 1", "kept 2"]);
        assert!(rows[at].starts_section && rows[at + 3].starts_section);
        let more = app.window().global::<Clips>().get_more_kept_at();
        assert_eq!(more, rows[at + 2].id);
        assert_eq!(app.selected_line(), "clip 0");
    }
}

#[test]
fn another_look_and_another_language_have_other_rows() {
    let app = App::open_with(&["one\n  two", "C:\\"]);
    click(&app, 1, false, false);
    assert_eq!(rows(&app)[1].line, "one two");
    let mut settings = Settings {
        look: Look::Menu,
        ..Settings::default()
    };
    app.view.change_settings(settings.clone());
    app.until("the second line", |app| rows(app)[1].second == "  two");
    assert_eq!(rows(&app)[1].line, "one");
    click(&app, 0, false, false);
    assert_eq!(
        (&*rows(&app)[1].line, &*rows(&app)[1].second),
        ("one two", "")
    );

    settings.language = "de".into();
    app.view.change_settings(settings);
    app.until("German places", |app| {
        places(app)
            .get(1)
            .is_some_and(|(label, _)| label == "Behalten")
    });
    let primary = app.window().global::<Clips>().get_primary();
    assert_eq!(primary.action, "Einfügen");
}

#[test]
fn a_picture_comes_after_its_row() {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 64, 40);
    encoder.set_color(png::ColorType::Grayscale);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[9; 64 * 40]).unwrap();
    writer.finish().unwrap();
    let mut store = Store::in_memory().unwrap();
    let mut clip = capture("");
    clip.formats = vec![hoardling_core::Format {
        name: "image/png".into(),
        data: png,
    }];
    store.add(&clip).unwrap();
    let app = App::with(store, Settings::default());
    app.view.open();
    app.until("the row", |app| app.lines() == ["64 × 40"]);
    let row = rows(&app).remove(0);
    assert_eq!(row.kind, PreviewKind::Image);
    // It keeps its room, so that nothing jumps.
    let sides = |image: slint::Image| (image.size().width, image.size().height);
    let shape = |(width, height): (u32, u32)| f64::from(width) / f64::from(height);
    assert_eq!(shape(sides(row.thumbnail)), 1.6);
    app.until("the picture", |app| {
        sides(rows(app).remove(0).thumbnail) == (64, 40)
    });
}
