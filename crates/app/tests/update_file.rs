//! A program of the person can put a link into the data folder, and
//! Hoardling, which may run as administrator, must not write over what the link leads to.
#![cfg(unix)]

use hoardling::startup::check_for_update;
use hoardling::update::{Fetch, UpdateError};
use std::fs;
use std::os::unix::fs::symlink;
use std::time::{Duration, UNIX_EPOCH};

struct Down;

impl Fetch for Down {
    fn get(&self, _: &str, _: usize) -> Result<Vec<u8>, UpdateError> {
        Err(UpdateError::Network("down".into()))
    }
}

#[test]
fn the_time_of_the_last_check_is_not_written_through_a_link() {
    let data = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let protected = elsewhere.path().join("protected");
    fs::write(&protected, "not for Hoardling").unwrap();
    symlink(&protected, data.path().join("update-check")).unwrap();

    let now = UNIX_EPOCH + Duration::from_secs(100 * 24 * 60 * 60);
    let _ = check_for_update(true, data.path(), now, &Down, "", "1.0.0");
    assert_eq!(fs::read_to_string(&protected).unwrap(), "not for Hoardling");
}
