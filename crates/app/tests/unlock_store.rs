//! What the table for connecting the screen says, done with the store and real files.

// Off until `work/encrypted-store` is merged, because without it this does not compile. It also needs
// the three arms and two methods for `unlock_view.rs` in section 4 of the report. Then this line goes.
#![cfg(false)]

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use hoardling::unlock_view::{
    Check, Failed, Left, Old, OpenedBy, Shut, State, WasEncrypted, after_opening, check, home,
    key_file, may_open,
};
use hoardling_core::lock::{self, DbKey, LockError};
use hoardling_core::{Capture, Error, Format, Opened, Origin, Store};

const PASSWORD: &str = "correct horse battery";

struct App {
    folder: tempfile::TempDir,
    was_encrypted: WasEncrypted,
    store: Option<Store>,
    is_open: bool,
}

impl App {
    /// The history has one clip and is not open.
    fn new(encrypted: bool) -> Self {
        let mut app = Self {
            folder: tempfile::tempdir().unwrap(),
            was_encrypted: WasEncrypted::default(),
            store: None,
            is_open: false,
        };
        app.opened(Store::open(&app.path()));
        app.add("the first");
        if encrypted {
            assert_eq!(app.switched(true), Some(State::Encrypted));
        }
        app.store = None;
        app
    }

    fn path(&self) -> PathBuf {
        self.folder.path().join("history.db")
    }

    fn away(&self) -> PathBuf {
        self.folder.path().join("away")
    }

    fn store(&mut self) -> &mut Store {
        self.store.as_mut().expect("not open")
    }

    fn add(&mut self, words: &str) {
        let capture = Capture {
            formats: vec![Format {
                name: "text/plain".into(),
                data: words.as_bytes().to_vec(),
            }],
            source_app: None,
            at: 1,
            origin: Origin::default(),
        };
        self.store().add(&capture).unwrap();
    }

    fn clips(&mut self) -> usize {
        self.store().recent(10, None).unwrap().len()
    }

    fn look(&mut self) -> Option<State> {
        assert!(self.store.is_none());
        self.was_encrypted.look(&self.path()).0
    }

    /// The program quits and starts.
    fn restart(&mut self) -> Option<State> {
        self.store = None;
        self.was_encrypted = WasEncrypted::default();
        self.look()
    }

    fn opened(&mut self, result: Result<Opened, Error>) -> Option<State> {
        match result {
            Ok(opened) => {
                self.store = Some(opened.store);
                self.is_open = true;
            }
            Err(e) => return Some(after_opening(e)),
        }
        None
    }

    /// The rows `unlock` and "an answer of the system". `None`: it is open.
    fn unlock(
        &mut self,
        shown: State,
        by: OpenedBy,
        key: impl FnOnce(&Path) -> DbKey,
    ) -> Option<State> {
        let found = self.look().expect("not encrypted");
        if !may_open(shown, found, by) {
            return Some(found);
        }
        let path = self.path();
        self.opened(Store::open_with(&path, &key(&path)))
    }

    fn password(&mut self, shown: State) -> Option<State> {
        self.unlock(shown, OpenedBy::Password, |path| {
            lock::unlock(path, PASSWORD).unwrap()
        })
    }

    /// What the store would take along if it were dropped now.
    fn left(&self) -> Left {
        let key = self.store.as_ref().and_then(Store::key);
        Left::of(&self.path(), key, self.is_open)
    }

    /// The row `start-new` from the question. `key` is the one of `Shut(KeyDoesNotFit)`.
    fn start_new(&mut self, old: Old, key: Option<&DbKey>) -> Option<State> {
        let path = self.path();
        let left = self.left();
        let own = self.store.as_ref().and_then(Store::key);
        if let (true, Some(own)) = (left.last_key, own) {
            assert!(left.is_open, "the page of `Failed` stays");
            return Some(home(&path, own));
        }
        let own = own.map(|own| lock::unlock_with_login(&path, own.bytes()).unwrap());
        self.store = None;
        if let (Old::SameKey, Some(key)) = (old, key) {
            return self.opened(Store::start_anew(&path, key));
        }
        if lock::clean_up(&path).is_err() || self.was_encrypted.set_aside(&path).is_err() {
            let old = match own {
                Some(own) => Store::open_with(&path, &own),
                None => Store::open(&path),
            };
            let open = self.opened(old).is_none();
            return Some(State::AsideFailed { open });
        }
        self.opened(Store::open(&path))
    }

    /// The row `use-copy`.
    fn use_copy(&mut self) -> Option<State> {
        let path = self.path();
        match self.was_encrypted.use_copy(&path) {
            Ok(()) => self.opened(Store::open(&path)),
            Err(e) => Shut::after_copy(&e).map(State::Shut),
        }
    }

    /// "Turn encryption off" writes the whole copy, and then something is in its way.
    fn stop_at_the_last_step(&mut self) {
        let in_the_way = self.folder.path().join("history.db.old");
        fs::create_dir_all(in_the_way.join("x")).unwrap();
        let state = self.switched(false);
        assert!(matches!(state, Some(State::Failed(..))), "{state:?}");
        fs::remove_dir_all(in_the_way).unwrap();
        // The history opens again, and the person goes on. The page says that the copy lacks this.
        self.add("copied after the try");
        assert_eq!(self.clips(), 2);
    }

    /// The end of `encrypt` and `decrypt`.
    fn switched(&mut self, encrypts: bool) -> Option<State> {
        let path = self.path();
        let store = self.store();
        let changed = if encrypts {
            store.encrypt(PASSWORD)
        } else {
            store.decrypt()
        };
        let is_open = changed.closed.is_none();
        let left = Left::of(&path, store.key(), is_open);
        self.is_open = is_open;
        self.was_encrypted
            .after_switch(encrypts, changed.refused.as_ref(), left, false)
    }

    /// As if another program changed the encryption.
    fn hold(&self) -> impl Sized + use<> {
        let file = File::create(self.folder.path().join("history.db.lock")).unwrap();
        lock::hold_lock(file).unwrap()
    }

    fn files(&self) -> Vec<String> {
        let entries = fs::read_dir(self.folder.path()).unwrap();
        let name = |entry: std::io::Result<fs::DirEntry>| entry.unwrap().file_name();
        let mut names: Vec<_> = entries
            .map(|entry| name(entry).into_string().unwrap())
            .filter(|name| !name.ends_with(".lock"))
            .collect();
        names.sort();
        names
    }
}

const OPEN: Left = Left {
    is_open: true,
    last_key: false,
    is_away: false,
};

#[test]
fn a_new_history_begins_only_after_the_page_said_so_and_with_the_password() {
    let mut app = App::new(true);
    assert_eq!(app.look(), Some(State::Locked));
    let key = lock::unlock(&app.path(), PASSWORD).unwrap();
    let same = |path: &Path| lock::unlock_with_login(path, key.bytes()).unwrap();

    // It went away while the page asked for the password.
    fs::rename(app.path(), app.away()).unwrap();
    assert_eq!(app.password(State::Locked), Some(State::Gone));
    for shown in [State::Locked, State::Gone] {
        for by in [OpenedBy::Reader, OpenedBy::Login] {
            assert_eq!(app.unlock(shown, by, same), Some(State::Gone));
        }
    }
    assert_eq!(app.files(), ["away", "history.db.key"]);

    // It came back while the page said that it is gone.
    fs::rename(app.away(), app.path()).unwrap();
    assert_eq!(app.unlock(State::Gone, OpenedBy::Reader, same), None);
    assert_eq!(app.clips(), 1);

    app.store = None;
    fs::remove_file(app.path()).unwrap();
    assert_eq!(app.password(State::Gone), None);
    assert_eq!(app.clips(), 0);
    assert!(app.store().key().unwrap().bytes() == key.bytes());
}

#[test]
fn a_history_that_is_all_gone_is_replaced_only_if_it_did_not_come_back() {
    let mut app = App::new(true);
    assert_eq!(app.look(), Some(State::Locked));
    let (path, away) = (app.path(), app.away());
    fs::rename(&path, &away).unwrap();
    let key = fs::read(key_file(&path)).unwrap();
    fs::remove_file(key_file(&path)).unwrap();
    assert_eq!(app.look(), Some(State::AllGone));

    fs::rename(&away, &path).unwrap();
    fs::write(key_file(&path), key).unwrap();
    assert_eq!(app.look(), Some(State::Locked));
    assert_eq!(app.password(State::AllGone), None);
    assert_eq!(app.clips(), 1);

    app.store = None;
    fs::remove_file(&path).unwrap();
    fs::remove_file(key_file(&path)).unwrap();
    assert_eq!(app.look(), Some(State::AllGone));
    assert_eq!(app.opened(Store::open(&path)), None);
    assert_eq!(app.clips(), 0);
    assert!(app.store().key().is_none());
}

#[test]
fn a_change_that_another_program_stops_can_be_tried_again() {
    let mut app = App::new(false);
    app.opened(Store::open(&app.path()));
    let held = app.hold();
    let closed = Left {
        is_open: false,
        ..OPEN
    };
    let in_use = |left| Some(State::Failed(Failed::InUse, left));
    assert_eq!(app.switched(true), in_use(closed));
    drop(held);
    app.store().open_again().unwrap();
    assert_eq!(app.clips(), 1);
    assert_eq!(app.switched(true), Some(State::Encrypted));

    // The key file goes, and nothing but the store has the key.
    fs::remove_file(key_file(&app.path())).unwrap();
    let last_key = Left {
        last_key: true,
        ..closed
    };
    let held = app.hold();
    assert_eq!(app.switched(false), in_use(last_key));
    let still = after_opening(app.store().open_again().unwrap_err());
    assert_eq!(still, State::Shut(Shut::InUse));
    drop(held);
    app.store().open_again().unwrap();
    assert_eq!(app.clips(), 1);
    let path = app.path();
    assert_eq!(home(&path, app.store().key().unwrap()), State::KeyLost);

    let done = State::Decrypted { has_backups: false };
    assert_eq!(app.switched(false), Some(done));
    assert_eq!(app.clips(), 1);
    app.store = None;
    assert_eq!(app.files(), ["history.db"]);
    // The person has chosen that, so nothing asks about it.
    assert_eq!(app.look(), None);
}

/// The other program for the test below.
#[cfg(unix)]
#[test]
fn what_the_other_program_does() {
    let Ok(folder) = std::env::var("HOARDLING_FOLDER") else {
        return;
    };
    let path = Path::new(&folder).join("history.db");
    let key = lock::unlock(&path, PASSWORD).unwrap();
    let mut store = Store::open_with(&path, &key).unwrap().store;
    fs::remove_file(key_file(&path)).unwrap();
    let changed = store.decrypt();
    let left = Left::of(&path, store.key(), changed.closed.is_none());
    let state = WasEncrypted::default()
        .after_switch(false, changed.refused.as_ref(), left, false)
        .unwrap();
    println!("said {state:?} {:?}", home(&path, store.key().unwrap()));
}

#[cfg(unix)]
#[test]
fn a_full_drive_keeps_the_history_open_that_lost_its_key_file() {
    let mut app = App::new(true);
    app.password(State::Locked);
    app.add(&"many words ".repeat(20_000));
    app.store = None;
    let key = fs::read(key_file(&app.path())).unwrap();
    let run = std::process::Command::new("sh")
        .args(["-c", "trap '' XFSZ; ulimit -f 128; exec \"$0\" \"$@\""])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "what_the_other_program_does", "--nocapture"])
        .env("HOARDLING_FOLDER", app.folder.path())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&run.stdout);
    let wanted =
        "said Failed(NoRoom, Left { is_open: true, last_key: true, is_away: false }) KeyLost";
    assert!(said.contains(wanted), "{said}");
    // Nothing readable is left beside it. The encrypted log can stay, as on macOS, because with the
    // limit it does not go back into the history at the end.
    let mut files = app.files();
    files.retain(|name| !matches!(name.as_str(), "history.db-shm" | "history.db-wal"));
    assert_eq!(files, ["history.db"]);
    fs::write(key_file(&app.path()), key).unwrap();
    assert_eq!(app.password(State::Locked), None);
    assert_eq!(app.clips(), 2);
}

#[test]
fn a_readable_history_that_was_encrypted_opens_only_after_the_choice() {
    let mut app = App::new(true);
    assert_eq!(app.look(), Some(State::Locked));
    let path = app.path();
    let other = App::new(false);
    fs::copy(other.path(), &path).unwrap();
    assert_eq!(app.look(), Some(State::Readable));
    assert_eq!(app.opened(Store::open(&path)), Some(State::Readable));

    // "Encrypt it" from there: no store is open.
    let key = lock::encrypt(&path, PASSWORD).unwrap();
    assert_eq!(app.opened(Store::open_with(&path, &key)), None);
    assert_eq!((app.clips(), app.look_again()), (1, Some(State::Locked)));

    // "Leave it readable".
    fs::copy(other.path(), &path).unwrap();
    let held = app.hold();
    let refused = app.was_encrypted.go_on(&path);
    assert!(matches!(refused, Err(LockError::InUse)));
    assert_eq!(app.look(), Some(State::Shut(Shut::InUse)));
    drop(held);
    assert_eq!(app.look(), Some(State::Readable));
    app.was_encrypted.go_on(&path).unwrap();
    // Also if the app looks before it opens.
    assert_eq!(app.look(), None);
    assert_eq!(app.opened(Store::open(&path)), None);
    assert_eq!((app.clips(), app.look_again()), (1, None));
}

impl App {
    fn look_again(&mut self) -> Option<State> {
        self.store = None;
        self.look()
    }
}

#[test]
fn a_history_too_damaged_to_be_decrypted_is_set_aside_with_its_key() {
    let mut app = App::new(true);
    app.password(State::Locked);
    for i in 0..200 {
        app.add(&format!("{i} {}", "words ".repeat(300)));
    }
    app.store = None;
    let path = app.path();
    let mut bytes = fs::read(&path).unwrap();
    let end = bytes.len();
    bytes[end - 8192..].fill(0xff);
    fs::write(&path, bytes).unwrap();
    assert_eq!(app.password(State::Locked), None);
    let failed = app.switched(false).unwrap();
    assert_eq!(failed, State::Failed(Failed::Damaged(Old::Unknown), OPEN));
    assert_eq!(failed.question(), State::Aside(Old::Unknown));

    assert_eq!(app.start_new(Old::Unknown, None), None);
    assert_eq!(app.clips(), 0);
    let kept: Vec<_> = app
        .files()
        .into_iter()
        .filter(|name| name.contains("kept"))
        .collect();
    assert_eq!(kept.len(), 2, "{kept:?}");
}

#[test]
fn a_key_that_does_not_fit_starts_a_new_history_with_the_same_key() {
    let mut app = App::new(true);
    let path = app.path();
    // The beginning is lost, which looks like another key.
    let mut bytes = fs::read(&path).unwrap();
    bytes[..4096].fill(0xff);
    fs::write(&path, bytes).unwrap();
    let does_not_fit = State::Shut(Shut::KeyDoesNotFit);
    assert_eq!(app.password(State::Locked), Some(does_not_fit));
    assert_eq!(does_not_fit.question(), State::Aside(Old::SameKey));
    let key = lock::unlock(&path, PASSWORD).unwrap();
    assert_eq!(app.start_new(Old::SameKey, Some(&key)), None);
    assert_eq!(app.clips(), 0);
    assert!(app.store().key().unwrap().bytes() == key.bytes());
}

#[test]
fn the_store_and_the_page_agree_on_what_is_there() {
    let app = App::new(true);
    let path = app.path();
    let open = || after_opening(Store::open(&path).err().expect("it opened"));
    assert_eq!(open(), State::Locked);
    let key = lock::unlock(&path, PASSWORD).unwrap();
    // The line that recognises the key is damaged, and the password is right.
    let whole = fs::read_to_string(key_file(&path)).unwrap();
    let start = whole.find("\ncheck ").expect("no such line") + 7;
    let digit = if whole.as_bytes()[start] == b'0' {
        "1"
    } else {
        "0"
    };
    let mut damaged = whole.clone();
    damaged.replace_range(start..=start, digit);
    fs::write(key_file(&path), damaged).unwrap();
    let state = after_opening(Store::open_with(&path, &key).err().expect("it opened"));
    assert_eq!(state, State::Shut(Shut::KeyDamaged));
    fs::write(key_file(&path), &whole).unwrap();

    fs::remove_file(&path).unwrap();
    assert_eq!(open(), State::Gone);
    fs::copy(App::new(false).path(), &path).unwrap();
    assert_eq!(open(), State::Readable);
}

#[test]
fn a_key_file_from_elsewhere_stops_a_change_and_not_the_way_out() {
    let mut app = App::new(true);
    app.password(State::Locked);
    let path = app.path();
    fs::copy(key_file(&App::new(true).path()), key_file(&path)).unwrap();
    // The password of the other one is the same.
    let checked = check(&path, app.store().key().unwrap(), PASSWORD);
    assert_eq!(checked, Check::Stopped(State::KeyLost));
    let done = State::Decrypted { has_backups: false };
    assert_eq!(app.switched(false), Some(done));
    assert_eq!(app.clips(), 1);
}

/// The key file is damaged or goes while the page or the question is there, and the store has the only
/// key.
#[test]
fn no_new_history_begins_while_only_the_store_has_the_key() {
    let mut app = App::new(true);
    app.password(State::Locked);
    let key_file = key_file(&app.path());
    let whole = fs::read_to_string(&key_file).unwrap();
    fs::write(&key_file, whole.replace("\npassword ", "\npassword x")).unwrap();
    assert!(lock::unlock(&app.path(), PASSWORD).is_err());
    // It says that the password has to be set again.
    assert_eq!(app.start_new(Old::Unknown, None), Some(State::Home));
    assert_eq!(app.clips(), 1);
    fs::remove_file(key_file).unwrap();
    assert_eq!(app.start_new(Old::Unknown, None), Some(State::KeyLost));
    assert_eq!(app.clips(), 1);
    app.store = None;
    assert_eq!(app.files(), ["history.db"]);
}

/// The row "`Failed`, closed, `last_key` false": the page said so when it came.
#[test]
fn a_closed_store_is_asked_about_its_key_again_before_it_is_dropped() {
    let mut app = App::new(true);
    app.password(State::Locked);
    let held = app.hold();
    let closed = Left {
        is_open: false,
        ..OPEN
    };
    let failed = Some(State::Failed(Failed::InUse, closed));
    assert_eq!(app.switched(false), failed);
    fs::remove_file(key_file(&app.path())).unwrap();
    assert!(app.store().open_again().is_err());
    assert!(app.left().last_key);
    drop(held);
    app.store().open_again().unwrap();
    assert_eq!(app.clips(), 1);
}

#[test]
fn a_new_history_that_cannot_begin_leaves_the_old_one() {
    let mut app = App::new(true);
    app.password(State::Locked);
    let held = app.hold();
    let failed = State::AsideFailed { open: false };
    assert_eq!(app.start_new(Old::Unknown, None), Some(failed));
    drop(held);
    assert_eq!(app.files(), ["history.db", "history.db.key"]);
    assert_eq!(app.look(), Some(State::Locked));
    assert_eq!(app.password(State::Locked), None);
    assert_eq!(app.clips(), 1);
}

#[test]
fn a_stopped_change_leaves_a_copy_that_a_person_can_go_on_with() {
    let mut app = App::new(true);
    app.password(State::Locked);
    let path = app.path();
    fs::remove_file(key_file(&path)).unwrap();
    app.stop_at_the_last_step();
    let missing = Some(State::Shut(Shut::KeyMissing));
    assert_eq!(app.restart(), missing);
    let copy = lock::plain_copy(&path);
    assert!(copy.is_some() && lock::complete_copy(&path) == copy);

    let held = app.hold();
    assert_eq!(app.use_copy(), Some(State::Shut(Shut::InUse)));
    drop(held);
    assert_eq!(app.use_copy(), None);
    assert_eq!(app.clips(), 1);
    assert!(app.store().key().is_none());
    app.store = None;
    assert_eq!(app.look(), None);
    assert_eq!(app.restart(), None);
    // The encrypted one is still there, and a copy that is none is not taken.
    assert_eq!(app.files().len(), 2, "{:?}", app.files());

    let mut app = App::new(true);
    fs::remove_file(key_file(&app.path())).unwrap();
    assert_eq!(app.restart(), missing);
    assert_eq!(app.use_copy(), None);
    assert!(app.store.is_none(), "the page stays");
    assert_eq!(app.look(), missing);
}

/// As after a power cut while the encryption was being turned off. It can have readable clips, so the
/// notice names it, but nobody can go on with it and it does not go along.
#[test]
fn an_unfinished_copy_is_named_but_neither_offered_nor_promised() {
    let mut app = App::new(true);
    let path = app.path();
    let unfinished = app.folder.path().join("history.db.new");
    let mut bytes = b"SQLite format 3\0".to_vec();
    bytes.resize(4096, 0);
    fs::write(&unfinished, bytes).unwrap();
    fs::remove_file(key_file(&path)).unwrap();
    assert_eq!(app.restart(), Some(State::Shut(Shut::KeyMissing)));
    assert_eq!(lock::plain_copy(&path), Some(unfinished));
    assert_eq!(lock::complete_copy(&path), None);
    assert_eq!(app.start_new(Old::Unknown, None), None);
    let files = app.files();
    let has_copy = files.iter().any(|name| name.ends_with(".readable"));
    assert!(!has_copy, "{files:?}");
}

/// "What is there now is not deleted", also the last copy that opens.
#[test]
fn a_new_history_leaves_the_readable_copy_under_the_name_that_the_question_says() {
    let mut app = App::new(true);
    app.password(State::Locked);
    let path = app.path();
    fs::remove_file(key_file(&path)).unwrap();
    app.stop_at_the_last_step();
    assert_eq!(app.restart(), Some(State::Shut(Shut::KeyMissing)));
    assert_eq!(app.start_new(Old::Unknown, None), None);
    assert_eq!(app.clips(), 0);
    assert_eq!(app.restart(), None);
    let files = app.files();
    let copy = files.iter().find(|name| name.ends_with(".readable"));
    let copy = copy.expect("no copy");
    let kept = copy.trim_end_matches(".readable");
    assert!(files.iter().any(|name| name == kept), "{files:?}");
    let mut copied = App::new(false);
    fs::copy(app.folder.path().join(copy), copied.path()).unwrap();
    assert_eq!(copied.opened(Store::open(&copied.path())), None);
    assert_eq!(copied.clips(), 1);
}

/// Turned on in this run, and then both files go.
#[test]
fn an_encryption_from_this_run_is_remembered_and_a_history_set_aside_is_not_missed() {
    let mut app = App::new(true);
    let (path, away) = (app.path(), app.away());
    let key = fs::read(key_file(&path)).unwrap();
    fs::rename(&path, &away).unwrap();
    fs::remove_file(key_file(&path)).unwrap();
    assert_eq!(app.look(), Some(State::AllGone));
    fs::rename(&away, &path).unwrap();
    fs::write(key_file(&path), key).unwrap();
    assert_eq!(app.look(), Some(State::Locked));
    app.was_encrypted.set_aside(&path).unwrap();
    // The new one could not be made at once.
    assert_eq!(app.look(), None);
}
