//! The folder with the history, the settings and the scripts. Whoever can write there can make
//! Hoardling start a program, so it is closed to other accounts before anything is read from it.

use crate::health::{OpenFolder, Unlogged};
use crate::settings;
use hoardling_sys::volume::{self, Access, Links, NotPrivate};
use std::fs::{self, DirEntry};
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

pub const HISTORY: &str = "hoardling.db";

/// Lies in the folder while it is closed and looked through, because a start can end halfway.
const UNCHECKED: &str = "not-checked-yet";

/// The Finder and the Explorer leave these where they have been.
const LEFT_BY_THE_SYSTEM: [&str; 3] = [".DS_Store", "desktop.ini", "Thumbs.db"];

const CLOSED: &str = "The data folder, or a file in it, was open to other accounts of this computer until now. Hoardling has closed it. Look through your settings, because someone may have changed them. Restart the computer once too, because a program that has a file open can still read it.";
const ELEVATED: &str = "Other accounts of this computer can open it, so Hoardling does not use it as administrator. Start Hoardling once without administrator rights. It then closes the folder, or says what to do.";
const OPEN: &str =
    "Other accounts of this computer can read your clips and make Hoardling start programs";

/// Makes the folder if needed and closes it to other accounts, unless it is private already. An
/// error means that nothing in it may be used. What others can do is for the person, once for each
/// start.
///
/// The folder may be a link. Use only the path that comes back, since the link can lead elsewhere
/// later. Do not call this for a folder that `history_place` refused.
pub(crate) fn prepare(dir: &Path) -> io::Result<(PathBuf, Option<OpenFolder>)> {
    let lends_rights = volume::lends_rights();
    let dir = make(dir, lends_rights)?;
    let notice = prepare_as(&dir, lends_rights, close)?;
    Ok((dir, notice))
}

/// The words for it where the status screen is not there to say it.
pub fn told(open: &OpenFolder) -> String {
    match open {
        OpenFolder::WasOpen => CLOSED.into(),
        OpenFolder::Drive => format!("{OPEN}: {}.", NotPrivate::Drive),
        OpenFolder::Link => format!("{OPEN}: {}.", NotPrivate::Link),
        OpenFolder::NotClosed(why) => format!(
            "{OPEN}: {}. Make your account the owner of the data folder, with everything in it, or choose another one.",
            why.0
        ),
    }
}

fn close(dir: &Path) -> Result<(), NotPrivate> {
    volume::make_private(dir)
}

/// Makes the folder if needed, and says where it is.
fn make(dir: &Path, lends_rights: bool) -> io::Result<PathBuf> {
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    let made = if lends_rights {
        // With the permissions of its place, or the person's programs could write there.
        fs::create_dir(dir)
    } else {
        volume::create_private_dir(dir)
    };
    match made {
        Err(error) if !dir.is_dir() => return Err(error),
        _ => {}
    }
    match resolve(dir) {
        // Some Windows drives cannot resolve their paths. The full one can still have a link in
        // it, which is a danger only if this process has more rights than others.
        Err(_) if !lends_rights => std::path::absolute(dir),
        place => place.map_err(kept_out),
    }
}

/// The path without links. On Windows that starts with `\\?\`, which many programs do not
/// understand. It goes away again if the rest means the same.
pub(crate) fn resolve(dir: &Path) -> io::Result<PathBuf> {
    let place = dir.canonicalize()?;
    #[cfg(windows)]
    if let Some(rest) = place.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        let short = match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}"),
            None => rest.into(),
        };
        // It does not for a name with a dot at the end, or for a drive without a letter.
        if std::path::absolute(&short)?.as_os_str() == short.as_str() {
            return Ok(short.into());
        }
    }
    Ok(place)
}

/// While other programs of the person have fewer rights than this one, they could put a link
/// into the folder and have it open a protected place to them. So nothing is changed then, and an
/// open folder is refused, because what others wrote there would run as administrator.
fn prepare_as(
    dir: &Path,
    lends_rights: bool,
    close: impl Fn(&Path) -> Result<(), NotPrivate>,
) -> io::Result<Option<OpenFolder>> {
    if is_whole_drive(dir)? {
        return Err(io::Error::other(
            "It is a whole drive, and Hoardling would close all of it to other accounts. Choose a folder on it for the data.",
        ));
    }
    if !volume::keeps_private(dir).map_err(kept_out)? {
        return Ok(Some(OpenFolder::Drive));
    }
    let marker = dir.join(UNCHECKED);
    match volume::access(dir, Links::Follow)? {
        Access::Foreign => return Err(foreign_folder()),
        // On Unix nobody gets past the closed folder, and new files are not private there.
        Access::Private if !exists(&marker)? && !(holds_open_files(dir)? && cfg!(windows)) => {
            return Ok(None);
        }
        _ if lends_rights => return Err(io::Error::other(ELEVATED)),
        _ => {}
    }
    let mut empty = true;
    for entry in list(dir, dir)? {
        let name = entry.file_name();
        empty &= LEFT_BY_THE_SYSTEM
            .iter()
            .chain([&UNCHECKED])
            .any(|known| name.eq_ignore_ascii_case(known));
    }
    let ours = [settings::FILE, HISTORY, UNCHECKED];
    if !empty
        && !ours.iter().any(|name| dir.join(name).is_file())
        // Another start may have closed it since.
        && volume::access(dir, Links::Follow)? != Access::Private
    {
        return Err(io::Error::other(
            "It holds other files, and Hoardling would close all of them to other accounts. Choose a new or empty folder for the data.",
        ));
    }
    mark(&marker)?;
    let closed = close(dir).and_then(|()| {
        // Some drives accept permissions and forget them.
        match volume::access(dir, Links::Follow)? {
            Access::Private => Ok(()),
            _ => Err(NotPrivate::Drive),
        }
    });
    match closed {
        Ok(()) => {}
        Err(NotPrivate::Os(error)) => {
            // At every start, so not at everything that is in there.
            holds_open_files(dir)?;
            return Ok(Some(OpenFolder::NotClosed(Unlogged(error.to_string()))));
        }
        Err(NotPrivate::Drive) => return Ok(Some(OpenFolder::Drive)),
        Err(NotPrivate::Link) => return Ok(Some(OpenFolder::Link)),
    }
    // Until here another account could take the mark away.
    mark(&marker)?;
    look_through(dir)?;
    match second_look(|| fs::remove_file(&marker)) {
        // Two starts at the same time.
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    Ok((!empty).then_some(OpenFolder::WasOpen))
}

/// Asks about a path without links.
fn is_whole_drive(dir: &Path) -> io::Result<bool> {
    // A Mac shows its drives as folders in `/Volumes`.
    #[cfg(unix)]
    if let Some(parent) = dir.parent() {
        use std::os::unix::fs::MetadataExt;
        return Ok(dir.metadata()?.dev() != parent.metadata()?.dev());
    }
    Ok(dir.parent().is_none())
}

/// Windows lets others open a file by its full path, whatever the folder says, and a file that was
/// moved here has kept its permissions. A file of another account is an error. Only places with
/// few files are asked, at every start.
fn holds_open_files(dir: &Path) -> io::Result<bool> {
    let inner = ["scripts", "themes"].map(|name| dir.join(name));
    // A link leads to a place whose permissions are not ours to change.
    let inner = inner
        .iter()
        .filter(|path| fs::symlink_metadata(path).is_ok_and(|about| about.is_dir()));
    let mut open = false;
    for folder in inner.map(|path| path.as_path()).chain([dir]) {
        for entry in list(dir, folder)? {
            match second_look(|| look_at(&entry.path())) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                access => open |= access? == Access::Open,
            }
        }
    }
    Ok(open)
}

/// Finds what another account left in the folder, and closes everything else in it. The rules of
/// a closed folder reach neither a file with its own nor, on Unix, any file. There another
/// account may have given a file a second name, in a folder of its own.
fn look_through(dir: &Path) -> io::Result<()> {
    let mut folders = vec![dir.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in list(dir, &folder)? {
            match second_look(|| close_inside(&entry.path())) {
                // Another Hoardling is running and has put its file away.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                closed => closed?,
            }
            if entry.file_type()?.is_dir() {
                folders.push(entry.path());
            }
        }
    }
    Ok(())
}

fn close_inside(path: &Path) -> io::Result<()> {
    if look_at(path)? == Access::Private {
        return Ok(());
    }
    volume::make_private(path).map_err(|why| match why {
        NotPrivate::Link => io::Error::other(format!(
            "{} is a link that other accounts can change. Make the link again, and it gets the permissions of the data folder.",
            path.display()
        )),
        why => not_closed(path, why.into()),
    })
}

/// Who can open something in the data folder. A file of another account is an error.
fn look_at(path: &Path) -> io::Result<Access> {
    match volume::access(path, Links::Refuse) {
        Ok(Access::Foreign) => Err(foreign(
            &format!("{} in the data folder", path.display()),
            "move it out of the data folder",
        )),
        looked => looked.map_err(|error| not_closed(path, error)),
    }
}

/// What is in the data folder, or in a folder inside it. That one may be gone by now, if another
/// Hoardling is running.
fn list(dir: &Path, folder: &Path) -> io::Result<Vec<DirEntry>> {
    match second_look(|| fs::read_dir(folder)?.collect()) {
        Err(error) if error.kind() == io::ErrorKind::NotFound && folder != dir => Ok(Vec::new()),
        listed => listed.map_err(|error| not_closed(folder, error)),
    }
}

/// While Windows deletes a file, nobody can open it, make it again or delete it again. That is
/// over soon, so what was denied is tried once more.
fn second_look<T>(ask: impl Fn() -> io::Result<T>) -> io::Result<T> {
    match ask() {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            thread::sleep(Duration::from_millis(100));
            ask()
        }
        answer => answer,
    }
}

fn foreign_folder() -> io::Error {
    foreign("The data folder", "choose another one")
}

// It can be the history, so do not tell anybody to delete it.
fn foreign(what: &str, if_not: &str) -> io::Error {
    let text = format!(
        "{what} belongs to another account of this computer, which may have changed it. If it is yours, make your account its owner and give it full control, with everything in it. If not, {if_not}."
    );
    io::Error::new(io::ErrorKind::PermissionDenied, text)
}

/// Hoardling closes the folder of every account so that others cannot even ask about it.
fn kept_out(error: io::Error) -> io::Error {
    match error.kind() {
        io::ErrorKind::PermissionDenied => foreign_folder(),
        _ => error,
    }
}

fn not_closed(path: &Path, why: io::Error) -> io::Error {
    let text = format!(
        "{} cannot be closed to other accounts: {why}. Make your account the owner of the data folder with everything in it, and unlock the file if it is locked.",
        path.display()
    );
    io::Error::new(why.kind(), text)
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result.map(|_| true),
    }
}

// Private from the start, or two starts at the same time would have to close each other's.
fn mark(marker: &Path) -> io::Result<()> {
    match second_look(|| settings::new_private_file(marker)) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        result => result.map(drop),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::external::tests::link;
    #[cfg(windows)]
    use crate::peers::tests::icacls;
    use std::io::Write;
    use tempfile::TempDir;

    /// Lets everyone in, also into what is made there later.
    pub(crate) fn open_up(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o777)).unwrap();
        }
        #[cfg(windows)]
        {
            let inherited = if path.is_dir() { "(OI)(CI)" } else { "" };
            icacls(path, &["/grant", &format!("*S-1-1-0:{inherited}F")]);
        }
        assert_eq!(of(path), Access::Open);
    }

    /// Unlike `eprintln`, this is also shown for a test that passes.
    #[track_caller]
    pub(crate) fn not_tested(why: &str) {
        let at = std::panic::Location::caller();
        let _ = writeln!(io::stderr(), "NOT TESTED, because {why}: {at}");
    }

    /// Hands a file to another account.
    #[track_caller]
    pub(crate) fn give_away(path: &Path) {
        #[cfg(unix)]
        {
            let given = std::os::unix::fs::lchown(path, Some(12345), None);
            assert!(given.is_ok(), "run it as root: {given:?}");
        }
        #[cfg(windows)]
        {
            // The guests, a group that no test runs as.
            let shown = icacls(path, &["/setowner", "*S-1-5-32-546"]);
            assert_eq!(
                of(path),
                Access::Foreign,
                "run it as administrator, with User Account Control off: {shown}"
            );
        }
    }

    fn remove_link(at: &Path) {
        #[cfg(unix)]
        fs::remove_file(at).unwrap();
        #[cfg(windows)]
        fs::remove_dir(at).unwrap();
    }

    fn in_words(open: Option<OpenFolder>) -> Option<String> {
        open.as_ref().map(told)
    }

    /// A start with ordinary rights, whatever this process has.
    fn prepare(dir: &Path) -> io::Result<Option<String>> {
        prepare_as(&make(dir, false)?, false, close).map(in_words)
    }

    /// The same as administrator, while other programs of the person have fewer rights.
    fn prepare_elevated(dir: &Path) -> io::Result<Option<String>> {
        prepare_as(&make(dir, true)?, true, close).map(in_words)
    }

    pub(crate) fn of(path: &Path) -> Access {
        volume::access(path, Links::Follow).unwrap()
    }

    /// A folder with a history that everyone can open.
    fn open_folder() -> (TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        fs::create_dir(&data).unwrap();
        open_up(&data);
        fs::write(data.join(HISTORY), "clips").unwrap();
        fs::create_dir(data.join("scripts")).unwrap();
        fs::write(data.join("scripts/a.rhai"), "a").unwrap();
        (dir, data)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_new_folder_is_private_and_stays_so() {
        let dir = tempfile::tempdir().unwrap();
        open_up(dir.path());
        let data = dir.path().join("Hoardling/data");
        for start in [prepare, prepare_elevated, prepare] {
            assert_eq!(start(&data).unwrap(), None);
            assert_eq!(of(&data), Access::Private);
        }
        assert!(names(&data).is_empty());
    }

    // An ordinary program can name the folder, also one in a protected place.
    #[test]
    fn an_elevated_start_gives_nobody_a_folder_in_an_open_place() {
        let dir = tempfile::tempdir().unwrap();
        open_up(dir.path());
        let data = dir.path().join("data");
        let refused = prepare_elevated(&data).unwrap_err().to_string();
        assert_eq!(refused, ELEVATED);
        assert_eq!(of(&data), Access::Open);
        assert_eq!(prepare(&data).unwrap(), None);
        assert_eq!(prepare_elevated(&data).unwrap(), None);
    }

    #[test]
    fn an_empty_folder_is_closed_without_a_word() {
        let dir = tempfile::tempdir().unwrap();
        open_up(dir.path());
        for name in LEFT_BY_THE_SYSTEM {
            fs::write(dir.path().join(name), "").unwrap();
        }
        // Left by a start that ended halfway.
        fs::write(dir.path().join(UNCHECKED), "").unwrap();
        assert_eq!(prepare(dir.path()).unwrap(), None);
        assert_eq!(of(dir.path()), Access::Private);
        assert_eq!(names(dir.path()).len(), LEFT_BY_THE_SYSTEM.len());
    }

    #[test]
    fn a_folder_that_was_open_is_closed_once() {
        let (_dir, data) = open_folder();
        assert_eq!(prepare(&data).unwrap().as_deref(), Some(CLOSED));
        assert_eq!(of(&data), Access::Private);
        assert_eq!(names(&data), [HISTORY, "scripts"]);
        assert_eq!(fs::read(data.join("scripts/a.rhai")).unwrap(), b"a");
        for name in [HISTORY, "scripts", "scripts/a.rhai"] {
            assert_eq!(of(&data.join(name)), Access::Private, "{name}");
        }

        // Going through every file again would make each start slow.
        fs::create_dir(data.join("other")).unwrap();
        let deep = data.join("other/file");
        fs::write(&deep, "").unwrap();
        open_up(&deep);
        assert_eq!(prepare(&data).unwrap(), None);
        assert_eq!(of(&deep), Access::Open);
    }

    // Closing the folder does not help against a second name that somebody gave a file before.
    #[cfg(unix)]
    #[test]
    fn the_history_is_closed_under_every_name_it_has() {
        let (dir, data) = open_folder();
        let theirs = dir.path().join("theirs");
        fs::hard_link(data.join(HISTORY), &theirs).unwrap();
        prepare(&data).unwrap();
        assert_eq!(of(&theirs), Access::Private);
    }

    #[test]
    fn an_open_file_in_a_private_folder_is_seen_where_few_files_are() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        prepare(&data).unwrap();
        let shared = dir.path().join("shared");
        fs::create_dir(&shared).unwrap();
        fs::write(shared.join("theirs"), "").unwrap();
        open_up(&shared.join("theirs"));
        link(&shared, &data.join("themes"));
        volume::create_private_dir(&data.join("scripts")).unwrap();
        drop(volume::create_private_file(&data.join(HISTORY)).unwrap());
        assert!(!holds_open_files(&data).unwrap());
        for name in [HISTORY, "scripts/a.rhai"] {
            let moved = data.join(name);
            fs::write(&moved, "").unwrap();
            open_up(&moved);
            assert!(holds_open_files(&data).unwrap(), "{name}");
            volume::make_private(&moved).unwrap();
            assert!(!holds_open_files(&data).unwrap(), "{name}");
        }
    }

    // A move on the same drive keeps the permissions of the old place.
    #[cfg(windows)]
    #[test]
    fn a_file_that_was_moved_here_is_closed() {
        let (_dir, old) = open_folder();
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        assert_eq!(prepare(&data).unwrap(), None);
        for name in [HISTORY, "scripts"] {
            fs::rename(old.join(name), data.join(name)).unwrap();
            assert_eq!(of(&data.join(name)), Access::Open);
            assert_eq!(prepare_elevated(&data).unwrap_err().to_string(), ELEVATED);
            assert_eq!(prepare(&data).unwrap().as_deref(), Some(CLOSED));
            assert_eq!(of(&data.join(name)), Access::Private);
            assert_eq!(prepare(&data).unwrap(), None);
        }
        assert_eq!(of(&data.join("scripts/a.rhai")), Access::Private);
    }

    // Handing the list down reaches only what has no rules of its own.
    #[cfg(windows)]
    #[test]
    fn a_file_with_its_own_rules_is_closed_too() {
        let (_dir, data) = open_folder();
        let script = data.join("scripts/a.rhai");
        let own = ["/inheritance:r", "/grant", "*S-1-1-0:F"];
        icacls(&script, &own);
        prepare(&data).unwrap();
        assert_eq!(of(&script), Access::Private);
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn a_folder_of_another_account_is_refused_and_left_alone() {
        let (_dir, data) = open_folder();
        give_away(&data);
        for start in [prepare, prepare_elevated] {
            let refused = start(&data).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
            assert!(refused.to_string().contains("belongs to another account"));
        }
        assert_eq!(of(&data), Access::Foreign);
        assert_eq!(names(&data), [HISTORY, "scripts"]);
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn a_file_of_another_account_stops_every_start_until_it_is_gone() {
        let (_dir, data) = open_folder();
        let script = data.join("scripts/a.rhai");
        give_away(&script);
        for _ in 0..2 {
            let refused = prepare(&data).unwrap_err().to_string();
            assert!(refused.contains("a.rhai"), "{refused}");
            assert!(refused.contains("belongs to another account"), "{refused}");
            // It could be the history of the person, from another computer.
            assert!(refused.contains("move it out"), "{refused}");
            assert_eq!(of(&data), Access::Private);
        }
        fs::remove_file(script).unwrap();
        assert_eq!(prepare(&data).unwrap().as_deref(), Some(CLOSED));
        assert_eq!(prepare(&data).unwrap(), None);
        assert_eq!(names(&data), [HISTORY, "scripts"]);
    }

    // Somebody took the mark away while the folder was being closed, and that start ended there.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn a_file_of_another_account_is_seen_in_a_private_folder_too() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        prepare(&data).unwrap();
        fs::create_dir(data.join("scripts")).unwrap();
        for folder in [&data, &data.join("scripts")] {
            let theirs = folder.join("theirs");
            fs::write(&theirs, "").unwrap();
            give_away(&theirs);
            for start in [prepare, prepare_elevated] {
                let refused = start(&data).unwrap_err().to_string();
                assert!(refused.contains("theirs"), "{refused}");
                assert!(refused.contains("belongs to another account"), "{refused}");
            }
            fs::remove_file(theirs).unwrap();
        }
        assert_eq!(prepare(&data).unwrap(), None);
    }

    // The history makes its files with ordinary permissions, and the folder keeps others out.
    #[cfg(unix)]
    #[test]
    fn an_open_file_of_ours_in_a_private_folder_is_nothing_to_tell() {
        let (_dir, data) = open_folder();
        prepare(&data).unwrap();
        open_up(&data.join(HISTORY));
        assert_eq!(prepare(&data).unwrap(), None);
        assert_eq!(of(&data.join(HISTORY)), Access::Open);
    }

    // Windows says so about a file that is just being deleted.
    #[test]
    fn what_is_denied_is_tried_once_more() {
        let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
        let tries = std::cell::Cell::new(0);
        let attempt = |good: u32, error: fn() -> io::Error| {
            tries.set(0);
            second_look(|| {
                tries.set(tries.get() + 1);
                if tries.get() < good {
                    Err(error())
                } else {
                    Ok(tries.get())
                }
            })
        };
        assert_eq!(attempt(1, denied).unwrap(), 1);
        assert_eq!(attempt(2, denied).unwrap(), 2);
        let refused = attempt(3, denied).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
        assert!(attempt(2, || io::ErrorKind::NotFound.into()).is_err());
        assert_eq!(tries.get(), 1);
    }

    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn a_file_that_looks_foreign_for_a_moment_stops_nobody() {
        let (_dir, data) = open_folder();
        let ours = data.join("scripts/a.rhai");
        for goes in [false, true] {
            open_up(&data);
            give_away(&ours);
            thread::scope(|scope| {
                scope.spawn(|| {
                    thread::sleep(Duration::from_millis(30));
                    if goes {
                        fs::remove_file(&ours).unwrap();
                    } else {
                        volume::make_private(&ours).unwrap();
                        #[cfg(unix)]
                        std::os::unix::fs::chown(&ours, Some(0), None).unwrap();
                    }
                });
                assert_eq!(prepare(&data).unwrap().as_deref(), Some(CLOSED));
            });
        }
        // Also at the short look of every start.
        fs::write(&ours, "").unwrap();
        volume::make_private(&ours).unwrap();
        give_away(&ours);
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(30));
                fs::remove_file(&ours).unwrap();
            });
            assert_eq!(prepare(&data).unwrap(), None);
        });
    }

    #[test]
    fn a_folder_that_is_gone_by_now_is_empty_and_other_errors_name_theirs() {
        let (_dir, data) = open_folder();
        assert!(list(&data, &data.join("gone")).unwrap().is_empty());
        let gone = data.join("gone");
        let error = list(&gone, &gone).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(error.to_string().contains("gone"), "{error}");
        assert_eq!(list(&data, &data).unwrap().len(), 2);
    }

    // The history itself can be the file that does not let itself be closed.
    #[test]
    fn nobody_is_told_to_delete_their_history() {
        let history = Path::new("/data").join(HISTORY);
        let locked = not_closed(&history, io::ErrorKind::PermissionDenied.into());
        for told in [locked, foreign_folder()].map(|error| error.to_string()) {
            assert!(!told.contains("delete"), "{told}");
            assert!(told.contains("Make your account") || told.contains("make your account"));
        }
    }

    #[test]
    fn a_start_that_ended_halfway_is_made_up_for() {
        let (_dir, data) = open_folder();
        prepare(&data).unwrap();
        fs::write(data.join(UNCHECKED), "").unwrap();
        open_up(&data.join("scripts"));
        assert_eq!(prepare(&data).unwrap().as_deref(), Some(CLOSED));
        assert_eq!(of(&data.join("scripts")), Access::Private);
        assert_eq!(names(&data), [HISTORY, "scripts"]);
    }

    // Another account could remove the mark until the folder is closed, and then no later start
    // would look for its files.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn a_mark_that_is_taken_away_comes_back() {
        let (_dir, data) = open_folder();
        fs::create_dir(data.join("other")).unwrap();
        let theirs = data.join("other/theirs");
        fs::write(&theirs, "").unwrap();
        give_away(&theirs);
        let refused = prepare_as(&data, false, |dir| {
            fs::remove_file(dir.join(UNCHECKED)).unwrap();
            close(dir)
        });
        assert!(refused.is_err());
        let refused = prepare(&data).unwrap_err().to_string();
        assert!(refused.contains("theirs"), "{refused}");
    }

    #[test]
    fn a_drive_that_forgets_permissions_is_used_with_a_word() {
        let (_dir, data) = open_folder();
        for _ in 0..2 {
            let open = prepare_as(&data, false, |_| Ok(())).unwrap();
            assert_eq!(open, Some(OpenFolder::Drive));
            let told = in_words(open).unwrap();
            assert!(
                told.starts_with(OPEN) && told.contains("cannot keep files private"),
                "{told}"
            );
        }
    }

    // An administrator made the folder, and everybody may write there but not change its rules.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn a_folder_that_cannot_be_closed_is_used_only_without_files_of_others() {
        let refuse = |_: &Path| Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
        let (_dir, data) = open_folder();
        for _ in 0..2 {
            let open = prepare_as(&data, false, refuse).unwrap();
            assert!(matches!(open, Some(OpenFolder::NotClosed(_))));
            let told = in_words(open).unwrap();
            assert!(
                told.starts_with(OPEN) && told.contains("with everything in it"),
                "{told}"
            );
        }
        assert_eq!(of(&data.join(HISTORY)), Access::Open);
        // This happens at every start, so only the places with few files are looked at.
        fs::create_dir(data.join("received")).unwrap();
        let received = data.join("received/theirs");
        fs::write(&received, "").unwrap();
        let script = data.join("scripts/a.rhai");
        give_away(&received);
        assert!(prepare_as(&data, false, refuse).unwrap().is_some());
        give_away(&script);
        for _ in 0..2 {
            let refused = prepare_as(&data, false, refuse).unwrap_err().to_string();
            let theirs = "a.rhai in the data folder belongs to another account";
            assert!(refused.contains(theirs), "{refused}");
        }
    }

    // The first ones are real drives of this computer, so do not hand them to `prepare`.
    #[test]
    fn a_whole_drive_is_told_apart_under_any_name() {
        let dir = tempfile::tempdir().unwrap();
        let place = resolve(dir.path()).unwrap();
        let root = place.ancestors().last().unwrap();
        assert!(is_whole_drive(root).unwrap());
        assert!(!is_whole_drive(&place).unwrap());

        // Nothing can be deleted in this one.
        #[cfg(target_os = "linux")]
        let root = Path::new("/proc");
        let at = dir.path().join("link");
        link(root, &at);
        let place = resolve(&at);
        remove_link(&at);
        assert!(is_whole_drive(&place.unwrap()).unwrap());

        #[cfg(target_os = "macos")]
        for owners in ["on", "off"] {
            let drive = crate::peers::tests::Image::new("APFS", owners);
            let refused = prepare(&drive.path()).unwrap_err().to_string();
            assert!(refused.contains("whole drive"), "{refused}");
        }
    }

    // `HOARDLING_DATA` can name a folder that a family shares.
    #[test]
    fn a_shared_folder_with_other_files_is_refused_and_stays_shared() {
        let dir = tempfile::tempdir().unwrap();
        open_up(dir.path());
        fs::write(dir.path().join("holiday.jpg"), "sea").unwrap();
        let refused = prepare(dir.path()).unwrap_err().to_string();
        assert!(refused.contains("holds other files"), "{refused}");
        assert_eq!(of(dir.path()), Access::Open);
        assert_eq!(names(dir.path()), ["holiday.jpg"]);
    }

    #[test]
    fn a_link_to_the_folder_is_followed() {
        let (dir, data) = open_folder();
        let at = dir.path().join("link");
        link(&data, &at);
        assert_eq!(prepare(&at).unwrap().as_deref(), Some(CLOSED));
        assert_eq!(of(&data), Access::Private);
        for lends_rights in [false, true] {
            let place = make(&at, lends_rights).unwrap();
            assert_eq!(place, resolve(&data).unwrap());
        }
    }

    // A program with fewer rights could make an elevated Hoardling write to a protected place.
    #[test]
    fn a_link_that_changes_after_the_start_is_not_followed() {
        use crate::{peers::Peers, settings::Settings};
        let dir = tempfile::tempdir().unwrap();
        let (data, other) = (dir.path().join("data"), dir.path().join("other"));
        let at = dir.path().join("link");
        prepare(&data).unwrap();
        fs::create_dir(&other).unwrap();
        link(&data, &at);
        let (_claim, place, _) = crate::instance::claim(&at).unwrap();
        remove_link(&at);
        link(&other, &at);

        let mut loaded = Settings::load(&place);
        loaded.settings.max_clips = Some(5);
        loaded.save(&place).unwrap();
        Peers::load(&place, Some(&[]))
            .unwrap()
            .save(&place)
            .unwrap();
        assert!(names(&other).is_empty());
        let names = names(&data);
        for name in ["settings.toml", "sync.key", "peers.toml"] {
            assert!(names.iter().any(|found| found == name), "{name}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_path_is_one_that_other_programs_understand() {
        let dir = tempfile::tempdir().unwrap();
        let (data, at) = (dir.path().join("data"), dir.path().join("link"));
        fs::create_dir(&data).unwrap();
        link(&data, &at);
        let place = resolve(&at).unwrap();
        assert!(!place.to_str().unwrap().starts_with(r"\\"), "{place:?}");
        assert_eq!(place.canonicalize().unwrap(), data.canonicalize().unwrap());
        // Without the start of the long form this would be the folder `dot`.
        let odd = data.canonicalize().unwrap().join("dot.");
        fs::create_dir(&odd).unwrap();
        assert_eq!(resolve(&odd).unwrap(), odd);
    }

    // The person may keep the scripts elsewhere, also in a folder that others use.
    #[test]
    #[cfg_attr(target_os = "macos", ignore = "needs root, see macos.yml")]
    fn a_link_in_the_folder_is_kept_and_not_followed() {
        let (dir, data) = open_folder();
        let other = dir.path().join("other");
        fs::create_dir(&other).unwrap();
        open_up(&other);
        fs::write(other.join("ours"), "x").unwrap();
        fs::write(other.join("theirs"), "x").unwrap();
        give_away(&other.join("theirs"));
        link(&other, &data.join("themes"));
        assert_eq!(prepare(&data).unwrap().as_deref(), Some(CLOSED));
        assert_eq!(of(&other), Access::Open);
        assert_eq!(of(&other.join("ours")), Access::Open);
        assert!(data.join("themes/theirs").exists());
    }

    #[test]
    fn an_open_folder_is_refused_as_administrator() {
        let (_dir, data) = open_folder();
        let refused = prepare_elevated(&data).unwrap_err().to_string();
        assert_eq!(refused, ELEVATED);
        assert_eq!(of(&data), Access::Open);
        assert_eq!(names(&data), [HISTORY, "scripts"]);
        prepare(&data).unwrap();
        assert_eq!(prepare_elevated(&data).unwrap(), None);
    }

    #[test]
    fn many_starts_at_once_all_go_well() {
        for _ in 0..20 {
            let (_dir, data) = open_folder();
            std::thread::scope(|scope| {
                let starts: Vec<_> = (0..8).map(|_| scope.spawn(|| prepare(&data))).collect();
                for start in starts {
                    start.join().unwrap().unwrap();
                }
            });
            assert_eq!(names(&data), [HISTORY, "scripts"]);
        }
    }

    // One start closes the folder and goes on to put its own files there, while another one has
    // just seen that it was open.
    #[test]
    fn many_first_starts_at_once_all_go_well() {
        for _ in 0..100 {
            let dir = tempfile::tempdir().unwrap();
            open_up(dir.path());
            let gate = std::sync::Barrier::new(8);
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| {
                        gate.wait();
                        prepare(dir.path()).unwrap();
                        fs::create_dir_all(dir.path().join("run")).unwrap();
                    });
                }
            });
            assert_eq!(names(dir.path()), ["run"]);
        }
    }

    #[test]
    fn a_file_in_its_place_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("data");
        fs::write(&file, "").unwrap();
        assert!(prepare(&file).is_err());
        assert!(prepare(&file.join("inner")).is_err());
    }

    #[test]
    fn a_claim_closes_the_folder_and_says_so() {
        assert!(
            !volume::lends_rights(),
            "run it without administrator rights"
        );
        let (_dir, data) = open_folder();
        let (_first, _, notice) = crate::instance::claim(&data).unwrap();
        assert_eq!(notice, Some(OpenFolder::WasOpen));
        assert_eq!(of(&data), Access::Private);
        let (_second, _, notice) = crate::instance::claim(&data).unwrap();
        assert_eq!(notice, None);
    }

    // It is used all the same: a stick is what the portable copy is for.
    #[cfg(any(windows, target_os = "macos"))]
    fn check_used_with_a_word(dir: &Path) {
        use crate::settings::Settings;
        let data = dir.join("data");
        for _ in 0..2 {
            let told = prepare(&data).unwrap().unwrap();
            assert!(
                told.starts_with(OPEN) && told.contains("cannot keep files private"),
                "{told}"
            );
        }
        let mut loaded = Settings::load(&data);
        loaded.settings.max_clips = Some(5);
        loaded.save(&data).unwrap();
        assert_eq!(names(&data), ["settings.toml"]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_drive_that_ignores_owners_is_used_with_a_word() {
        check_used_with_a_word(&crate::peers::tests::Image::new("ExFAT", "off").path());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs a drive with exFAT, and its path in HOARDLING_EXFAT"]
    fn a_drive_without_access_lists_is_used_with_a_word() {
        let drive = std::env::var("HOARDLING_EXFAT").unwrap();
        check_used_with_a_word(tempfile::tempdir_in(drive).unwrap().path());
    }

    /// Does `work` as the account in HOARDLING_OTHER, written as name:password.
    #[cfg(windows)]
    fn as_another<T>(work: impl FnOnce() -> T) -> T {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Security::{
            ImpersonateLoggedOnUser, LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT,
            LogonUserW, RevertToSelf,
        };
        use windows::core::{HSTRING, w};
        let account = std::env::var("HOARDLING_OTHER").unwrap();
        let (name, password) = account.split_once(':').unwrap();
        let (name, password) = (HSTRING::from(name), HSTRING::from(password));
        let mut token = HANDLE::default();
        // SAFETY: the texts outlive the call, and the new token has no other owner.
        let _token = unsafe {
            let how = (LOGON32_LOGON_INTERACTIVE, LOGON32_PROVIDER_DEFAULT);
            LogonUserW(&name, w!("."), &password, how.0, how.1, &mut token).unwrap();
            OwnedHandle::from_raw_handle(token.0)
        };
        // SAFETY: the token is open.
        unsafe { ImpersonateLoggedOnUser(token) }.unwrap();
        let result = work();
        // SAFETY: takes nothing.
        unsafe { RevertToSelf() }.unwrap();
        result
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "needs a second account, as name:password in HOARDLING_OTHER"]
    fn another_account_is_kept_out() {
        let (dir, data) = open_folder();
        open_up(dir.path());
        let (history, script) = (data.join(HISTORY), data.join("scripts/a.rhai"));
        assert_eq!(as_another(|| fs::read(&history)).unwrap(), b"clips");
        assert_eq!(prepare(&data).unwrap().as_deref(), Some(CLOSED));
        let new = dir.path().join("new");
        prepare(&new).unwrap();
        fs::write(new.join(HISTORY), "clips").unwrap();
        let denied = as_another(|| {
            [
                fs::read(&history).map(drop),
                fs::write(&script, "theirs"),
                fs::write(data.join("scripts/b.rhai"), "theirs"),
                fs::read_dir(&data).map(drop),
                fs::remove_file(&history),
                fs::read(new.join(HISTORY)).map(drop),
                fs::write(new.join("settings.toml"), "theirs"),
            ]
        });
        for (n, result) in denied.into_iter().enumerate() {
            let kind = result.unwrap_err().kind();
            assert_eq!(kind, io::ErrorKind::PermissionDenied, "{n}");
        }
        // It starts the same portable copy.
        for closed in [&data, &new] {
            let refused = as_another(|| prepare(closed)).unwrap_err().to_string();
            assert!(refused.contains("belongs to another account"), "{refused}");
        }

        // It was there first, and lets everyone in.
        let theirs = dir.path().join("theirs");
        as_another(|| {
            fs::create_dir(&theirs).unwrap();
            fs::write(theirs.join("settings.toml"), "scripts = true").unwrap();
        });
        let refused = prepare(&theirs).unwrap_err().to_string();
        assert!(refused.contains("belongs to another account"), "{refused}");

        // It put a script into ours.
        let (_dir, data) = open_folder();
        let script = data.join("scripts/theirs.rhai");
        as_another(|| fs::write(&script, "theirs")).unwrap();
        let refused = prepare(&data).unwrap_err().to_string();
        assert!(refused.contains("theirs.rhai"), "{refused}");
    }

    #[test]
    #[ignore = "measures, and makes 50,000 files"]
    fn how_long_a_start_takes() {
        use std::time::Instant;
        let (_dir, data) = open_folder();
        // Not in `scripts`, which every start on Windows looks through.
        fs::create_dir(data.join("received")).unwrap();
        for n in 0..50_000 {
            fs::write(data.join(format!("received/{n}")), "x").unwrap();
        }
        let start = Instant::now();
        prepare(&data).unwrap();
        println!("closing a folder with 50,000 files: {:?}", start.elapsed());
        let start = Instant::now();
        for _ in 0..1000 {
            prepare(&data).unwrap();
        }
        println!("a start after that: {:?}", start.elapsed() / 1000);
        let usual = tempfile::tempdir().unwrap();
        let start = Instant::now();
        for _ in 0..1000 {
            prepare(usual.path()).unwrap();
        }
        println!("a start in the profile: {:?}", start.elapsed() / 1000);
        let start = Instant::now();
        for _ in 0..1000 {
            fs::create_dir_all(usual.path()).unwrap();
        }
        println!(
            "only creating the folder, as before: {:?}",
            start.elapsed() / 1000
        );
    }
}
