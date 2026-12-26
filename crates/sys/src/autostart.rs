use crate::Error;
#[cfg(any(windows, target_os = "macos", test))]
use std::io;
#[cfg(any(windows, target_os = "macos", test))]
use std::path::Path;

/// What the login entry of this user says about this program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    /// No entry, or one for a program that has been deleted or moved away from a
    /// drive that is there.
    Missing,
    /// Starts this program, hidden.
    Current,
    /// Starts another program or another copy that exists, or not hidden.
    Other,
    /// There is an entry, but it was switched off in the Windows settings or in
    /// Task Manager, or from macOS 13 on in the System Settings.
    /// `set_autostart` does not switch it on again.
    SwitchedOff,
}

/// Reads the entry that `Platform::set_autostart` writes, and changes nothing.
/// An error means that there is an entry but it cannot be read. It can block on
/// a drive or a server that does not answer.
///
/// `set_autostart(false)` removes only an entry that starts this program. It
/// answers with an error for one that starts another program that exists, or
/// cannot be read.
#[cfg(any(windows, target_os = "macos"))]
pub fn current() -> Result<Entry, Error> {
    #[cfg(target_os = "macos")]
    use crate::macos::autostart::current;
    #[cfg(windows)]
    use crate::windows::autostart::current;
    current()
}

// Development builds are not started at login.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn current() -> Result<Entry, Error> {
    Ok(Entry::Missing)
}

// macOS keeps the switch of the person apart from the entry. It counts only for one
// that would start this program.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn with_switch(entry: Entry, is_off: impl FnOnce() -> bool) -> Entry {
    if entry == Entry::Current && is_off() {
        return Entry::SwitchedOff;
    }
    entry
}

// Whether the program of an entry has been deleted or moved away, so that the
// entry starts nothing and may be taken over. A file on a drive that is not
// there now may come back, and so may one that the system cannot be asked about.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn is_gone(
    program: &Path,
    volume: &Path,
    mut exists: impl FnMut(&Path) -> io::Result<bool>,
) -> bool {
    matches!(exists(program), Ok(false)) && matches!(exists(volume), Ok(true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_that_the_person_has_switched_off_is_told_apart() {
        assert_eq!(with_switch(Entry::Current, || true), Entry::SwitchedOff);
        assert_eq!(with_switch(Entry::Current, || false), Entry::Current);
        for entry in [Entry::Missing, Entry::Other] {
            assert_eq!(with_switch(entry, || panic!("asked")), entry);
        }
    }

    #[test]
    fn only_a_file_that_is_really_gone_is_gone() {
        let program = Path::new("/media/stick/hoardling");
        let volume = Path::new("/media/stick");
        let gone = |file: io::Result<bool>, drive: io::Result<bool>| {
            let mut answers = [Some(file), Some(drive)];
            is_gone(program, volume, |asked| {
                let at = usize::from(asked == volume);
                answers[at].take().unwrap()
            })
        };
        let failed = || Err(io::ErrorKind::PermissionDenied.into());
        assert!(gone(Ok(false), Ok(true)));
        assert!(!gone(Ok(true), Ok(true)));
        // The drive is unplugged or not mounted.
        assert!(!gone(Ok(false), Ok(false)));
        assert!(!gone(failed(), Ok(true)));
        assert!(!gone(Ok(false), failed()));
    }
}
