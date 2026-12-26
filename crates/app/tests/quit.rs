//! `hoardling quit` against a Hoardling in a process of its own, which takes a moment to end.

use hoardling::cli;
use hoardling::instance::{Claim, claim};
use hoardling::startup::{first_or_sent, send};
use hoardling::view::{self, Gate};
use std::path::Path;
use std::process::{Child, Command, exit};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

const QUIT: cli::Command = cli::Command::Quit;
const FOLDER: &str = "HOARDLING_TEST_QUIT";
const TAKES: Duration = Duration::from_millis(700);

/// Not a test of its own: the other one starts it as the Hoardling that is running.
#[test]
fn old_one() {
    let Some(dir) = env::var_os(FOLDER) else {
        return;
    };
    let dir = Path::new(&dir);
    let (Claim::First(server), ..) = claim(dir).unwrap() else {
        panic!("somebody else was first");
    };
    let end = |_| {
        thread::spawn(|| {
            thread::sleep(TAKES);
            exit(0);
        });
    };
    let gate = Gate::default();
    server
        .listen(|| false, move |command| view::obey(command, &gate, end))
        .unwrap();
    fs::write(dir.join("ready"), "").unwrap();
    thread::sleep(Duration::from_secs(60));
}

fn start_old_one(dir: &Path) -> Child {
    let _ = fs::remove_file(dir.join("ready"));
    let old = Command::new(env::current_exe().unwrap())
        .args(["--exact", "old_one"])
        .env(FOLDER, dir)
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !dir.join("ready").exists() {
        assert!(start.elapsed() < Duration::from_secs(20), "it never came");
        thread::sleep(Duration::from_millis(10));
    }
    old
}

#[test]
fn quit_ends_when_the_old_one_has_ended() {
    let dir = tempfile::tempdir().unwrap();
    let mut old = start_old_one(dir.path());
    assert_eq!(send(dir.path(), &QUIT), Ok(Vec::new()));
    assert!(matches!(claim(dir.path()), Ok((Claim::First(_), ..))));
    old.wait().unwrap();

    // A start that comes before the end takes the place itself.
    let mut old = start_old_one(dir.path());
    thread::scope(|scope| {
        scope.spawn(|| send(dir.path(), &QUIT));
        thread::sleep(TAKES / 2);
        let start = cli::Command::Start { hidden: false };
        assert!(first_or_sent(dir.path(), &start).0.is_ok());
    });
    old.wait().unwrap();
}

#[test]
fn without_anybody_who_runs_no_folder_is_made() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    for command in [QUIT, cli::Command::Hide] {
        assert_eq!(send(&data, &command), Ok(Vec::new()));
    }
    assert!(send(&data, &cli::Command::List).is_err());
    assert!(!data.exists());
}
