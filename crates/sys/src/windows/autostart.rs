use super::volume::names_a_share;
use crate::Error;
use crate::autostart::{Entry, is_gone};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_UNSUPPORTED_TYPE, WIN32_ERROR,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_ROUTINE_FLAGS, REG_SZ,
    RRF_RT_REG_BINARY, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW,
    RegOpenKeyExW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
// Where Task Manager and the settings note an entry of `RUN_KEY` as switched off.
const APPROVED_KEY: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const VALUE_NAME: &str = "Hoardling";

pub fn set(on: bool) -> Result<(), Error> {
    set_value(VALUE_NAME, on)
}

pub(crate) fn current() -> Result<Entry, Error> {
    entry(VALUE_NAME)
}

fn entry(name: &str) -> Result<Entry, Error> {
    let name = wide(name);
    let name = PCWSTR(name.as_ptr());
    let Some(command) = command(name)? else {
        return Ok(Entry::Missing);
    };
    let approved = value(APPROVED_KEY, name, RRF_RT_REG_BINARY).map_err(read_error)?;
    // Not documented by Microsoft: the first byte is odd when switched off.
    if approved.is_some_and(|flags| flags.first().is_some_and(|flags| flags & 1 == 1)) {
        return Ok(Entry::SwitchedOff);
    }
    // Paths do not differ by case on Windows.
    Ok(match arguments_for_this(&command)? {
        Some("--hidden") => Entry::Current,
        Some(_) => Entry::Other,
        None if runs_something(&command) => Entry::Other,
        None => Entry::Missing,
    })
}

// The command line of the entry, if there is one.
fn command(name: PCWSTR) -> Result<Option<String>, Error> {
    // An expandable string is expanded, as it is at login.
    match value(RUN_KEY, name, RRF_RT_REG_SZ) {
        Ok(data) => Ok(data.map(|data| text(&data))),
        Err(ERROR_UNSUPPORTED_TYPE) => Err(Error::Os(
            "the startup entry is not plain text and was left as it is".into(),
        )),
        Err(e) => Err(read_error(e)),
    }
}

// What the command may name as its program. Without quotes Windows tries each
// part that ends before a space.
fn programs(command: &str) -> impl Iterator<Item = &str> {
    let quoted = command
        .strip_prefix('"')
        .map(|rest| rest.split_once('"').map_or(rest, |(program, _)| program));
    let parts = quoted.is_none().then(|| {
        let ends = command.match_indices(' ').map(|(end, _)| end);
        ends.chain([command.len()]).map(|end| &command[..end])
    });
    quoted.into_iter().chain(parts.into_iter().flatten())
}

// What follows the program of this command, if that program is this one.
fn arguments_for_this(command: &str) -> Result<Option<&str>, Error> {
    let exe = own_executable()?;
    let quotes = if command.starts_with('"') { 2 } else { 0 };
    Ok(programs(command)
        .find(|program| same_program(Path::new(program), &exe))
        .map(|program| command.get(program.len() + quotes..).unwrap_or("").trim()))
}

// Also when spelled another way, such as with a short name or through a link. A
// share is not asked, since its server may not answer.
fn same_program(one: &Path, other: &Path) -> bool {
    let text = |path: &Path| path.to_string_lossy().to_lowercase();
    let real = |path: &Path| (!names_a_share(path)).then(|| path.canonicalize().ok())?;
    text(one) == text(other) || real(one).is_some_and(|one| Some(one) == real(other))
}

// Also yes when Windows cannot tell, so that the entry is left alone.
fn runs_something(command: &str) -> bool {
    programs(command).any(|program| {
        let program = Path::new(program);
        if names_a_share(program) {
            return true;
        }
        // The drive or the share, or nothing for a name without one.
        let volume = program.ancestors().last().unwrap_or(program);
        !program.is_dir() && !is_gone(program, volume, Path::try_exists)
    })
}

/// `None` when the key or the value is not there.
fn value(
    key: PCWSTR,
    name: PCWSTR,
    kind: REG_ROUTINE_FLAGS,
) -> Result<Option<Vec<u8>>, WIN32_ERROR> {
    let get = |data, size: &mut u32| {
        // SAFETY: `data` is null or has room for `size` bytes.
        unsafe { RegGetValueW(HKEY_CURRENT_USER, key, name, kind, None, data, Some(size)) }
    };
    let mut data = vec![0u8; 1024];
    loop {
        let mut size = data.len() as u32;
        match get(Some(data.as_mut_ptr().cast()), &mut size) {
            ERROR_FILE_NOT_FOUND => return Ok(None),
            // The size asked for can be short for an expanded string.
            ERROR_MORE_DATA => data.resize((size as usize).max(data.len() * 2), 0),
            answer if answer.is_ok() => {
                data.truncate(size as usize);
                return Ok(Some(data));
            }
            answer => return Err(answer),
        }
    }
}

fn text(data: &[u8]) -> String {
    let units: Vec<u16> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .take_while(|&unit| unit != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

fn set_value(name: &str, on: bool) -> Result<(), Error> {
    let name = wide(name);
    let name = PCWSTR(name.as_ptr());
    if on {
        return add(name);
    }
    let Some(command) = command(name)? else {
        return Ok(());
    };
    if arguments_for_this(&command)?.is_some() {
        remove(name)
    } else if runs_something(&command) {
        Err(Error::Os(
            "the startup entry belongs to another program and was left as it is".into(),
        ))
    } else {
        Ok(())
    }
}

fn add(name: PCWSTR) -> Result<(), Error> {
    let data = launch_command(&own_executable()?);
    let bytes: Vec<u8> = data.iter().flat_map(|unit| unit.to_le_bytes()).collect();
    let mut key = HKEY::default();
    // SAFETY: all pointers outlive the calls and `key` is closed by the guard.
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .ok()
        .map_err(registry_error)?;
        let key = OpenKey(key);
        RegSetValueExW(key.0, name, None, REG_SZ, Some(&bytes))
            .ok()
            .map_err(registry_error)
    }
}

fn remove(name: PCWSTR) -> Result<(), Error> {
    let mut key = HKEY::default();
    // SAFETY: as in `add`.
    unsafe {
        let opened = RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_SET_VALUE, &mut key);
        if opened == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        opened.ok().map_err(registry_error)?;
        let key = OpenKey(key);
        let deleted = RegDeleteValueW(key.0, name);
        if deleted == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        deleted.ok().map_err(registry_error)
    }
}

pub(super) struct OpenKey(pub(super) HKEY);

impl Drop for OpenKey {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by us and is closed once.
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn own_executable() -> Result<PathBuf, Error> {
    std::env::current_exe().map_err(|e| Error::Os(format!("cannot find our own executable: {e}")))
}

// With a zero at the end. A path need not be valid Unicode, and has to stay as it is.
fn launch_command(exe: &Path) -> Vec<u16> {
    let exe = exe.as_os_str().encode_wide();
    let quote = || "\"".encode_utf16();
    let command = quote().chain(exe).chain(quote());
    command.chain(wide(" --hidden")).collect()
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn read_error(e: WIN32_ERROR) -> Error {
    let e = windows::core::Error::from(e);
    Error::Os(format!("cannot read the startup entry: {e}"))
}

fn registry_error(e: windows::core::Error) -> Error {
    Error::Os(format!("cannot change the startup entry: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{
        REG_BINARY, REG_EXPAND_SZ, REG_VALUE_TYPE, RegDeleteKeyValueW, RegSetKeyValueW,
    };

    const TEST_NAME: &str = "HoardlingAutostartTest";

    struct Cleanup;

    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = set_value(TEST_NAME, false);
        }
    }

    // The reader has names of its own, so that it cannot meet the other tests.
    struct Entries(&'static str);

    impl Entries {
        fn new(name: &'static str) -> Entries {
            let entries = Entries(name);
            entries.delete();
            entries
        }

        fn write(&self, key: PCWSTR, kind: REG_VALUE_TYPE, data: &[u8]) {
            let name = wide(self.0);
            // SAFETY: `name` and `data` outlive the call.
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key,
                    PCWSTR(name.as_ptr()),
                    kind.0,
                    Some(data.as_ptr().cast()),
                    data.len() as u32,
                )
            }
            .ok()
            .unwrap();
        }

        fn run(&self, command: &str) {
            let data: Vec<u8> = wide(command).iter().flat_map(|u| u.to_le_bytes()).collect();
            self.write(RUN_KEY, REG_SZ, &data);
        }

        fn approved(&self, first: u8) {
            let mut data = [0; 12];
            data[0] = first;
            self.write(APPROVED_KEY, REG_BINARY, &data);
        }

        fn delete(&self) {
            let name = wide(self.0);
            for key in [RUN_KEY, APPROVED_KEY] {
                // SAFETY: `name` outlives the call.
                let _ =
                    unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key, PCWSTR(name.as_ptr())) };
            }
        }
    }

    impl Drop for Entries {
        fn drop(&mut self) {
            self.delete();
        }
    }

    #[test]
    fn the_entry_is_told_apart() {
        let entries = Entries::new("HoardlingAutostartReadTest");
        let is = || entry(entries.0).unwrap();
        assert_eq!(is(), Entry::Missing);
        // Reading made nothing.
        assert_eq!(read(entries.0), None);

        set_value(entries.0, true).unwrap();
        assert_eq!(is(), Entry::Current);
        let stored = read(entries.0).unwrap();
        entries.run(&stored.to_uppercase().replace("--HIDDEN", "--hidden"));
        assert_eq!(is(), Entry::Current);

        let windows = std::env::var("SystemRoot").unwrap();
        for other in [
            format!(r#""{windows}\System32\cmd.exe" --hidden"#),
            format!(r"{windows}\System32\cmd.exe --hidden"),
            stored.replace(" --hidden", ""),
        ] {
            entries.run(&other);
            assert_eq!(is(), Entry::Other, "{other}");
        }
        entries.run(r#""C:\elsewhere\hoardling.exe" --hidden"#);
        assert_eq!(is(), Entry::Missing);
        // The drive or the server is not there, so the program may be.
        for away in [
            r#""B:\hoardling.exe" --hidden"#,
            r#""\\no-such-server.invalid\s\h.exe""#,
        ] {
            entries.run(away);
            assert_eq!(is(), Entry::Other, "{away}");
        }
        // Windows expands this at login.
        let expandable = r"%SystemRoot%\System32\cmd.exe --hidden";
        let data: Vec<u8> = wide(expandable)
            .iter()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        entries.write(RUN_KEY, REG_EXPAND_SZ, &data);
        assert_eq!(is(), Entry::Other);
        // This program by another spelling.
        let exe = std::env::current_exe().unwrap();
        let folder = exe.parent().unwrap().display();
        let name = exe.file_name().unwrap().to_str().unwrap();
        entries.run(&format!("\"{folder}\\.\\{name}\" --hidden"));
        assert_eq!(is(), Entry::Current);
        entries.write(RUN_KEY, REG_BINARY, &[1, 2, 3]);
        assert!(entry(entries.0).is_err());
    }

    #[test]
    fn turning_off_leaves_what_is_not_ours() {
        let entries = Entries::new("HoardlingAutostartKeepTest");
        let windows = std::env::var("SystemRoot").unwrap();
        let other = format!(r#""{windows}\System32\cmd.exe" --hidden"#);
        entries.run(&other);
        assert!(set_value(entries.0, false).is_err());
        assert_eq!(read(entries.0), Some(other));

        entries.write(RUN_KEY, REG_BINARY, &[1, 2, 3]);
        assert!(set_value(entries.0, false).is_err());
        assert!(entry(entries.0).is_err());

        let gone = r#""C:\elsewhere\hoardling.exe" --hidden"#;
        entries.run(gone);
        set_value(entries.0, false).unwrap();
        assert_eq!(read(entries.0).as_deref(), Some(gone));

        // This program without `--hidden` is still this program.
        let exe = std::env::current_exe().unwrap();
        entries.run(&format!("\"{}\"", exe.display()));
        set_value(entries.0, false).unwrap();
        assert_eq!(read(entries.0), None);
    }

    #[test]
    fn an_entry_that_windows_switched_off_does_not_count() {
        let entries = Entries::new("HoardlingAutostartOffTest");
        let is = || entry(entries.0).unwrap();
        // A note without an entry is left over.
        entries.approved(3);
        assert_eq!(is(), Entry::Missing);

        set_value(entries.0, true).unwrap();
        assert_eq!(is(), Entry::SwitchedOff);
        // Writing the entry again does not switch it on.
        set_value(entries.0, true).unwrap();
        assert_eq!(is(), Entry::SwitchedOff);
        for on in [2, 6] {
            entries.approved(on);
            assert_eq!(is(), Entry::Current, "{on}");
        }
    }

    fn read(name: &str) -> Option<String> {
        let name = wide(name);
        let mut size = 0u32;
        // SAFETY: buffers are sized from the first call's answer.
        unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut size),
            )
            .ok()
            .ok()?;
            let mut buf = vec![0u16; (size as usize).div_ceil(2)];
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
            .ok()
            .ok()?;
            let len = buf.iter().position(|&unit| unit == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..len]))
        }
    }

    #[test]
    fn a_path_that_is_not_unicode_is_written_as_it_is() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;

        let path: Vec<u16> = r"C:\a b\".encode_utf16().chain([0xD800, 0x62]).collect();
        let command = launch_command(Path::new(&OsString::from_wide(&path)));
        let expected = [&[0x22][..], &path, &[0x22], &wide(" --hidden")].concat();
        assert_eq!(command, expected);
    }

    #[test]
    fn autostart_on_then_off() {
        let _cleanup = Cleanup;
        set_value(TEST_NAME, false).unwrap();
        assert_eq!(read(TEST_NAME), None);

        set_value(TEST_NAME, true).unwrap();
        let stored = read(TEST_NAME).expect("value should exist");
        assert!(stored.starts_with('"'));
        assert!(stored.ends_with("\" --hidden"));
        let exe = std::env::current_exe().unwrap();
        assert!(stored.contains(&exe.display().to_string()));

        set_value(TEST_NAME, false).unwrap();
        assert_eq!(read(TEST_NAME), None);
    }

    #[test]
    fn turning_off_twice_is_fine() {
        let _cleanup = Cleanup;
        set_value(TEST_NAME, false).unwrap();
        set_value(TEST_NAME, false).unwrap();
    }
}
