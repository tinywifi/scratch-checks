use std::fs::File;
use std::path::Path;
use std::{fmt, io};

#[cfg(target_os = "macos")]
use crate::macos::volume::{keeps_owners, on_network, on_removable};
#[cfg(windows)]
use crate::windows::volume::{
    close, create_closed_dir, create_closed_file, keeps_owners, number_at, number_of, on_network,
    on_removable, who_can_open, who_can_open_file,
};

// Development builds have no drives to tell apart.
#[cfg(not(any(windows, target_os = "macos")))]
fn on_network(path: &Path) -> io::Result<bool> {
    path.metadata().map(|_| false)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn keeps_owners(path: &Path) -> io::Result<bool> {
    path.metadata().map(|_| true)
}

#[cfg(not(any(windows, target_os = "macos")))]
use on_network as on_removable;

/// Answers for the nearest folder that exists, since the one asked about may not
/// be made yet. An error means that nobody can tell, for example because a drive
/// is not connected, so it must not be taken for "local". A server that does not
/// answer can hold this up, so keep it off the interface thread. On macOS a share
/// can also be mounted outside of `/Volumes`, and its folder is gone while it is
/// not. So a "local" for a folder that does not exist yet holds only until it is made.
pub fn is_remote(path: &Path) -> io::Result<bool> {
    nearest(path, on_network)
}

/// Whether the drive can be taken out, asked like `is_remote` and with the same
/// limits: an error means that nobody can tell, and it can block. A disk that
/// the system calls fixed, such as many on USB, is not seen as removable.
pub fn is_removable(path: &Path) -> io::Result<bool> {
    nearest(path, on_removable)
}

fn nearest(path: &Path, ask: fn(&Path) -> io::Result<bool>) -> io::Result<bool> {
    let path = std::path::absolute(path)?;
    for folder in path.ancestors() {
        let answer = ask(folder);
        let missing = matches!(&answer, Err(e) if e.kind() == io::ErrorKind::NotFound);
        // A link that leads nowhere is there all the same, and the folder it is
        // in cannot answer for it. Neither can the parents of a lost share, and
        // each would wait for the server again.
        let is_lost = is_lost_share(&answer) || is_drive(folder);
        if !missing || is_lost || folder.symlink_metadata().is_ok() {
            return answer;
        }
    }
    Err(io::ErrorKind::NotFound.into())
}

/// Whether the drive keeps other people out of files that only their owner may
/// open. FAT and exFAT do not, and neither the change of the permissions nor a
/// look at them afterwards has to fail there. The folder has to exist, and it is
/// the folder itself that is asked, so its path may be relative or lead through a
/// link. For a share the answer is what its server says.
pub fn keeps_private(folder: &Path) -> io::Result<bool> {
    keeps_owners(folder)
}

/// What to do when a path is itself a link. Links on the way there are always followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Links {
    /// The place it leads to is meant. The person may keep the data folder elsewhere.
    Follow,
    /// The link itself is meant. A folder that Hoardling makes is never one, so what
    /// such a link leads to belongs to something else.
    Refuse,
}

#[derive(Debug)]
pub enum NotPrivate {
    Link,
    /// Everyone who can open the drive can open everything on it.
    Drive,
    Os(io::Error),
}

impl fmt::Display for NotPrivate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NotPrivate::Link => {
                "it is a link to another place, whose permissions Hoardling does not change. Remove the link, and Hoardling makes a folder there itself"
            }
            NotPrivate::Drive if cfg!(target_os = "macos") => {
                "the drive with the data folder cannot keep files private. Move the data folder to the internal drive. If this drive has the format APFS, it is enough to turn off \"Ignore ownership on this volume\" in the Finder's info window for it"
            }
            NotPrivate::Drive if cfg!(windows) => {
                "the drive with the data folder cannot keep files private. Move the data folder to a drive with NTFS"
            }
            NotPrivate::Drive => {
                "the drive with the data folder cannot keep files private. Move the data folder to another drive"
            }
            NotPrivate::Os(e) => return e.fmt(f),
        })
    }
}

impl std::error::Error for NotPrivate {}

impl From<io::Error> for NotPrivate {
    fn from(e: io::Error) -> NotPrivate {
        NotPrivate::Os(e)
    }
}

impl From<NotPrivate> for io::Error {
    fn from(why: NotPrivate) -> io::Error {
        let kind = match why {
            NotPrivate::Link => io::ErrorKind::InvalidInput,
            NotPrivate::Drive => io::ErrorKind::Unsupported,
            NotPrivate::Os(e) => return e,
        };
        io::Error::new(kind, why.to_string())
    }
}

/// Whether the user can be named in the rules of what is there. On another computer the same
/// person has another id than here, and rules with the id from here would shut everybody out.
fn takes_our_rules(path: &Path) -> io::Result<bool> {
    Ok(keeps_owners(path)? && !(cfg!(windows) && is_remote(path)?))
}

/// Whether other programs of the person have fewer rights than this one. They could put a link in
/// its way, and it would open a protected place to them. So nothing here changes permissions then,
/// and what is new gets those of its place. That is private in a private folder.
pub fn lends_rights() -> bool {
    #[cfg(windows)]
    return crate::windows::elevate::lends_rights();
    #[cfg(not(windows))]
    false
}

/// Leaves the user as the only one who can open a file or a folder. On Windows the
/// user becomes its owner too, and what is in a folder gets the same rules, as far
/// as it had none of its own. That takes time in a folder with many files. On Unix
/// what is in the folder stays as it is.
///
/// The file may be open at the time, also without sharing. On Windows, what is on
/// another computer is refused like a drive that cannot keep files private.
///
/// A link is an error, because Windows would close the link and not the place it leads to. While
/// this process lends rights, what is not private already is one too.
pub fn make_private(path: &Path) -> Result<(), NotPrivate> {
    make_private_as(path, lends_rights())
}

fn make_private_as(path: &Path, lends_rights: bool) -> Result<(), NotPrivate> {
    if path.symlink_metadata()?.is_symlink() {
        return Err(NotPrivate::Link);
    }
    if !takes_our_rules(path)? {
        return Err(NotPrivate::Drive);
    }
    if !lends_rights {
        return close(path);
    }
    match access(path, Links::Refuse)? {
        Access::Private => Ok(()),
        _ => Err(NotPrivate::Os(io::Error::other(format!(
            "other accounts of this computer can open {}, and Hoardling does not change that as administrator. Start Hoardling once without administrator rights",
            path.display()
        )))),
    }
}

/// Makes a file that nobody else can open, not even for a moment, and that is not there yet. If
/// that is not possible, it leaves no file.
pub fn create_private_file(path: &Path) -> Result<File, NotPrivate> {
    create_private_file_as(path, lends_rights())
}

fn create_private_file_as(path: &Path, lends_rights: bool) -> Result<File, NotPrivate> {
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty());
    if !takes_our_rules(folder.unwrap_or(Path::new(".")))? {
        return Err(NotPrivate::Drive);
    }
    let file = if lends_rights {
        File::create_new(path)?
    } else {
        create_closed_file(path)?
    };
    // Some drives take the rules without an error and forget them. The open file is asked, since
    // another one may have its name by now.
    if !matches!(who_can_open_file(&file), Ok(Access::Private)) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(NotPrivate::Drive);
    }
    Ok(file)
}

/// Makes a folder that nobody else can open, not even for a moment. The one it is
/// in has to exist. A drive that cannot keep files private is not an error here.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    if lends_rights() {
        return std::fs::create_dir(path);
    }
    create_closed_dir(path)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Only the user can open it. The system and its administrators do not count,
    /// since they can open everything.
    Private,
    Open,
    /// It belongs to another account, which can let itself in at any time.
    Foreign,
}

/// Who can open a file or a folder. The answer is about that one alone and not about
/// what is in it. It says nothing on a drive that cannot keep files private.
pub fn access(path: &Path, links: Links) -> io::Result<Access> {
    who_can_open(path, links)
}

/// Whether the open file is still the one with this name, and not one that somebody put in its
/// place. A link at the name is not followed.
pub fn is_same_file(file: &File, path: &Path) -> io::Result<bool> {
    Ok(number_of(file)? == number_at(path)?)
}

#[cfg(unix)]
fn number_of(file: &File) -> io::Result<(u64, u64)> {
    file.metadata().map(|about| number(&about))
}

#[cfg(unix)]
fn number_at(path: &Path) -> io::Result<(u64, u64)> {
    path.symlink_metadata().map(|about| number(&about))
}

/// No two files have the same at one time.
#[cfg(unix)]
fn number(about: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (about.dev(), about.ino())
}

#[cfg(unix)]
fn close(path: &Path) -> Result<(), NotPrivate> {
    use std::os::unix::fs::PermissionsExt;
    let about = path.metadata()?;
    // A program stays one, and a file that nobody may change stays so.
    let mode = if about.is_dir() {
        0o700
    } else {
        about.permissions().mode() & 0o700
    };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    // Some drives take a new mode without an error and keep the old one.
    if path.metadata()?.permissions().mode() & 0o077 != 0 {
        return Err(NotPrivate::Drive);
    }
    Ok(())
}

#[cfg(unix)]
fn create_closed_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(unix)]
fn create_closed_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // `create_new` does not follow a link that someone put there.
    let mut options = File::options();
    options.write(true).create_new(true).mode(0o600).open(path)
}

#[cfg(unix)]
fn who_can_open(path: &Path, links: Links) -> io::Result<Access> {
    Ok(allowed_by(&match links {
        Links::Follow => path.metadata()?,
        Links::Refuse => path.symlink_metadata()?,
    }))
}

#[cfg(unix)]
fn who_can_open_file(file: &File) -> io::Result<Access> {
    file.metadata().map(|about| allowed_by(&about))
}

#[cfg(unix)]
fn allowed_by(about: &std::fs::Metadata) -> Access {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: always succeeds and touches no memory.
    let us = unsafe { libc::geteuid() };
    if about.uid() != us && about.uid() != 0 {
        Access::Foreign
    // The mode of a link means nothing.
    } else if about.mode() & 0o077 != 0 && !about.is_symlink() {
        Access::Open
    } else {
        Access::Private
    }
}

/// macOS makes the folder of a drive when it is connected and removes it afterwards.
fn is_drive(folder: &Path) -> bool {
    cfg!(target_os = "macos") && folder.parent() == Some(Path::new("/Volumes"))
}

fn is_lost_share(answer: &io::Result<bool>) -> bool {
    const ERROR_BAD_NETPATH: i32 = 53;
    const ERROR_BAD_NET_NAME: i32 = 67;
    let code = answer.as_ref().err().and_then(io::Error::raw_os_error);
    cfg!(windows) && matches!(code, Some(ERROR_BAD_NETPATH | ERROR_BAD_NET_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_folder_is_local() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("history.db");
        std::fs::write(&file, "").unwrap();
        assert!(!is_remote(dir.path()).unwrap());
        assert!(!is_remote(&file).unwrap());
        assert!(!is_remote(Path::new(".")).unwrap());
    }

    #[test]
    fn a_file_put_in_the_place_of_another_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let (path, moved) = (dir.path().join("a"), dir.path().join("b"));
        let file = create_private_file(&path).unwrap();
        assert!(is_same_file(&file, &path).unwrap());
        std::fs::rename(&path, &moved).unwrap();
        assert!(is_same_file(&file, &path).is_err());
        std::fs::write(&path, "").unwrap();
        assert!(!is_same_file(&file, &path).unwrap());
        assert!(is_same_file(&file, &moved).unwrap());

        std::fs::remove_file(&path).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&moved, &path).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&moved, &path).unwrap();
        assert!(!is_same_file(&file, &path).unwrap());
    }

    #[test]
    fn missing_folder_asks_its_parent() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not made yet").join("history.db");
        assert!(!is_remote(&missing).unwrap());
        assert!(!is_remote(Path::new("not made yet")).unwrap());
        assert!(!is_removable(&missing).unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_drive_that_is_not_connected_is_an_error() {
        let drive = Path::new("/Volumes/Hoardling has no such drive");
        for path in [drive.to_path_buf(), drive.join("data/history.db")] {
            assert!(is_remote(&path).is_err());
            assert!(is_removable(&path).is_err());
        }
        assert!(!is_remote(Path::new("/Volumes")).unwrap());
    }

    #[test]
    fn the_folder_for_temporary_files_is_not_removable() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_removable(dir.path()).unwrap());
        assert!(!is_removable(Path::new(".")).unwrap());
    }

    #[test]
    fn drive_of_the_system_keeps_files_private() {
        let dir = tempfile::tempdir().unwrap();
        assert!(keeps_private(dir.path()).unwrap());
        assert!(keeps_private(Path::new(".")).unwrap());
        assert!(keeps_private(&dir.path().join("not made yet")).is_err());
    }

    // Where it would lead is unknown, so the folder it is in must not answer.
    #[test]
    fn a_link_to_nowhere_is_an_error() {
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_dir as symlink;

        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        symlink(dir.path().join("gone"), &link).unwrap();
        assert!(is_remote(&link).is_err());
        assert!(is_remote(&link.join("history.db")).is_err());
        assert!(is_removable(&link).is_err());
    }

    /// Lets everyone in, also into what is made in a folder later.
    fn open_up(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if path.is_dir() { 0o777 } else { 0o666 };
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        #[cfg(windows)]
        {
            let everyone = if path.is_dir() {
                "*S-1-1-0:(OI)(CI)F"
            } else {
                "*S-1-1-0:F"
            };
            icacls(path, &["/grant", everyone]);
        }
    }

    #[cfg(windows)]
    fn icacls(path: &Path, args: &[&str]) {
        let mut command = std::process::Command::new("icacls");
        let out = command.arg(path).args(args).output().unwrap();
        assert!(out.status.success(), "run it as administrator: {out:?}");
    }

    /// Hands a file to another account.
    #[track_caller]
    fn give_away(path: &Path) {
        #[cfg(unix)]
        {
            let given = std::os::unix::fs::lchown(path, Some(12345), None);
            assert!(given.is_ok(), "run it as root: {given:?}");
        }
        // The guests, a group that no test runs as.
        #[cfg(windows)]
        icacls(path, &["/setowner", "*S-1-5-32-546", "/L"]);
    }

    fn link(target: &Path, at: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, at).unwrap();
        // Unlike the other kind, anybody can make this one.
        #[cfg(windows)]
        {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "mklink", "/J"]).arg(at).arg(target);
            assert!(command.output().unwrap().status.success());
        }
    }

    fn of(path: &Path) -> Access {
        access(path, Links::Refuse).unwrap()
    }

    #[test]
    fn new_folder_in_an_open_one_is_private() {
        let dir = tempfile::tempdir().unwrap();
        open_up(dir.path());
        let folder = dir.path().join("new");
        create_private_dir(&folder).unwrap();
        assert_eq!(
            (of(dir.path()), of(&folder)),
            (Access::Open, Access::Private)
        );
        let again = create_private_dir(&folder).unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn folder_is_closed_with_what_is_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        let inner = folder.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        open_up(&folder);
        let files = [folder.join("a"), inner.join("b")];
        for file in &files {
            std::fs::write(file, "x").unwrap();
        }
        assert_eq!(of(&folder), Access::Open);
        make_private(&folder).unwrap();
        assert_eq!(of(&folder), Access::Private);
        // Windows lets others open a file by its path, whatever the folder says.
        #[cfg(windows)]
        for path in files.iter().chain([&inner]) {
            assert_eq!(of(path), Access::Private, "{path:?}");
        }
        assert_eq!(std::fs::read(&files[1]).unwrap(), b"x");
    }

    #[test]
    fn a_link_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (real, at) = (dir.path().join("real"), dir.path().join("link"));
        std::fs::create_dir(&real).unwrap();
        open_up(&real);
        link(&real, &at);
        let refused = make_private(&at).unwrap_err();
        assert!(matches!(refused, NotPrivate::Link), "{refused:?}");
        assert_eq!(of(&real), Access::Open);
        assert_eq!(access(&at, Links::Follow).unwrap(), Access::Open);
    }

    // The folder of somebody else must not change because a link to it is in ours.
    #[test]
    fn a_link_in_the_folder_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let (other, folder) = (dir.path().join("other"), dir.path().join("folder"));
        for path in [&other, &folder] {
            std::fs::create_dir(path).unwrap();
            open_up(path);
        }
        let file = other.join("file");
        std::fs::write(&file, "x").unwrap();
        link(&other, &folder.join("link"));
        make_private(&folder).unwrap();
        assert_eq!((of(&other), of(&file)), (Access::Open, Access::Open));
        assert_eq!(of(&folder.join("link")), Access::Private);
    }

    #[test]
    fn a_file_is_made_private_while_it_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key");
        let mut options = std::fs::File::options();
        options.write(true).create_new(true);
        #[cfg(windows)]
        std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
        let file = options.open(&path).unwrap();
        open_up(&path);
        assert_eq!(of(&path), Access::Open);
        make_private(&path).unwrap();
        assert_eq!(of(&path), Access::Private);
        drop(file);
    }

    #[test]
    fn a_new_file_in_an_open_folder_is_private_and_replaces_nothing() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        open_up(dir.path());
        let path = dir.path().join("key");
        let mut file = create_private_file(&path).unwrap();
        assert_eq!(of(&path), Access::Private);
        file.write_all(b"key").unwrap();
        drop(file);
        assert_eq!(std::fs::read(&path).unwrap(), b"key");
        let again = io::Error::from(create_private_file(&path).unwrap_err());
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), b"key");
    }

    #[cfg(unix)]
    #[test]
    fn a_program_can_still_be_started_after_it_was_made_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("program");
        std::fs::write(&path, "").unwrap();
        for (before, after) in [(0o755, 0o700), (0o644, 0o600), (0o444, 0o400)] {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(before)).unwrap();
            make_private(&path).unwrap();
            assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, after);
        }
    }

    // The functions of Windows take about 260 characters, and those of Rust any number.
    #[test]
    fn a_long_path_is_no_hindrance() {
        let dir = tempfile::tempdir().unwrap();
        open_up(dir.path());
        let deep = dir.path().join(["x".repeat(90).as_str(); 4].join("/"));
        std::fs::create_dir_all(&deep).unwrap();
        let (old, new, folder) = (deep.join("old"), deep.join("new"), deep.join("folder"));
        std::fs::write(&old, "").unwrap();
        #[cfg(windows)]
        assert_eq!(of(&old), Access::Open);
        make_private(&old).unwrap();
        create_private_file(&new).unwrap();
        create_private_dir(&folder).unwrap();
        for path in [&old, &new, &folder] {
            assert_eq!(of(path), Access::Private, "{path:?}");
        }
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn what_belongs_to_another_account_is_told_apart_and_can_be_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        create_private_dir(&folder).unwrap();
        give_away(&folder);
        assert_eq!(of(&folder), Access::Foreign);
        // On Unix only root could, and nothing that Hoardling makes needs it there.
        #[cfg(windows)]
        {
            make_private(&folder).unwrap();
            assert_eq!(of(&folder), Access::Private);
        }
    }

    // An ordinary program could have put a link there, to a place that only this one may change.
    #[test]
    fn nothing_changes_while_rights_are_lent() {
        let dir = tempfile::tempdir().unwrap();
        open_up(dir.path());
        let place = |name: &str| dir.path().join(name);
        let (ours, open, at) = (place("ours"), place("open"), place("link"));
        create_private_dir(&ours).unwrap();
        std::fs::create_dir(&open).unwrap();
        open_up(&open);
        link(&ours, &at);
        make_private_as(&ours, true).unwrap();
        let refused = make_private_as(&open, true).unwrap_err();
        assert!(refused.to_string().contains("open"), "{refused}");
        let refused = make_private_as(&at, true).unwrap_err();
        assert!(matches!(refused, NotPrivate::Link), "{refused:?}");
        assert_eq!(of(&open), Access::Open);

        // What is new gets the permissions of its place, and is not kept if others can open it.
        std::fs::write(open.join("ordinary"), "").unwrap();
        let new = create_private_file_as(&open.join("new"), true);
        assert_eq!(new.is_ok(), of(&open.join("ordinary")) == Access::Private);
        assert_eq!(new.is_ok(), open.join("new").exists());
        #[cfg(windows)]
        create_private_file_as(&ours.join("new"), true).unwrap();
    }

    // It can happen between the question whether it is a link and what follows.
    #[cfg(unix)]
    #[test]
    fn a_link_that_comes_and_goes_changes_nothing_while_rights_are_lent() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        let dir = tempfile::tempdir().unwrap();
        let place = |name: &str| dir.path().join(name);
        let (theirs, key, next) = (place("theirs"), place("key"), place("next"));
        std::fs::write(&theirs, "").unwrap();
        open_up(&theirs);
        create_private_file(&key).unwrap();
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Relaxed) {
                    link(&theirs, &next);
                    std::fs::rename(&next, &key).unwrap();
                    create_private_file(&next).unwrap();
                    std::fs::rename(&next, &key).unwrap();
                }
            });
            for _ in 0..5000 {
                let _ = make_private_as(&key, true);
            }
            done.store(true, Relaxed);
        });
        assert_eq!(of(&theirs), Access::Open);
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        for links in [Links::Follow, Links::Refuse] {
            assert!(access(&missing, links).is_err());
        }
        assert!(make_private(&missing).is_err());
    }
}
