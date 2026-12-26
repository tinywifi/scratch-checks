use crate::Error;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::path::PathBuf;

/// Opens the folder of this file in Explorer or in the Finder and marks the file there. If the
/// file is gone, that happens to the nearest folder above it that is still there. The path has to
/// be a full one. The system gets it as a path and never as a command, so nothing is started by it.
///
/// Call it on the thread of the window. It can block on a drive that does not answer, unless
/// `nearest` has just found the place on another thread. A copy with administrator rights opens
/// nothing, because it would lend them to what it opens.
pub fn mark(path: &Path) -> Result<(), Error> {
    let path = nearest(path)?;
    #[cfg(target_os = "macos")]
    use crate::macos::open::mark;
    #[cfg(windows)]
    use crate::windows::open::mark;
    // Development builds open nothing, and say so.
    #[cfg(not(any(windows, target_os = "macos")))]
    let mark = |_: &Path| Err(cannot_open("this system has no Explorer and no Finder"));
    mark(path)
}

/// The folder where the person's downloads go.
#[cfg(windows)]
pub use crate::windows::open::downloads;

/// The folder where the person's downloads go. The Finder shows it under another name in other
/// languages.
#[cfg(target_os = "macos")]
pub fn downloads() -> Result<PathBuf, Error> {
    let home = std::env::home_dir().filter(|home| home.is_absolute());
    let home = home.ok_or_else(|| Error::Os("nobody knows the home folder".into()))?;
    Ok(home.join("Downloads"))
}

/// The place that `mark` would mark. It asks the disk, which can take long.
pub fn nearest(path: &Path) -> Result<&Path, Error> {
    if !path.is_absolute() {
        return Err(cannot_open("the path is not a full one"));
    }
    let there = path.ancestors().find(|place| place.exists());
    there.ok_or_else(|| cannot_open("nothing is left of the path"))
}

/// The reason must not hold the path, since it can name the person.
pub(crate) fn cannot_open(reason: impl std::fmt::Display) -> Error {
    Error::Os(format!("cannot open the folder: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_file_that_is_gone_gives_the_nearest_folder() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("log.txt");
        fs::write(&file, "").unwrap();
        assert_eq!(nearest(&file).unwrap(), file);
        fs::remove_file(&file).unwrap();
        assert_eq!(nearest(&file).unwrap(), dir.path());
        assert_eq!(nearest(&dir.path().join("a/b/c")).unwrap(), dir.path());
    }

    // It would be looked for in the folder that the program was started in.
    #[test]
    fn only_a_full_path_is_opened() {
        for path in ["", "Cargo.toml", "src/lib.rs"] {
            assert!(nearest(Path::new(path)).is_err(), "{path}");
        }
    }

    // The runners of GitHub have these rights.
    #[cfg(windows)]
    #[test]
    fn an_administrator_copy_opens_no_folder() {
        if crate::windows::elevate::is_elevated() {
            let dir = tempfile::tempdir().unwrap();
            assert!(mark(dir.path()).is_err());
        }
    }

    // Look at the screen: the file is marked, and its name did not become anything else.
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    #[ignore = "opens a window of the system"]
    fn a_file_is_marked() {
        let dir = tempfile::tempdir().unwrap().keep();
        let file = dir.join("a & b, %TEMP% ü.txt");
        fs::write(&file, "").unwrap();
        mark(&file).unwrap();
    }
}
