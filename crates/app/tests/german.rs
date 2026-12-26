//! A language and a colour file, chosen while the window is open.

mod desk;

use std::collections::BTreeSet;
use std::fs;
use std::time::Duration;

use desk::*;
use hoardling::Theme;
use hoardling::notice_queue::Cause;
use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use slint::{Color, ComponentHandle};

/// The words that the window's own files hand to `@tr`, as they stand between the quotes.
fn marked_words() -> BTreeSet<String> {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../ui/ui");
    let mut words = BTreeSet::new();
    for file in fs::read_dir(folder).unwrap() {
        let text = fs::read_to_string(file.unwrap().path()).unwrap();
        for after in text.split("@tr(").skip(1) {
            let after = after.trim_start().strip_prefix('"').expect("a text in @tr");
            let mut word = String::new();
            let mut letters = after.chars();
            while let Some(letter) = letters.next() {
                match letter {
                    '"' => break,
                    '\\' => word.extend(letters.next()),
                    letter => word.push(letter),
                }
            }
            words.insert(word);
        }
    }
    words
}

#[test]
fn every_marked_text_has_a_german_one() {
    let file = include_str!("../lang/de.toml");
    let german = file.parse::<toml_edit::DocumentMut>().unwrap();
    let english = german["english"].as_table_like().unwrap();
    let marked = marked_words();
    assert!(marked.len() > 40, "{}", marked.len());
    let missing: Vec<_> = marked
        .iter()
        .filter(|word| {
            let said = english.get(word).and_then(|item| item.as_str());
            !said.is_some_and(|said| said.matches("{}").count() == word.matches("{}").count())
        })
        .collect();
    assert!(missing.is_empty(), "no German for {missing:#?}");
}

fn speak(app: &App, code: &str) {
    let mut settings = app.view.settings();
    settings.language = code.into();
    assert!(app.view.change_settings(settings));
    settle();
}

fn shows(app: &App, label: &str) -> bool {
    ElementHandle::find_by_accessible_label(&app.window(), label)
        .next()
        .is_some()
}

#[test]
fn a_new_language_shows_at_once() {
    let app = App::open_with(&["one"]);
    speak(&app, "en");
    assert!(shows(&app, "Search clips"));

    speak(&app, "de");
    assert!(shows(&app, "Clips durchsuchen"));
    assert_eq!(
        app.fake.tray_words(),
        ["Öffnen", "Aufzeichnung anhalten", "Beenden"]
    );
    app.view
        .tell(Cause::NotPasted, "That clip is no longer there.");
    assert_eq!(app.window().get_notice(), "Dieser Clip ist nicht mehr da.");
    app.view.tell(
        Cause::NotPasted,
        "Not pasted: That clip is no longer there.",
    );
    assert_eq!(
        app.window().get_notice(),
        "Nicht eingefügt: Dieser Clip ist nicht mehr da."
    );

    speak(&app, "en");
    assert!(shows(&app, "Search clips"));
}

fn colours(app: &App) -> (Color, Color) {
    let window = app.window();
    let theme = window.global::<Theme>();
    (theme.get_text(), theme.get_surface())
}

/// Long enough for the next look at the file.
fn later() {
    mock_elapsed_time(Duration::from_millis(600));
    settle();
}

#[test]
fn the_colour_file_is_followed_and_a_bad_one_is_named() {
    let app = App::open_with(&["one"]);
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("colours.toml");
    let write = |ink: &str| {
        let text =
            format!("version = 1\nbased-on = \"light\"\ntext = \"{ink}\"\nsurface = \"#ffffff\"\n");
        fs::write(&path, text).unwrap();
    };
    let own = colours(&app);

    write("#000000");
    let mut settings = app.view.settings();
    settings.theme_file = Some(path.display().to_string());
    assert!(app.view.change_settings(settings));
    settle();
    let black = Color::from_rgb_u8(0, 0, 0);
    assert_eq!(colours(&app).0, black);

    // A pair that cannot be read is refused with its name, and the window has its own colours.
    write("#eeeeee ");
    later();
    assert_eq!(colours(&app), own);
    write("#eeeeee");
    later();
    let notice = app.window().get_notice();
    assert!(notice.contains("text on surface"), "{notice}");

    write("#000000");
    fs::write(&path, fs::read_to_string(&path).unwrap() + "\n").unwrap();
    later();
    assert_eq!(colours(&app).0, black);
    assert_eq!(app.window().get_notice(), "");

    // Neither a folder nor a file that is gone does harm.
    for named in [folder.path().to_path_buf(), folder.path().join("gone")] {
        let mut settings = app.view.settings();
        settings.theme_file = Some(named.display().to_string());
        assert!(app.view.change_settings(settings));
        settle();
        assert_eq!(colours(&app), own);
    }
}
