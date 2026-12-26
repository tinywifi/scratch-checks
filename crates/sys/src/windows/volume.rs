use super::elevate::{our_account, user_id};
use crate::volume::{Access, Links, NotPrivate};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Component, Path, Prefix};
use windows::Wdk::Storage::FileSystem::{FileFsDeviceInformation, NtQueryVolumeInformationFile};
use windows::Wdk::System::SystemServices::{FILE_FS_DEVICE_INFORMATION, FILE_REMOTE_DEVICE};
use windows::Win32::Foundation::{GENERIC_WRITE, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetSecurityDescriptorDacl,
    GetSecurityDescriptorOwner, IsWellKnownSid, OWNER_SECURITY_INFORMATION,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    TOKEN_USER, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CREATE_NEW, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetDriveTypeW, GetFileInformationByHandle, GetVolumeInformationByHandleW,
    GetVolumePathNameW, READ_CONTROL,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::Win32::System::SystemServices::{
    ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE, FILE_PERSISTENT_ACLS,
};
use windows::core::{BOOL, HSTRING, PCWSTR};

pub(crate) fn on_network(path: &Path) -> io::Result<bool> {
    // The name says enough, and a server that is off can take long to not answer.
    if names_a_share(path) {
        return Ok(true);
    }
    let file = open(path)?;
    let mut status = IO_STATUS_BLOCK::default();
    let mut device = FILE_FS_DEVICE_INFORMATION::default();
    // SAFETY: the handle is open, both structs outlive the call, and the size
    // is that of `device`.
    unsafe {
        NtQueryVolumeInformationFile(
            HANDLE(file.as_raw_handle()),
            &mut status,
            (&raw mut device).cast(),
            size_of_val(&device) as u32,
            FileFsDeviceInformation,
        )
    }
    .ok()?;
    Ok(device.Characteristics & FILE_REMOTE_DEVICE != 0)
}

/// Asks the open folder and not `GetVolumePathNameW`. By its documentation that one
/// takes a relative path to be on the boot drive, and it does not mention links.
pub(crate) fn keeps_owners(path: &Path) -> io::Result<bool> {
    let folder = open(path)?;
    let mut flags = 0;
    // SAFETY: the handle is open, and `flags` outlives the call.
    unsafe {
        let folder = HANDLE(folder.as_raw_handle());
        GetVolumeInformationByHandleW(folder, None, None, None, Some(&mut flags), None)?;
    }
    Ok(flags & FILE_PERSISTENT_ACLS != 0)
}

/// Opening follows links, substituted drives and connected ones alike.
fn open(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(0)
        // Without the flag a folder cannot be opened.
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
}

pub(crate) fn on_removable(path: &Path) -> io::Result<bool> {
    // Follows links and substituted drives to the volume that holds the files.
    let path: Vec<u16> = path
        .canonicalize()?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // The root is never longer than the path it was taken from.
    let mut root = vec![0u16; path.len() + 1];
    // SAFETY: `path` ends in a zero and `root` outlives both calls.
    let kind = unsafe {
        GetVolumePathNameW(PCWSTR(path.as_ptr()), &mut root)?;
        GetDriveTypeW(PCWSTR(root.as_ptr()))
    };
    removable(kind)
}

// The numbers are those of the `DRIVE_` constants. 0 is unknown and 1 is a
// root without a volume.
fn removable(kind: u32) -> io::Result<bool> {
    match kind {
        // Removable and CD-ROM.
        2 | 5 => Ok(true),
        // Fixed, remote and RAM disk.
        3 | 4 | 6 => Ok(false),
        _ => Err(io::Error::other(
            "Windows cannot tell what kind of drive it is",
        )),
    }
}

/// Rules for who can open something. Windows allocated them.
struct Rules(PSECURITY_DESCRIPTOR);

impl Rules {
    /// The user may do everything and nobody else anything. What is made in a folder later gets
    /// the same. They name the owner, or an elevated process would give it to all administrators.
    fn only_us(folder: bool) -> io::Result<Rules> {
        let user = user_id()?;
        let passed_on = if folder { "OICI" } else { "" };
        let text = HSTRING::from(format!("O:{user}D:P(A;{passed_on};FA;;;{user})"));
        let mut rules = Rules(PSECURITY_DESCRIPTOR::default());
        // SAFETY: the text and `rules` outlive the call.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &text,
                SDDL_REVISION_1,
                &mut rules.0,
                None,
            )?;
        }
        Ok(rules)
    }

    /// For something new, which has them from the start. They must not outlive the rules.
    fn for_new(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}

impl Drop for Rules {
    fn drop(&mut self) {
        // SAFETY: Windows allocated them for us, or they are null, and they are freed once.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

/// Windows refuses a long path without this start. Rust's own functions add it as well, and like
/// them it leaves short paths alone. A folder must leave room for a short name in it.
fn long(path: &Path) -> io::Result<HSTRING> {
    let full = std::path::absolute(path)?;
    let on_drive = matches!(full.components().next(),
        Some(Component::Prefix(start)) if matches!(start.kind(), Prefix::Disk(_)));
    if !on_drive || full.as_os_str().encode_wide().count() < 248 {
        return Ok(HSTRING::from(path));
    }
    let mut long = OsString::from(r"\\?\");
    long.push(full);
    Ok(HSTRING::from(long.as_os_str()))
}

pub(crate) fn close(path: &Path) -> Result<(), NotPrivate> {
    let rules = Rules::only_us(path.is_dir())?;
    let path = long(path)?;
    let mut owner = PSID::default();
    let mut list = std::ptr::null_mut();
    let (mut present, mut unused) = (BOOL::default(), BOOL::default());
    // SAFETY: the owner and the list are part of `rules`, which outlives their last use, and
    // `only_us` has put both in.
    let closed = unsafe {
        GetSecurityDescriptorOwner(rules.0, &mut owner, &mut unused)
            .and_then(|()| GetSecurityDescriptorDacl(rules.0, &mut present, &mut list, &mut unused))
            .and_then(|()| {
                // Unlike `SetFileSecurityW`, it hands the list down to what is in a folder.
                let what = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
                SetNamedSecurityInfoW(&path, SE_FILE_OBJECT, what, None, None, Some(list), None)
                    .ok()
            })
            .and_then(|()| {
                // Second, because it may be the new list that allows this. The old owner could
                // change the list again.
                let what = OWNER_SECURITY_INFORMATION;
                SetNamedSecurityInfoW(&path, SE_FILE_OBJECT, what, Some(owner), None, None, None)
                    .ok()
            })
    };
    closed.map_err(|e| NotPrivate::Os(e.into()))
}

pub(crate) fn create_closed_dir(path: &Path) -> io::Result<()> {
    let rules = Rules::only_us(true)?;
    // SAFETY: the path and the rules outlive the call.
    unsafe { CreateDirectoryW(&long(path)?, Some(&rules.for_new()))? };
    Ok(())
}

pub(crate) fn create_closed_file(path: &Path) -> io::Result<File> {
    let rules = Rules::only_us(false)?;
    // SAFETY: the path and the rules outlive the call, and the new handle has no other owner.
    unsafe {
        let file = CreateFileW(
            &long(path)?,
            GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            Some(&rules.for_new()),
            // Does not follow a link that someone put there.
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )?;
        Ok(File::from_raw_handle(file.0))
    }
}

/// The numbers of the drive and of the file on it. No two files have the same at one time.
pub(crate) fn number_of(file: &File) -> io::Result<(u32, u32, u32)> {
    let mut about = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open, and `about` outlives the call.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut about)? };
    let (high, low) = (about.nFileIndexHigh, about.nFileIndexLow);
    Ok((about.dwVolumeSerialNumber, high, low))
}

/// Of the link itself, if there is one.
pub(crate) fn number_at(path: &Path) -> io::Result<(u32, u32, u32)> {
    let how = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT;
    let mut options = OpenOptions::new();
    number_of(&options.access_mode(0).custom_flags(how.0).open(path)?)
}

pub(crate) fn who_can_open(path: &Path, links: Links) -> io::Result<Access> {
    let mut how = FILE_FLAG_BACKUP_SEMANTICS;
    if links == Links::Refuse {
        how |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    let mut options = OpenOptions::new();
    let opened = options
        .access_mode(READ_CONTROL.0)
        .custom_flags(how.0)
        .open(path);
    match opened {
        // An owner may always look at the rules.
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Ok(Access::Foreign),
        file => who_can_open_file(&file?),
    }
}

/// The file has to be open for writing or for `READ_CONTROL`, which is part of that.
pub(crate) fn who_can_open_file(file: &File) -> io::Result<Access> {
    let us = our_account()?;
    let mut rules = Rules(PSECURITY_DESCRIPTOR::default());
    let mut owner = PSID::default();
    let mut list = std::ptr::null_mut();
    // SAFETY: the handle is open. The owner and the list are part of `rules`, and our own id is
    // part of `us`, which begins with a `TOKEN_USER`. All of them outlive their use. `GetAce`
    // gives entries of the list only, and both kinds that are looked at begin like
    // `ACCESS_ALLOWED_ACE`, with the id at the end.
    unsafe {
        GetSecurityInfo(
            HANDLE(file.as_raw_handle()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut list),
            None,
            Some(&mut rules.0),
        )
        .ok()?;
        let us = (*us.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let is_other = |id: PSID| {
            EqualSid(id, us).is_err()
                && !IsWellKnownSid(id, WinLocalSystemSid).as_bool()
                && !IsWellKnownSid(id, WinBuiltinAdministratorsSid).as_bool()
        };
        if owner.is_invalid() || is_other(owner) {
            return Ok(Access::Foreign);
        }
        // Without a list everyone may do everything.
        if list.is_null() {
            return Ok(Access::Open);
        }
        for n in 0..u32::from((*list).AceCount) {
            let mut entry = std::ptr::null_mut();
            GetAce(list, n, &mut entry)?;
            let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
            let id = PSID((&raw mut (*entry).SidStart).cast());
            match u32::from((*entry).Header.AceType) {
                ACCESS_DENIED_ACE_TYPE => {}
                ACCESS_ALLOWED_ACE_TYPE if !is_other(id) => {}
                _ => return Ok(Access::Open),
            }
        }
    }
    Ok(Access::Private)
}

pub(crate) fn names_a_share(path: &Path) -> bool {
    matches!(
        path.components().next(),
        Some(Component::Prefix(prefix))
            if matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    )
}

#[cfg(test)]
mod tests {
    use super::removable;
    use crate::volume::{NotPrivate, create_private_file, is_remote, is_removable, make_private};
    use std::os::windows::fs::symlink_dir;
    use std::path::Path;
    use std::process::Command;

    // Every Windows shares its system drive with its own administrators.
    const SHARE: &str = r"\\localhost\C$";

    #[test]
    fn unc_path_is_remote() {
        for path in [
            SHARE,
            r"\\localhost\C$\Windows",
            r"\\?\UNC\localhost\C$\Windows",
            "//localhost/C$/Windows",
            r"\\no-such-server.invalid\share\folder",
        ] {
            assert!(is_remote(Path::new(path)).unwrap(), "{path}");
        }
    }

    #[test]
    fn only_drives_that_can_be_taken_out_are_removable() {
        for (kind, want) in [(2, true), (5, true), (3, false), (4, false), (6, false)] {
            assert_eq!(removable(kind).unwrap(), want, "{kind}");
        }
        for unknown in [0, 1, 7] {
            assert!(removable(unknown).is_err(), "{unknown}");
        }
    }

    #[test]
    fn a_share_is_not_a_removable_drive() {
        assert!(!is_removable(Path::new(SHARE)).unwrap());
        assert!(!is_removable(Path::new(r"C:\Windows")).unwrap());
    }

    // There the user may have another id, and rules with the one from here would keep them out.
    #[test]
    fn rules_from_here_are_not_set_on_a_share() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().canonicalize().unwrap();
        let here = here.to_str().unwrap().strip_prefix(r"\\?\C:").unwrap();
        let shared = Path::new(SHARE).join(here.trim_start_matches('\\'));
        let refused = create_private_file(&shared.join("new"));
        assert!(matches!(refused, Err(NotPrivate::Drive)), "{refused:?}");
        assert!(!dir.path().join("new").exists());

        let old = shared.join("old");
        std::fs::write(&old, "x").unwrap();
        let refused = make_private(&old);
        assert!(matches!(refused, Err(NotPrivate::Drive)), "{refused:?}");
        assert_eq!(std::fs::read(&old).unwrap(), b"x");
    }

    #[test]
    fn a_link_to_a_share_is_remote() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        symlink_dir(SHARE, &link).unwrap();
        assert!(link.join("Windows").is_dir(), "the share does not answer");

        assert!(is_remote(&link).unwrap());
        assert!(is_remote(&link.join("Windows")).unwrap());
        assert!(is_remote(&link.join("not made yet").join("history.db")).unwrap());
        assert!(!is_remote(dir.path()).unwrap());
    }

    #[test]
    fn a_link_to_a_lost_share_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        symlink_dir(r"\\localhost\no such share", &link).unwrap();
        assert!(is_remote(&link.join("history.db")).is_err());
    }

    #[test]
    fn a_letter_for_a_share_is_remote() {
        struct Connected;
        impl Drop for Connected {
            fn drop(&mut self) {
                net_use(&["Q:", "/delete", "/yes"]);
            }
        }
        fn net_use(args: &[&str]) -> bool {
            let output = Command::new("net").arg("use").args(args).output().unwrap();
            output.status.success()
        }

        assert!(!Path::new(r"Q:\").exists(), "Q: is taken");
        assert!(is_remote(Path::new(r"Q:\Windows")).is_err());
        assert!(net_use(&["Q:", SHARE, "/persistent:no"]));
        let _connected = Connected;
        assert!(is_remote(Path::new(r"Q:\")).unwrap());
        assert!(is_remote(Path::new(r"Q:\Windows")).unwrap());
        assert!(is_remote(Path::new(r"Q:\not made yet\history.db")).unwrap());
    }
}
