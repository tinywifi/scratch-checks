use super::owner::executable;
use crate::Error;
use std::io;
use std::iter::repeat_n;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::time::Duration;
use windows::Win32::Foundation::{
    ERROR_CANCELLED, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, HLOCAL, LocalFree, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{
    EqualSid, GetTokenInformation, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_INFORMATION_CLASS,
    TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenElevationType, TokenElevationTypeFull,
    TokenElevationTypeLimited, TokenUser,
};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

#[derive(Debug)]
pub enum Asked {
    /// A second Hoardling is starting, and this one should make way for it.
    Accepted(Started),
    Declined,
}

/// The process that was started.
#[derive(Debug)]
pub struct Started(Option<OwnedHandle>);

impl Started {
    /// Waits up to `limit` for the new process to end. `false` while it is still
    /// running, and also when Windows gave no handle to ask.
    pub fn ended_within(&self, limit: Duration) -> Result<bool, Error> {
        match &self.0 {
            Some(process) => wait(process, limit),
            None => Ok(false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Starter {
    Ended,
    StillRunning,
    /// It runs under another account, or cannot be asked about. The new copy
    /// should end at once, since it would not take over from that one.
    NotOurs,
}

/// Waits up to `limit` for the copy that started this one to end, by its process
/// id. Another account's process is not waited for.
pub fn wait_for_starter(id: u32, limit: Duration) -> Starter {
    // SAFETY: the pseudo handle needs no closing.
    let ours = created(unsafe { GetCurrentProcess() });
    wait_for_older(id, ours, limit)
}

// Windows hands the id of an ended process to a new one, which is younger than
// the process that was started by the old one. A clock that was set back makes
// the old one look younger too, so it also has to be another program.
fn wait_for_older(id: u32, than: Option<u64>, limit: Duration) -> Starter {
    let access = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
    // SAFETY: the handle is new and owned by nothing else.
    let process = match unsafe { OpenProcess(access, false, id) } {
        Ok(process) => unsafe { OwnedHandle::from_raw_handle(process.0) },
        // There is no process with this id.
        Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Starter::Ended,
        Err(_) => return Starter::NotOurs,
    };
    let handle = HANDLE(process.as_raw_handle());
    let younger = matches!((created(handle), than), (Some(its), Some(than)) if its > than);
    // The open handle keeps the id from going to another process meanwhile.
    let reused = younger && !runs_our_program(id);
    let ended = |limit| wait(&process, limit).ok();
    if reused || ended(Duration::ZERO) == Some(true) {
        return Starter::Ended;
    }
    // SAFETY: the pseudo handle needs no closing.
    let ours = of_same_account(handle, unsafe { GetCurrentProcess() });
    // It may have ended while it was asked.
    match ended(if ours { limit } else { Duration::ZERO }) {
        Some(true) => Starter::Ended,
        Some(false) if ours => Starter::StillRunning,
        _ => Starter::NotOurs,
    }
}

fn runs_our_program(id: u32) -> bool {
    // Both asked the same way, so that one file cannot show under two names.
    let (Some(its), Some(ours)) = (executable(id), executable(std::process::id())) else {
        return false;
    };
    its.to_lowercase() == ours.to_lowercase()
}

// No when either cannot be asked.
fn of_same_account(one: HANDLE, other: HANDLE) -> bool {
    let (Some(one), Some(other)) = (account(one), account(other)) else {
        return false;
    };
    // SAFETY: each buffer begins with the `TOKEN_USER` that Windows wrote, and
    // holds the SID it points to.
    unsafe {
        let one = &*one.as_ptr().cast::<TOKEN_USER>();
        let other = &*other.as_ptr().cast::<TOKEN_USER>();
        EqualSid(one.User.Sid, other.User.Sid).is_ok()
    }
}

fn account(process: HANDLE) -> Option<Vec<u64>> {
    let token = token_of(process)?;
    let token = HANDLE(token.as_raw_handle());
    let mut size = 0;
    // SAFETY: the first call only says the size. The second one writes into a
    // buffer of that size, aligned for `TOKEN_USER`.
    unsafe {
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let data = Some(buffer.as_mut_ptr().cast());
        GetTokenInformation(token, TokenUser, data, size, &mut size).ok()?;
        Some(buffer)
    }
}

fn token_of(process: HANDLE) -> Option<OwnedHandle> {
    let mut token = HANDLE::default();
    // SAFETY: the new handle is owned by nothing else.
    unsafe {
        OpenProcessToken(process, TOKEN_QUERY, &mut token).ok()?;
        Some(OwnedHandle::from_raw_handle(token.0))
    }
}

fn wait(process: &OwnedHandle, limit: Duration) -> Result<bool, Error> {
    // The highest number means for ever.
    let millis = u32::try_from(limit.as_millis()).map_or(u32::MAX - 1, |ms| ms.min(u32::MAX - 1));
    // SAFETY: the handle is open.
    match unsafe { WaitForSingleObject(HANDLE(process.as_raw_handle()), millis) } {
        WAIT_OBJECT_0 => Ok(true),
        WAIT_TIMEOUT => Ok(false),
        _ => Err(cannot_wait(windows::core::Error::from_thread())),
    }
}

fn created(process: HANDLE) -> Option<u64> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the out values outlive the call.
    unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
    Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

fn cannot_wait(reason: windows::core::Error) -> Error {
    Error::Os(format!(
        "cannot wait for the other copy of Hoardling: {reason}"
    ))
}

/// Yes when Windows does not tell, since elevated is the answer that allows
/// less.
pub fn is_elevated() -> bool {
    elevated_or_unknown(of_our_token::<TOKEN_ELEVATION>(TokenElevation))
}

/// Whether this account can become elevated itself, so that the new copy runs
/// as the same person. No when that cannot be told.
pub fn can_elevate() -> bool {
    of_our_token::<TOKEN_ELEVATION_TYPE>(TokenElevationType) == Some(TokenElevationTypeLimited)
}

fn elevated_or_unknown(answer: Option<TOKEN_ELEVATION>) -> bool {
    answer.is_none_or(|elevation| elevation.TokenIsElevated != 0)
}

/// Whether other programs of the same person run without rights that this process
/// has. No where Windows never asks, since all programs have the same ones there.
/// Yes when that cannot be told.
pub fn lends_rights() -> bool {
    of_our_token::<TOKEN_ELEVATION_TYPE>(TokenElevationType)
        .is_none_or(|kind| kind == TokenElevationTypeFull)
}

/// The account that this process runs as, the way Windows writes it in rules.
pub fn user_id() -> io::Result<String> {
    let account = our_account()?;
    let mut text = PWSTR::null();
    // SAFETY: the buffer begins with the `TOKEN_USER` that Windows wrote, and holds
    // the SID it points to. The text is copied before it is freed, once.
    unsafe {
        let user = &*account.as_ptr().cast::<TOKEN_USER>();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let id = text.to_string();
        LocalFree(Some(HLOCAL(text.0.cast())));
        id.map_err(io::Error::other)
    }
}

/// A buffer that begins with our `TOKEN_USER`.
pub(super) fn our_account() -> io::Result<Vec<u64>> {
    // SAFETY: the pseudo handle needs no closing.
    account(unsafe { GetCurrentProcess() }).ok_or_else(io::Error::last_os_error)
}

// `T` is the type that Windows writes for `class`.
fn of_our_token<T: Default>(class: TOKEN_INFORMATION_CLASS) -> Option<T> {
    let mut value = T::default();
    let mut size = size_of::<T>() as u32;
    // SAFETY: the pseudo handle needs no closing.
    let token = token_of(unsafe { GetCurrentProcess() })?;
    // SAFETY: the out values outlive the call, and `size` is that of `value`.
    unsafe {
        GetTokenInformation(
            HANDLE(token.as_raw_handle()),
            class,
            Some((&raw mut value).cast()),
            size,
            &mut size,
        )
        .ok()?;
    }
    Some(value)
}

/// Shows the Windows prompt and waits for the answer. Someone without
/// administrator rights can only accept with another account's password, and the
/// new process then belongs to that account, with that account's folders.
///
/// The new process inherits neither the environment nor the current folder, so
/// name the data folder in `args` and give whole paths. Call this on the thread
/// of the window, or the prompt can open behind other windows.
pub fn restart_elevated(args: &[&str]) -> Result<Asked, Error> {
    let exe = std::env::current_exe().map_err(cannot_restart)?;
    start(w!("runas"), &exe, args)
}

fn start(verb: PCWSTR, exe: &Path, args: &[&str]) -> Result<Asked, Error> {
    // Windows would stop reading there and drop the rest without a word.
    if args.iter().any(|arg| arg.contains('\0')) {
        return Err(cannot_restart("an argument contains a zero"));
    }
    let exe = HSTRING::from(exe);
    let args: Vec<String> = args.iter().map(|arg| quote(arg)).collect();
    let args = HSTRING::from(args.join(" "));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // The caller quits next, so nothing may be left to do in the background.
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOCLOSEPROCESS,
        lpVerb: verb,
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: PCWSTR(args.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the strings outlive the call, and COM is only released if it was
    // set up here. It can be set up already, which is fine.
    let started = unsafe {
        // Without a window of ours the prompt can open behind the others.
        info.hwnd = GetActiveWindow();
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let started = ShellExecuteExW(&mut info);
        if com.is_ok() {
            CoUninitialize();
        }
        started
    };
    match started {
        Ok(()) => {
            let process = info.hProcess;
            // SAFETY: the handle is ours to close.
            let process =
                (!process.is_invalid()).then(|| unsafe { OwnedHandle::from_raw_handle(process.0) });
            Ok(Asked::Accepted(Started(process)))
        }
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(Asked::Declined),
        Err(e) => Err(cannot_restart(e)),
    }
}

// Programs take a backslash for itself unless a quote follows it.
fn quote(arg: &str) -> String {
    let mut quoted = String::from('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        if c == '"' {
            quoted.extend(repeat_n('\\', backslashes + 1));
        }
        backslashes = if c == '\\' { backslashes + 1 } else { 0 };
        quoted.push(c);
    }
    quoted.extend(repeat_n('\\', backslashes));
    quoted.push('"');
    quoted
}

fn cannot_restart(reason: impl std::fmt::Display) -> Error {
    Error::Os(format!("cannot restart as administrator: {reason}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::Instant;
    use std::{env, fs, thread};
    use windows::Win32::Security::{CreateWellKnownSid, PSID, WinLocalSystemSid};

    const AWKWARD: [&str; 10] = [
        "plain",
        "two words",
        "",
        r#"say "hi" twice"#,
        r"C:\Program Files\",
        r#"quote after backslashes \\""#,
        r"\\server\share",
        "%PATH% & ^ | <x>",
        "tab\tand\nline",
        "naïve 日本語 🙂",
    ];

    // Not a check of its own. The tests below start it in a new process, where it
    // writes down the arguments that arrived.
    #[test]
    fn write_down_arguments() {
        let mut given = env::args().skip_while(|arg| arg != "--").skip(1);
        if let Some(file) = given.next() {
            let list: Vec<String> = given.collect();
            let partial = format!("{file}.partial");
            fs::write(&partial, list.join("\0")).unwrap();
            fs::rename(partial, file).unwrap();
        }
    }

    // As above, for the tests that need a process that stays.
    #[test]
    fn stay_for_a_while() {
        if env::args().any(|arg| arg == "--stay") {
            thread::sleep(Duration::from_secs(20));
        }
    }

    const STAY: [&str; 4] = [
        "--exact",
        "windows::elevate::tests::stay_for_a_while",
        "--",
        "--stay",
    ];

    fn started(args: &[&str]) -> Started {
        match start(w!("open"), &env::current_exe().unwrap(), args).unwrap() {
            Asked::Accepted(started) => started,
            Asked::Declined => panic!("declined without a prompt"),
        }
    }

    #[test]
    fn a_new_process_can_be_waited_for() {
        let limit = Duration::from_secs(60);
        assert!(started(&["--list"]).ended_within(limit).unwrap());
        let staying = started(&STAY);
        assert!(!staying.ended_within(Duration::ZERO).unwrap());
        assert!(staying.ended_within(limit).unwrap());
    }

    #[test]
    fn a_process_is_waited_for_by_its_id() {
        let mut child = Command::new(env::current_exe().unwrap())
            .args(STAY)
            .spawn()
            .unwrap();
        let id = child.id();
        let short = Duration::from_millis(100);
        assert_eq!(wait_for_older(id, None, short), Starter::StillRunning);
        assert_eq!(
            wait_for_older(id, Some(u64::MAX), short),
            Starter::StillRunning
        );
        // Younger than us but our own program, as after a clock was set back.
        assert_eq!(wait_for_starter(id, short), Starter::StillRunning);
        assert_eq!(
            wait_for_older(id, None, Duration::ZERO),
            Starter::StillRunning
        );

        child.kill().unwrap();
        child.wait().unwrap();
        let limit = Duration::from_secs(30);
        assert_eq!(wait_for_older(id, None, limit), Starter::Ended);
        // Ids are multiples of four, so no process has this one.
        assert_eq!(wait_for_starter(u32::MAX - 2, short), Starter::Ended);
    }

    // Another program that is younger than us cannot be what started us.
    #[test]
    fn a_reused_id_is_not_waited_for() {
        let mut other = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let answer = wait_for_starter(other.id(), Duration::from_secs(60));
        other.kill().unwrap();
        other.wait().unwrap();
        assert_eq!(answer, Starter::Ended);
    }

    #[test]
    fn our_account_is_not_that_of_the_system() {
        // SAFETY: the pseudo handle needs no closing.
        let us = unsafe { GetCurrentProcess() };
        assert!(of_same_account(us, us));
        let ours = account(us).unwrap();
        let mut system = [0u64; 9];
        let mut size = size_of_val(&system) as u32;
        let system = PSID(system.as_mut_ptr().cast());
        // SAFETY: `system` has room for the largest SID, and `ours` begins with
        // the `TOKEN_USER` that Windows wrote.
        unsafe {
            CreateWellKnownSid(WinLocalSystemSid, None, Some(system), &mut size).unwrap();
            let ours = &*ours.as_ptr().cast::<TOKEN_USER>();
            assert!(EqualSid(ours.User.Sid, system).is_err());
        }
    }

    // Process 4 is the system itself, older than any other and not of our account.
    #[test]
    fn a_process_of_another_account_is_not_waited_for() {
        let from = Instant::now();
        let answer = wait_for_starter(4, Duration::from_secs(60));
        assert_eq!(answer, Starter::NotOurs);
        assert!(from.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn an_elevation_that_cannot_be_read_counts() {
        assert!(elevated_or_unknown(None));
        assert!(elevated_or_unknown(Some(TOKEN_ELEVATION {
            TokenIsElevated: 1
        })));
        assert!(!elevated_or_unknown(Some(TOKEN_ELEVATION {
            TokenIsElevated: 0
        })));
    }

    #[test]
    fn an_elevated_process_has_nothing_to_become() {
        assert!(!(is_elevated() && can_elevate()));
    }

    fn started_with(verb: PCWSTR, args: &[&str]) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("arguments");
        let mut all = vec![
            "--exact",
            "windows::elevate::tests::write_down_arguments",
            "--",
            file.to_str().unwrap(),
        ];
        all.extend(args);
        let asked = start(verb, &env::current_exe().unwrap(), &all).unwrap();
        assert!(matches!(asked, Asked::Accepted(_)));

        let deadline = Instant::now() + Duration::from_secs(30);
        while !file.exists() {
            assert!(Instant::now() < deadline, "the new process wrote nothing");
            thread::sleep(Duration::from_millis(50));
        }
        let list = fs::read_to_string(file).unwrap();
        list.split('\0').map(str::to_owned).collect()
    }

    #[test]
    fn arguments_with_spaces_and_quotes_survive() {
        assert_eq!(started_with(w!("open"), &AWKWARD), AWKWARD);
    }

    #[test]
    #[ignore = "shows the administrator prompt, which has to be accepted"]
    fn arguments_survive_the_prompt() {
        assert_eq!(started_with(w!("runas"), &AWKWARD), AWKWARD);
    }

    #[test]
    #[ignore = "shows the administrator prompt, which has to be declined"]
    fn declining_the_prompt_is_not_an_error() {
        let asked = restart_elevated(&["--list"]).unwrap();
        assert!(matches!(asked, Asked::Declined));
    }

    #[test]
    fn an_argument_that_would_be_cut_short_is_refused() {
        let exe = env::current_exe().unwrap();
        assert!(start(w!("open"), &exe, &["--list", "a\0b"]).is_err());
    }

    #[test]
    fn a_program_that_is_missing_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(start(w!("open"), &dir.path().join("gone.exe"), &[]).is_err());
    }

    #[test]
    fn elevation_agrees_with_the_integrity_level() {
        let output = Command::new("whoami").arg("/groups").output().unwrap();
        let groups = String::from_utf8_lossy(&output.stdout);
        // The high and the system level.
        let high = ["S-1-16-12288", "S-1-16-16384"];
        let elevated = high.iter().any(|level| groups.contains(level));
        assert_eq!(is_elevated(), elevated);
    }
}
