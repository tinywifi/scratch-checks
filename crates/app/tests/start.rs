//! The program itself on a data folder that other accounts can open, without a window.
#![cfg(unix)]

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

/// Everybody can read this folder, and it has this file in it.
fn open_folder(file: &str) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join(file), "").unwrap();
    fs::set_permissions(dir.path(), Permissions::from_mode(0o755)).unwrap();
    dir
}

fn mode(dir: &Path) -> u32 {
    dir.metadata().unwrap().permissions().mode() & 0o777
}

fn hoardling(data: &Path, args: &[&str]) -> (Output, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_hoardling"))
        .args(args)
        .env("HOARDLING_DATA", data)
        // Without a screen a start that fails ends by itself.
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .output()
        .unwrap();
    let said = String::from_utf8(output.stderr.clone()).unwrap();
    (output, said)
}

#[test]
fn a_folder_with_other_files_is_left_alone() {
    let dir = open_folder("holiday.jpg");
    let (output, said) = hoardling(dir.path(), &["hide"]);
    assert_eq!((output.status.code(), said.as_str()), (Some(0), ""));

    // Setup sends this one, and it has to work with any folder.
    let (output, said) = hoardling(dir.path(), &["quit"]);
    assert_eq!((output.status.code(), said.as_str()), (Some(0), ""));
    assert_eq!(mode(dir.path()), 0o755);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

// This one and the next would open a window on a Mac.
#[cfg(target_os = "linux")]
#[test]
fn only_a_start_closes_an_open_folder_and_tells_it_once() {
    let dir = open_folder("hoardling.db");
    for command in ["hide", "quit"] {
        let (output, said) = hoardling(dir.path(), &[command]);
        assert_eq!(output.status.code(), Some(0), "{command}");
        assert!(!said.contains("other accounts"), "{said}");
        assert_eq!(mode(dir.path()), 0o755);
    }
    let (_, said) = hoardling(dir.path(), &["--hidden"]);
    assert!(said.contains("open to other accounts"), "{said}");
    assert_eq!(mode(dir.path()), 0o700);
    let (_, said) = hoardling(dir.path(), &["--hidden"]);
    assert!(!said.contains("other accounts"), "{said}");
}

#[cfg(target_os = "linux")]
#[test]
fn a_restarted_copy_uses_the_folder_it_was_given() {
    let dir = open_folder("holiday.jpg");
    let ours = dir.path().join("ours");
    let given = dir.path().to_str().unwrap();
    let (output, said) = hoardling(&ours, &["--elevated", given, "1"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(said.contains("holds other files"), "{said}");
    assert!(!ours.exists());
}
