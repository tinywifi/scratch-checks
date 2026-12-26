//! Hands the key of an encrypted history to the login, so that no password is asked for.
//! Windows gives it to every program that runs under the same login. A Mac asks first.
use std::io;
use zeroize::Zeroizing;

#[cfg(target_os = "macos")]
use crate::macos::guard as system;
#[cfg(windows)]
use crate::windows::guard as system;

/// Returns what `unguard` needs to give the key back, which is not a secret. `name` has to be
/// different for every history, because on a Mac a second key replaces the first.
pub fn guard(key: &[u8], name: &str) -> io::Result<Vec<u8>> {
    system::guard(key, name)
}

/// Fails for another login or another computer, and when the user says no.
pub fn unguard(blob: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    system::unguard(blob)
}

/// Deletes what the login keeps. On Windows that is nothing, because the key is in the blob.
pub fn forget(blob: &[u8]) -> io::Result<()> {
    system::forget(blob)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guarded_key_comes_back() {
        let name = format!("test {}", std::process::id());
        let key: Vec<u8> = (0..32).collect();
        guard(&[9; 32], &name).unwrap();
        let blob = guard(&key, &name).unwrap();
        assert!(!blob.windows(32).any(|w| w == key));
        assert!(*unguard(&blob).unwrap() == key);

        let mut damaged = blob.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(unguard(&damaged).is_err());
        assert!(unguard(&[]).is_err());

        forget(&blob).unwrap();
        forget(&blob).unwrap();
        assert_eq!(unguard(&blob).is_err(), cfg!(target_os = "macos"));
    }
}
