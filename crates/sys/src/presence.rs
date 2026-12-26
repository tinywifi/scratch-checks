//! Keeps the key of an encrypted history so that the system gives it back only after it saw the
//! person: with Touch ID on a Mac, with Windows Hello on Windows, which takes the PIN as well.
//!
//! A question can stay open for minutes and nothing here closes it, so none of this belongs on the
//! thread of the window or of the store, and quitting does not wait for it.
use std::fmt;
use std::num::NonZeroIsize;
use std::sync::{Mutex, TryLockError};
use zeroize::Zeroizing;

#[cfg(target_os = "macos")]
use crate::macos::presence as system;
#[cfg(windows)]
use crate::windows::presence as system;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    TouchId,
    WindowsHello,
}

/// The texts are for a log. They can be in the language of the system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresenceError {
    /// The person said no, or something else closed the question.
    Cancelled,
    /// It can work again later: the lid is closed, no finger is set up, there were too many wrong
    /// tries, another question is still open, or Windows Hello is in a state where it refuses every
    /// key although the PIN is right. That one went away by itself on the PC where it was seen.
    NotNow(String),
    /// This blob does not give the key back: the fingers changed, Windows Hello was set up anew,
    /// or it comes from another computer. A damaged one can end here or in `Other`. After an
    /// update a Mac can say this by mistake, so do not delete the blob because of it.
    Gone(String),
    Other(String),
}

impl fmt::Display for PresenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PresenceError::Cancelled => write!(f, "the question was closed"),
            PresenceError::NotNow(why) => write!(f, "not possible now: {why}"),
            PresenceError::Gone(why) => write!(f, "the stored key is of no use any more: {why}"),
            PresenceError::Other(why) => write!(f, "{why}"),
        }
    }
}

impl std::error::Error for PresenceError {}

/// What this computer can ask with. A Mac with a reader says so with a closed lid and without a
/// finger too, and then the rest answers `NotNow`. Windows says so only once Hello is set up.
/// Asks the person nothing, but the system can take a moment to answer.
pub fn available() -> Option<Kind> {
    system::available()
}

/// Whether Windows found no TPM. It then protects its key with nothing but the PIN, so whoever takes
/// the disk could guess that and open the history. `false` does not promise that the key is in the
/// TPM. A Mac that has Touch ID always has a Secure Enclave.
pub fn weak_on_this_pc() -> bool {
    system::weak_on_this_pc()
}

/// Returns what `unguard` needs to give the key back, which is not a secret. It is only certain to
/// work after `unguard` gave the key back once. `name` has to be different every time.
///
/// Windows asks the person to make its key and may ask again to use it. A Mac asks nothing here.
/// `window` is the HWND that the question belongs to. A Mac needs none. `reason` completes the
/// sentence "Hoardling is trying to …" on a Mac. Windows has no place for it.
pub fn guard(
    key: &[u8],
    name: &str,
    reason: &str,
    window: Option<NonZeroIsize>,
) -> Result<Vec<u8>, PresenceError> {
    one_at_a_time(|| system::guard(key, name, reason, window))
}

/// Asks the person. `reason` and `window` are those of `guard`.
pub fn unguard(
    blob: &[u8],
    reason: &str,
    window: Option<NonZeroIsize>,
) -> Result<Zeroizing<Vec<u8>>, PresenceError> {
    one_at_a_time(|| system::unguard(blob, reason, window))
}

/// Deletes what the system keeps, and asks the person nothing. On a Mac that is nothing, because
/// the key of the Secure Enclave is in the blob, wrapped so that only this Mac can use it.
pub fn forget(blob: &[u8]) -> Result<(), PresenceError> {
    system::forget(blob)
}

// Two questions on top of each other could not be told apart.
fn one_at_a_time<T>(ask: impl FnOnce() -> Result<T, PresenceError>) -> Result<T, PresenceError> {
    static ASKING: Mutex<()> = Mutex::new(());
    let _asking = match ASKING.try_lock() {
        Err(TryLockError::WouldBlock) => {
            return Err(PresenceError::NotNow(
                "another question is still open".into(),
            ));
        }
        asking => asking,
    };
    ask()
}

// The mark names the system and the form of the parts, and each part follows its length.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn join(mark: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let mut blob = mark.to_vec();
    for part in parts {
        blob.extend_from_slice(&(part.len() as u32).to_le_bytes());
        blob.extend_from_slice(part);
    }
    blob
}

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn split<'a, const N: usize>(
    mark: &[u8; 4],
    blob: &'a [u8],
) -> Result<[&'a [u8]; N], PresenceError> {
    let split = || {
        let mut rest = blob.strip_prefix(mark)?;
        let mut parts = [&rest[..0]; N];
        for part in &mut parts {
            let (len, after) = rest.split_first_chunk()?;
            let len = usize::try_from(u32::from_le_bytes(*len)).ok()?;
            (*part, rest) = after.split_at_checked(len)?;
        }
        rest.is_empty().then_some(parts)
    };
    split().ok_or_else(|| PresenceError::Gone("it is damaged or from another system".into()))
}

/// Only `secret` opens it again. The secret can be of any length, but has to be hard to guess.
#[cfg(any(windows, test))]
pub(crate) fn seal(secret: &[u8], key: &[u8]) -> Result<Vec<u8>, PresenceError> {
    use chacha20poly1305::{XNonce, aead::AeadInOut};
    let mut nonce = [0; 24];
    random(&mut nonce)?;
    // Encrypted where it stands, so no copy of the key is left.
    let mut sealed = [&nonce[..], key, &[0; 16]].concat();
    let (body, tag) = sealed[24..].split_at_mut(key.len());
    let made = cipher(secret).encrypt_inout_detached(&XNonce::from(nonce), &[], body.into());
    tag.copy_from_slice(&made.map_err(|_| PresenceError::Other("the key is too long".into()))?);
    Ok(sealed)
}

#[cfg(any(windows, test))]
pub(crate) fn open(secret: &[u8], sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    use chacha20poly1305::{XNonce, aead::AeadInOut};
    let (nonce, sealed) = sealed.split_first_chunk::<24>()?;
    let (body, tag) = sealed.split_last_chunk::<16>()?;
    let mut key = Zeroizing::new(body.to_vec());
    cipher(secret)
        .decrypt_inout_detached(
            &XNonce::from(*nonce),
            &[],
            key.as_mut_slice().into(),
            &(*tag).into(),
        )
        .ok()?;
    Some(key)
}

#[cfg(any(windows, test))]
fn cipher(secret: &[u8]) -> chacha20poly1305::XChaCha20Poly1305 {
    use chacha20poly1305::KeyInit;
    use zeroize::Zeroize;
    let mut hasher = blake3::Hasher::new_derive_key("Hoardling 2025 presence key");
    hasher.update(secret);
    let mut key = hasher.finalize();
    hasher.zeroize();
    let cipher = chacha20poly1305::XChaCha20Poly1305::new(key.as_bytes().into());
    key.zeroize();
    cipher
}

#[cfg(any(windows, test))]
pub(crate) fn random(bytes: &mut [u8]) -> Result<(), PresenceError> {
    getrandom::fill(bytes).map_err(|e| PresenceError::Other(e.to_string()))
}

#[cfg(not(any(windows, target_os = "macos")))]
mod system {
    use super::*;

    pub fn available() -> Option<Kind> {
        None
    }

    pub fn weak_on_this_pc() -> bool {
        false
    }

    pub fn guard(
        _key: &[u8],
        _name: &str,
        _reason: &str,
        _window: Option<NonZeroIsize>,
    ) -> Result<Vec<u8>, PresenceError> {
        Err(PresenceError::Other("not on this system".into()))
    }

    pub fn unguard(
        _blob: &[u8],
        _reason: &str,
        _window: Option<NonZeroIsize>,
    ) -> Result<Zeroizing<Vec<u8>>, PresenceError> {
        Err(PresenceError::Other("not on this system".into()))
    }

    pub fn forget(_blob: &[u8]) -> Result<(), PresenceError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];

    #[test]
    fn a_sealed_key_opens_with_the_same_secret_only() {
        let signature = [5; 256];
        let sealed = seal(&signature, &KEY).unwrap();
        assert!(!sealed.windows(32).any(|w| w == KEY));
        assert!(*open(&signature, &sealed).unwrap() == KEY);

        let mut other = signature;
        other[255] ^= 1;
        assert!(open(&other, &sealed).is_none());
        assert!(open(&signature[..255], &sealed).is_none());
        assert!(open(&[], &sealed).is_none());
    }

    #[test]
    fn sealing_twice_gives_two_blobs() {
        assert!(seal(b"secret", &KEY).unwrap() != seal(b"secret", &KEY).unwrap());
    }

    #[test]
    fn a_damaged_sealed_key_does_not_open() {
        let sealed = seal(b"secret", &KEY).unwrap();
        for at in 0..sealed.len() {
            let mut damaged = sealed.clone();
            damaged[at] ^= 1;
            assert!(open(b"secret", &damaged).is_none(), "byte {at}");
            assert!(open(b"secret", &sealed[..at]).is_none(), "{at} bytes");
        }
    }

    #[test]
    fn parts_come_back_as_they_were() {
        let blob = join(b"one1", &[b"name", b"", &[0; 300]]);
        let parts: [&[u8]; 3] = split(b"one1", &blob).unwrap();
        assert_eq!(parts, [&b"name"[..], b"", &[0; 300]]);
    }

    #[test]
    fn a_blob_of_the_other_system_or_a_damaged_one_is_of_no_use() {
        let gone = |blob: &[u8]| {
            let parts: Result<[&[u8]; 2], _> = split(b"one1", blob);
            matches!(parts, Err(PresenceError::Gone(_)))
        };
        let blob = join(b"one1", &[b"name", b"key"]);
        assert!(!gone(&blob));
        assert!(gone(&join(b"two1", &[b"name", b"key"])));
        assert!(gone(&join(b"one1", &[b"name"])));
        assert!(gone(&join(b"one1", &[b"name", b"key", b""])));
        for len in 0..blob.len() {
            assert!(gone(&blob[..len]), "{len} bytes");
        }
        let mut too_long = blob.clone();
        too_long[4..8].fill(255);
        assert!(gone(&too_long));
    }

    #[test]
    fn a_second_question_is_refused_while_one_is_open() {
        let answer = one_at_a_time(|| {
            let second = one_at_a_time(|| Ok(()));
            assert!(matches!(second, Err(PresenceError::NotNow(_))));
            Ok(1)
        });
        assert_eq!(answer, Ok(1));
        assert_eq!(one_at_a_time(|| Ok(2)), Ok(2));
    }
}
