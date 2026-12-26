use std::ffi::CString;
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

// From sys/mount.h. The libc crate does not have it.
const MNT_REMOVABLE: u32 = 0x0000_0200;

pub(crate) fn on_network(path: &Path) -> io::Result<bool> {
    Ok(flags(path)? & libc::MNT_LOCAL as u32 == 0)
}

/// With "Ignore ownership on this volume" every file belongs to whoever looks at it.
/// macOS turns that on for external drives, whatever their format is.
pub(crate) fn keeps_owners(path: &Path) -> io::Result<bool> {
    Ok(flags(path)? & libc::MNT_IGNORE_OWNERSHIP as u32 == 0)
}

pub(crate) fn on_removable(path: &Path) -> io::Result<bool> {
    Ok(flags(path)? & MNT_REMOVABLE != 0)
}

pub(crate) fn is_read_only(path: &Path) -> io::Result<bool> {
    Ok(flags(path)? & libc::MNT_RDONLY as u32 != 0)
}

fn flags(path: &Path) -> io::Result<u32> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut volume = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the path ends in a zero, and `volume` is read only once the call
    // has filled it.
    unsafe {
        if libc::statfs(path.as_ptr(), volume.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(volume.assume_init().f_flags)
    }
}

#[cfg(test)]
mod tests {
    use super::flags;
    use crate::volume::{is_remote, is_removable, keeps_private};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    struct Attached(PathBuf);

    impl Drop for Attached {
        fn drop(&mut self) {
            hdiutil(&["detach".as_ref(), self.0.as_ref(), "-force".as_ref()]);
        }
    }

    fn hdiutil(args: &[&std::ffi::OsStr]) {
        let status = Command::new("/usr/bin/hdiutil")
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "hdiutil {args:?}");
    }

    #[test]
    fn the_system_volume_is_not_removable() {
        assert!(!is_removable(Path::new("/")).unwrap());
    }

    // A disk image is the only drive a runner can put in.
    #[test]
    fn an_attached_image_answers() {
        let dir = tempfile::tempdir().unwrap();
        let (image, mount) = (dir.path().join("t.dmg"), dir.path().join("mount"));
        std::fs::create_dir(&mount).unwrap();
        hdiutil(&[
            "create".as_ref(),
            "-size".as_ref(),
            "2m".as_ref(),
            "-fs".as_ref(),
            "HFS+".as_ref(),
            image.as_ref(),
        ]);
        hdiutil(&[
            "attach".as_ref(),
            "-nobrowse".as_ref(),
            "-mountpoint".as_ref(),
            mount.as_ref(),
            image.as_ref(),
        ]);
        let _attached = Attached(mount.clone());
        let removable = is_removable(&mount).unwrap();
        let flags = flags(&mount).unwrap();
        assert!(removable, "disk image: flags {flags:#010x}");
    }

    // The map of network home folders is mounted on every Mac and is not local,
    // so there is one of each kind without a server.
    #[test]
    fn agrees_with_the_list_of_mounts() {
        let output = Command::new("/sbin/mount").output().unwrap();
        let list = String::from_utf8(output.stdout).unwrap();
        let mut remote = 0;
        for line in list.lines() {
            let (what, options) = line.rsplit_once(" (").unwrap();
            let (_, place) = what.split_once(" on ").unwrap();
            let local = options
                .trim_end_matches(')')
                .split(", ")
                .any(|option| option == "local");
            assert_eq!(is_remote(Path::new(place)).unwrap(), !local, "{line}");
            let owners = !options.contains("noowners");
            assert_eq!(keeps_private(Path::new(place)).unwrap(), owners, "{line}");
            remote += usize::from(!local);
        }
        assert!(remote > 0, "nothing remote in:\n{list}");
    }
}
