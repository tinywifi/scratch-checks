use hoardling::help::{ALL, Control, Cost, entry};
use hoardling::settings::{Every, Settings};
use std::collections::HashSet;
use toml_edit::Value;

#[test]
fn ids_are_unique_and_kebab_case() {
    let mut seen = HashSet::new();
    for e in ALL {
        let words = || e.id.split('-');
        let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
        assert!(words().all(|w| !w.is_empty()), "{}", e.id);
        assert!(words().all(|w| w.chars().all(plain)), "{}", e.id);
        assert!(seen.insert(e.id), "{} is there twice", e.id);
    }
    assert!(seen.contains("paste-plain"));
}

#[test]
fn descriptions_are_one_or_two_sentences() {
    assert!(!ALL.is_empty());
    for e in ALL {
        assert!(!e.label.is_empty() && !e.label.ends_with('.'), "{}", e.id);
        assert!(e.text.ends_with('.'), "{}", e.id);
        let sentences = e.text.matches(". ").count() + 1;
        assert!(sentences <= 2, "{} has {sentences} sentences", e.id);
        assert_eq!(e.text.trim(), e.text, "{}", e.id);
        assert!(!e.text.contains(['`', '\n']), "{} has markup", e.id);
    }
}

#[test]
fn entries_are_found_by_id() {
    assert_eq!(entry("paste").map(|e| e.label), Some("Paste"));
    assert_eq!(entry("Paste"), None);
    assert_eq!(entry(""), None);
}

#[test]
fn unmeasured_cost_is_said_plainly() {
    for id in ["sync", "scripts", "ocr", "max-clips"] {
        assert_eq!(entry(id).map(|e| e.cost), Some(Cost::NotMeasured), "{id}");
    }
    assert_eq!(entry("paste").map(|e| e.cost), Some(Cost::None));
}

// These are kept with each paired machine, not in the settings file.
const PER_MACHINE: [&str; 3] = ["peer-send", "peer-receive", "sync-every-copy"];

#[test]
fn every_control_has_a_setting() {
    let settings = Settings::default();
    for e in ALL {
        let stored = e.control != Control::None && !PER_MACHINE.contains(&e.id);
        assert_eq!(settings.get(e.id).is_some(), stored, "{}", e.id);
    }
}

#[test]
fn optional_features_start_off() {
    let settings = Settings::default();
    let off = [
        "sync",
        "ocr",
        "scripts",
        "outside-programs",
        "update-check",
        "encrypted-database",
        "record-origin",
        "notice-on-copy",
        "sound-on-copy",
        "command-line",
        "win-v",
        "elevated-mode",
        "autostart",
        "clean-links",
        "clean-empty-lines",
        "clean-line-ends",
        "clean-clipboard",
        "clear-on-quit",
        "hide-text",
        "kept-first",
        "plain-by-default",
        "stay-open",
    ];
    for id in off {
        let value = settings.get(id).and_then(|v| v.as_bool());
        assert_eq!(value, Some(false), "{id}");
    }
    assert_eq!(settings.scheduled_backup.every, Every::Off);
    assert_eq!(settings.clear_clipboard_after, None);
    assert!(settings.clean_replace.is_empty() && settings.programs.is_empty());
}

#[test]
fn controls_match_what_a_setting_accepts() {
    let mut settings = Settings::default();
    for e in ALL {
        let mut accepts = |v: Value| settings.set(e.id, v).is_ok();
        match e.control {
            Control::Choice(names) => {
                assert!(names.iter().all(|name| accepts((*name).into())), "{}", e.id);
                assert!(!accepts("something else".into()), "{}", e.id);
            }
            Control::Number {
                min,
                max,
                zero_means_none,
            } => {
                let (min, max) = (i64::from(min), i64::from(max));
                assert!(accepts(min.into()) && accepts(max.into()), "{}", e.id);
                assert!(!accepts((max + 1).into()), "{}", e.id);
                assert!(!accepts((-1).into()), "{}", e.id);
                assert_eq!(accepts(0.into()), zero_means_none || min == 0, "{}", e.id);
            }
            Control::Switch if !PER_MACHINE.contains(&e.id) => {
                assert!(accepts(true.into()) && !accepts("yes".into()), "{}", e.id);
            }
            _ => {}
        }
    }
}
