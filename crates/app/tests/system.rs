//! What has to do with the program as a whole: administrator rights, the tray icon and newer
//! versions.

mod desk;

use desk::*;
use hoardling::settings::Settings;
use hoardling::startup::{Checked, Prompt, Rights, WATCH_NEW};
use hoardling::update::{Fetch, UpdateError};
use hoardling_core::Store;
use hoardling_sys::fake::Fake;
use i_slint_backend_testing::mock_elapsed_time;
use minisign::KeyPair;
use sha2::{Digest, Sha256};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The runners of GitHub have these rights already, so nobody asks for them there.
fn has_rights() -> bool {
    #[cfg(windows)]
    return hoardling_sys::windows::elevate::is_elevated();
    #[cfg(not(windows))]
    false
}

/// Open, on an account whose person gives this answer.
fn app_that_asks(accept: bool) -> App {
    let app = App::new();
    app.fake.offer_rights(accept);
    app.view.on_event(HOTKEY);
    app
}

fn turn_on(app: &App) {
    let settings = Settings {
        elevated_mode: true,
        ..app.view.settings()
    };
    assert!(app.view.change_settings(settings));
}

fn is_on(app: &App) -> bool {
    let saved = Settings::load(app.dir.path()).settings.elevated_mode;
    assert_eq!(app.view.settings().elevated_mode, saved);
    saved
}

fn asked(app: &App) -> bool {
    app.fake.calls().contains(&"start_elevated")
}

#[test]
fn a_no_turns_the_administrator_mode_off_again() {
    if has_rights() {
        return;
    }
    let app = app_that_asks(false);
    turn_on(&app);
    app.until("the answer", |app| !is_on(app));
    assert!(asked(&app));
    let notice = app.window().get_notice();
    assert!(notice.contains("without administrator rights"), "{notice}");
    mock_elapsed_time(WATCH_NEW);
    app.wait();
    assert!(app.view.is_open());
}

#[test]
fn an_account_that_cannot_have_the_rights_is_told_so() {
    if has_rights() {
        return;
    }
    let app = App::new();
    app.view.on_event(HOTKEY);
    turn_on(&app);
    app.until("the answer", |app| !is_on(app));
    assert!(!asked(&app));
    let notice = app.window().get_notice();
    assert!(notice.contains("administrator account"), "{notice}");
}

#[test]
fn the_old_copy_ends_only_after_it_has_watched_the_new_one() {
    if has_rights() {
        return;
    }
    let app = app_that_asks(true);
    turn_on(&app);
    app.until("the question", asked);
    mock_elapsed_time(WATCH_NEW - Duration::from_millis(500));
    app.wait();
    assert!(app.view.is_open() && is_on(&app));
    assert_eq!(app.view.rights(), Rights::default());

    mock_elapsed_time(Duration::from_millis(500));
    app.until("the end", |app| !app.view.is_open());
    assert_eq!(app.view.rights().prompt, Some(Prompt::Running));
    // The new copy finds it in the file.
    assert!(is_on(&app));
}

#[test]
fn the_old_copy_goes_on_when_the_new_one_has_ended() {
    if has_rights() {
        return;
    }
    let app = app_that_asks(true);
    turn_on(&app);
    app.until("the question", asked);
    app.fake.end_new_copy();
    mock_elapsed_time(WATCH_NEW);
    app.until("the setting is off", |app| !is_on(app));
    let notice = app.window().get_notice();
    assert!(notice.contains("closed at once"), "{notice}");
    app.copy("still recorded");
    app.until("the copy", |app| app.lines() == ["still recorded"]);
}

#[test]
fn the_rights_stay_until_the_end() {
    if !has_rights() {
        return;
    }
    let app = App::new();
    app.view.on_event(HOTKEY);
    turn_on(&app);
    let settings = Settings {
        elevated_mode: false,
        ..app.view.settings()
    };
    app.view.change_settings(settings);
    app.until("the sentence", |app| {
        app.window().get_notice().contains("until you quit it")
    });
    assert!(app.view.is_open());
}

#[test]
fn a_mode_that_could_not_be_saved_starts_no_other_copy() {
    let app = app_that_asks(true);
    fs::create_dir(app.dir.path().join("settings.toml")).unwrap();
    let settings = Settings {
        elevated_mode: true,
        ..app.view.settings()
    };
    assert!(!app.view.change_settings(settings));
    app.wait();
    assert!(!asked(&app));
}

#[test]
fn a_change_of_something_else_asks_for_no_rights() {
    let settings = Settings {
        elevated_mode: true,
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.fake.offer_rights(true);
    let settings = Settings {
        sound_on_copy: !app.view.settings().sound_on_copy,
        ..app.view.settings()
    };
    assert!(app.view.change_settings(settings));
    app.wait();
    assert!(!asked(&app));
}

#[test]
fn a_hidden_icon_is_hidden_from_the_start_and_comes_back() {
    let settings = Settings {
        tray_icon: false,
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings.clone());
    assert_eq!(app.fake.calls(), ["hide icon", "set_hotkey"]);

    let shown = Settings {
        tray_icon: true,
        ..settings.clone()
    };
    app.view.change_settings(shown);
    assert_eq!(app.fake.calls().last(), Some(&"show icon"));

    app.view.on_event(HOTKEY);
    app.fake.refuse("hide icon");
    app.view.change_settings(settings);
    let notice = app.window().get_notice();
    assert_eq!(
        notice,
        "The tray icon could not be hidden: refused for a test."
    );
}

#[test]
fn without_the_icon_the_window_says_that_nothing_is_recorded() {
    let settings = Settings {
        tray_icon: false,
        ..Settings::default()
    };
    let app = App::on(Fake::default(), Store::in_memory().unwrap(), settings);
    app.view.pause(true);
    app.view
        .start_hidden(|text| panic!("only the icon could say why: {text}"));
    assert!(app.view.is_open());
}

const SETUP: &[u8] = b"the new version";
const MINUTE: Duration = Duration::from_secs(60);

/// The releases page.
#[derive(Clone)]
struct Site {
    manifest: String,
    signature: String,
    setup: &'static [u8],
    asked: Arc<AtomicUsize>,
    /// It does not answer while somebody holds this.
    slow: Arc<Mutex<()>>,
}

impl Site {
    /// With the key of the build that asks it.
    fn new(version: &str) -> (Site, &'static str) {
        let hash = Sha256::digest(SETUP);
        let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
        let size = SETUP.len();
        let mut manifest = format!("version = \"{version}\"\ndate = 2026-05-01\n");
        for platform in ["windows-x86_64", "windows-aarch64", "macos"] {
            manifest += &format!(
                "[{platform}]\nfile = \"new.exe\"\nsize = {size}\nsha256 = \"{hash}\"\nurl = \"https://example.com/new.exe\"\n"
            );
        }
        let pair = KeyPair::generate_unencrypted_keypair(minisign::KeyAlgorithm::Ed25519).unwrap();
        let signature = minisign::sign(None, &pair.sk, manifest.as_bytes(), None, None);
        let site = Site {
            manifest,
            signature: signature.unwrap().into_string(),
            setup: SETUP,
            asked: Arc::default(),
            slow: Arc::default(),
        };
        (site, pair.pk.to_base64().leak())
    }

    fn asked(&self) -> usize {
        self.asked.load(Ordering::SeqCst)
    }
}

impl Fetch for Site {
    fn get(&self, url: &str, _: usize) -> Result<Vec<u8>, UpdateError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let _slow = self.slow.lock().unwrap();
        Ok(if url.ends_with(".minisig") {
            self.signature.clone().into()
        } else if url.ends_with(".exe") {
            self.setup.into()
        } else {
            self.manifest.clone().into()
        })
    }
}

/// Open, with the look for newer versions switched on.
fn app_that_looks(site: &Site, key: &'static str) -> App {
    let settings = Settings {
        update_check: true,
        ..Settings::default()
    };
    let app = App::with(Store::in_memory().unwrap(), settings);
    app.view.on_event(HOTKEY);
    app.view.watch_for_updates(site.clone(), key);
    app
}

#[test]
fn a_newer_version_is_told_once() {
    let (site, key) = Site::new("99.0.0");
    let app = app_that_looks(&site, key);
    app.wait();
    assert_eq!(site.asked(), 0);
    mock_elapsed_time(MINUTE);
    app.until("the answer", |app| app.view.newer().is_some());
    let notice = app.window().get_notice();
    assert_eq!(
        notice,
        "Hoardling 99.0.0 is out. You can download it on the screen “Status”."
    );
    assert!(matches!(app.view.checked(), Some(Checked::Newer(_))));
    assert_eq!(site.asked(), 2);

    // The next look is only due tomorrow.
    app.window().set_notice("".into());
    mock_elapsed_time(60 * MINUTE);
    app.wait();
    assert_eq!(site.asked(), 2);
    // As if that were now.
    fs::remove_file(app.dir.path().join("update-check")).unwrap();
    mock_elapsed_time(60 * MINUTE);
    app.until("the next look", |_| site.asked() == 4);
    app.wait();
    assert_eq!(app.window().get_notice(), "");
}

#[test]
fn nobody_is_asked_for_a_newer_version_unless_the_person_wants_it() {
    let (site, key) = Site::new("99.0.0");
    let app = App::new();
    app.view.watch_for_updates(site.clone(), key);
    mock_elapsed_time(MINUTE);
    app.wait();
    assert_eq!(site.asked(), 0);

    let settings = Settings {
        update_check: true,
        ..app.view.settings()
    };
    app.view.change_settings(settings);
    mock_elapsed_time(60 * MINUTE);
    app.until("the answer", |app| app.view.newer().is_some());
}

#[test]
fn a_server_that_does_not_answer_holds_nothing_up() {
    let (site, key) = Site::new("99.0.0");
    let app = app_that_looks(&site, key);
    let slow = site.slow.lock().unwrap();
    mock_elapsed_time(MINUTE);
    app.until("the question", |_| site.asked() == 1);
    app.copy("copied meanwhile");
    app.until("the copy", |app| app.lines() == ["copied meanwhile"]);
    // Nor is it asked twice.
    mock_elapsed_time(60 * MINUTE);
    app.wait();
    assert_eq!(site.asked(), 1);
    drop(slow);
    app.until("the answer", |app| app.view.newer().is_some());
}

#[test]
fn a_newer_version_is_downloaded_only_as_it_was_published() {
    let (site, key) = Site::new("99.0.0");
    let app = app_that_looks(&site, key);
    let downloads = tempfile::tempdir().unwrap();
    let save = |site: Site| app.view.save_update(site, downloads.path().into());
    assert!(!save(site.clone()));
    mock_elapsed_time(MINUTE);
    app.until("the answer", |app| app.view.newer().is_some());

    let forged = Site {
        setup: b"another program",
        ..site.clone()
    };
    assert!(save(forged));
    let says = |app: &App, words: &str| app.window().get_notice().contains(words);
    app.until("the refusal", |app| says(app, "could not be downloaded"));
    assert_eq!(fs::read_dir(downloads.path()).unwrap().count(), 0);

    assert!(save(site));
    app.until("the file", |app| says(app, "new.exe"));
    let saved = fs::read(downloads.path().join("new.exe")).unwrap();
    assert_eq!(saved, SETUP);
}
