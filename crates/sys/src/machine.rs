//! What tells this computer from others.

/// A stable id. It identifies the machine, so only a hash of it may be stored or shown. `None` when
/// the system does not give one.
#[cfg(windows)]
pub fn id() -> Option<String> {
    use windows::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RRF_SUBKEY_WOW6464KEY, RegGetValueW,
    };
    use windows::core::w;

    let mut buffer = [0u16; 128];
    let mut size = size_of_val(&buffer) as u32;
    // SAFETY: `size` is the length of the buffer in bytes.
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Cryptography"),
            w!("MachineGuid"),
            // A 32-bit program would otherwise look in a view that has no such value.
            RRF_RT_REG_SZ | RRF_SUBKEY_WOW6464KEY,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    }
    .ok()
    .ok()?;
    let length = buffer.iter().position(|&c| c == 0)?;
    Some(String::from_utf16_lossy(&buffer[..length])).filter(|id| !id.is_empty())
}

/// `None` when the system does not give one.
#[cfg(target_os = "macos")]
pub fn id() -> Option<String> {
    let mut uuid = [0u8; 16];
    let wait = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    // SAFETY: the buffer has the 16 bytes of a uuid_t.
    let failed = unsafe { libc::gethostuuid(uuid.as_mut_ptr(), &wait) } != 0;
    (!failed).then(|| uuid.iter().map(|b| format!("{b:02x}")).collect())
}

/// `None` when the system does not give one.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn id() -> Option<String> {
    let text = std::fs::read_to_string("/etc/machine-id").ok()?;
    Some(text.trim().to_string()).filter(|id| !id.is_empty())
}

/// The name that people gave this computer, in the form in which another machine takes it when the
/// two are paired: one line of at most 128 bytes, and never empty.
pub fn computer_name() -> String {
    usable(&given_name().unwrap_or_default())
}

fn usable(name: &str) -> String {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let name = name.trim();
    match name[..name.floor_char_boundary(128)].trim_end() {
        "" => "Computer".to_string(),
        name => name.to_string(),
    }
}

#[cfg(windows)]
fn given_name() -> Option<String> {
    use windows::Win32::System::SystemInformation::{
        ComputerNamePhysicalDnsHostname, GetComputerNameExW,
    };
    use windows::core::PWSTR;

    let mut buffer = [0u16; 256];
    let mut size = buffer.len() as u32;
    let start = Some(PWSTR(buffer.as_mut_ptr()));
    // The other name that Windows has ends after 15 letters.
    // SAFETY: `size` is the length of the buffer in characters.
    unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, start, &mut size) }.ok()?;
    Some(String::from_utf16_lossy(buffer.get(..size as usize)?))
}

#[cfg(target_os = "macos")]
fn given_name() -> Option<String> {
    use objc2_core_foundation::{CFRetained, CFString};
    use std::ptr::{NonNull, null, null_mut};

    // SAFETY: without a store the function opens one for itself, and the encoding may be left out.
    // What a function with `Copy` in its name returns belongs to the caller.
    let name = unsafe {
        let name = SCDynamicStoreCopyComputerName(null(), null_mut());
        CFRetained::<CFString>::from_raw(NonNull::new(name)?)
    };
    Some(name.to_string())
}

#[cfg(target_os = "macos")]
#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C" {
    fn SCDynamicStoreCopyComputerName(
        store: *const std::ffi::c_void,
        encoding: *mut u32,
    ) -> *mut objc2_core_foundation::CFString;
}

#[cfg(not(any(windows, target_os = "macos")))]
fn given_name() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname").ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_is_one_short_line() {
        for (given, name) in [
            ("Anna’s MacBook Pro", "Anna’s MacBook Pro"),
            (" desk\r\n", "desk"),
            ("de\0s\u{85}k\u{7f}", "desk"),
            ("", "Computer"),
            (" \t\n", "Computer"),
            (&"å".repeat(100), &"å".repeat(64)),
            (
                &format!("a{}", "å".repeat(100)),
                &format!("a{}", "å".repeat(63)),
            ),
        ] {
            assert_eq!(usable(given), name);
        }
    }

    #[test]
    fn computer_has_the_name_that_people_gave_it() {
        let name = computer_name();
        assert_eq!(name, usable(&name));
        // A Mac may have none.
        let given = given_name().unwrap_or_default();
        assert_eq!(name, usable(&given));
        #[cfg(windows)]
        {
            let short = std::env::var("COMPUTERNAME").unwrap().to_lowercase();
            assert!(name.to_lowercase().starts_with(&short), "{name}: {short}");
        }
        #[cfg(target_os = "macos")]
        {
            let mut asked = std::process::Command::new("scutil");
            let told = asked.args(["--get", "ComputerName"]).output().unwrap();
            if told.status.success() {
                assert_eq!(name, usable(&String::from_utf8_lossy(&told.stdout)));
            }
        }
    }

    #[test]
    fn the_same_id_each_time() {
        let first = super::id();
        assert!(first.as_ref().is_some_and(|id| !id.is_empty()));
        assert_eq!(first, super::id());
    }
}
