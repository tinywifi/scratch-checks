use super::*;
use hoardling_sys::windows::elevate::{is_elevated, user_id};
use std::ffi::c_void;
use std::fs::File;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, HANDLE, HLOCAL, LocalFree,
    WAIT_OBJECT_0, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    GetAce, GetSidSubAuthority, LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, SYSTEM_MANDATORY_LABEL_ACE,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile,
    SECURITY_IDENTIFICATION, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeServerSessionId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::core::{HSTRING, PCWSTR, PWSTR};

const BUFFER: u32 = 64 * 1024;

// The integrity level of a program that was started the usual way.
const NORMAL_LEVEL: u32 = 0x2000;

// The only instance of the pipe. It is reused for every client, so the
// name is never free for another program to take.
pub struct Server(pub Stream);

pub struct Client {
    pub name: String,
    pub user: String,
    pub session: u32,
}

pub struct Stream {
    pipe: OwnedHandle,
    done: OwnedHandle,
    pub until: Instant,
}

/// For a Hoardling that may be running with this folder.
pub fn client(dir: &Path) -> io::Result<Client> {
    let user = user_id()?;
    let folder = blake3::hash(dir.as_os_str().as_encoded_bytes()).to_hex();
    let name = format!(r"\\.\pipe\hoardling-{user}-{}", &folder[..32]);
    let mut session = 0;
    // SAFETY: writes to `session`, which outlives the call.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session)? };
    Ok(Client {
        name,
        user,
        session,
    })
}

pub fn claim(dir: &Path) -> io::Result<Claim> {
    let client = client(dir)?;
    // Names the owner, because the pipe of an elevated process would
    // otherwise belong to all administrators.
    let rights = format!("O:{user}D:P(A;;GA;;;{user})", user = client.user);
    match create(&client.name, &rights) {
        Ok(pipe) => {
            let stream = Stream::new(pipe, Instant::now())?;
            Ok(Claim::First(super::Server(Server(stream))))
        }
        Err(e) if is(&e, ERROR_ACCESS_DENIED) || is(&e, ERROR_PIPE_BUSY) => {
            Ok(Claim::Running(super::Client(client)))
        }
        Err(e) => Err(e),
    }
}

/// Fails if there is a pipe with this name, whoever made it.
pub fn create(name: &str, rights: &str) -> io::Result<OwnedHandle> {
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: the descriptor lives until the pipe is made, and the new
    // handle has no other owner.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(rights),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
        let descriptor = Allocated(descriptor.0);
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let pipe = CreateNamedPipeW(
            &HSTRING::from(name),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            BUFFER,
            BUFFER,
            0,
            Some(&security),
        );
        if pipe.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(pipe.0))
    }
}

impl Server {
    pub fn next(&mut self, talk: impl FnOnce(&mut Stream)) -> io::Result<()> {
        let stream = &mut self.0;
        let joined = match stream.finish(INFINITE, |pipe, state| {
            // SAFETY: see `finish`.
            unsafe { ConnectNamedPipe(pipe, Some(state)) }
        }) {
            // The client was quicker than this call.
            Err(e) if is(&e, ERROR_PIPE_CONNECTED) => Ok(()),
            joined => joined.map(drop),
        };
        if joined.is_ok() {
            talk(stream);
            // Disconnecting throws away what the client has not read yet,
            // so let it hang up first. What is left of a message that was
            // refused comes before that.
            while matches!(stream.read(&mut [0; 1024]), Ok(1..)) {}
        }
        // SAFETY: the pipe is open for as long as `stream` is.
        let _ = unsafe { DisconnectNamedPipe(stream.handle()) };
        joined
    }
}

impl Client {
    pub fn connect(&self, until: Instant) -> io::Result<Stream> {
        let pipe = File::options()
            .read(true)
            .write(true)
            .custom_flags(FILE_FLAG_OVERLAPPED.0)
            // Whoever made the pipe may learn who we are, but not act as us.
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .open(&self.name)
            .map_err(|e| {
                if is(&e, ERROR_ACCESS_DENIED) {
                    not_ours()
                } else {
                    e
                }
            })?;
        let stream = Stream::new(pipe.into(), until)?;
        // Any program could have taken the name before we started.
        if !is_trusted(stream.handle(), &self.user)? {
            return Err(not_ours());
        }
        Ok(stream)
    }

    /// Whether the first instance is in another session of this user, such as
    /// one over remote desktop.
    pub fn is_elsewhere(&self, stream: &Stream) -> bool {
        let mut session = self.session;
        // SAFETY: writes to `session`, which outlives the call.
        let _ = unsafe { GetNamedPipeServerSessionId(stream.handle(), &mut session) };
        session != self.session
    }
}

fn not_ours() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "another user or a sandboxed program has taken the place of Hoardling",
    )
}

/// The pipe is busy with another client.
pub fn not_ready(e: &io::Error) -> bool {
    is(e, ERROR_PIPE_BUSY)
}

/// There is no pipe with this name.
pub fn nobody(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
}

impl Stream {
    fn new(pipe: OwnedHandle, until: Instant) -> io::Result<Stream> {
        // SAFETY: the new handle has no other owner.
        let done = unsafe {
            let event = CreateEventW(None, true, false, PCWSTR::null())?;
            OwnedHandle::from_raw_handle(event.0)
        };
        Ok(Stream { pipe, done, until })
    }

    pub fn handle(&self) -> HANDLE {
        HANDLE(self.pipe.as_raw_handle())
    }

    /// Starts an operation and waits until it is over or, after `limit`
    /// milliseconds, cancelled. What it uses only has to live that long.
    fn finish(
        &self,
        limit: u32,
        start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> windows::core::Result<()>,
    ) -> io::Result<usize> {
        let mut state = OVERLAPPED {
            hEvent: HANDLE(self.done.as_raw_handle()),
            ..Default::default()
        };
        let state = &raw mut state;
        let mut moved = 0;
        match start(self.handle(), state).map_err(io::Error::from) {
            Err(e) if !is(&e, ERROR_IO_PENDING) => return Err(e),
            _ => {}
        }
        // SAFETY: both handles belong to `self`, and the last call returns
        // only when the system is done with `state` and the buffer.
        let result = unsafe {
            if WaitForSingleObject(HANDLE(self.done.as_raw_handle()), limit) != WAIT_OBJECT_0 {
                let _ = CancelIoEx(self.handle(), Some(state));
            }
            GetOverlappedResult(self.handle(), state, &mut moved, true)
        };
        match result.map_err(io::Error::from) {
            Err(e) if is(&e, ERROR_OPERATION_ABORTED) => Err(timed_out()),
            result => result.map(|()| moved as usize),
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let result = self.finish(time_left(self.until)?, |pipe, state| {
            // SAFETY: see `finish`.
            unsafe { ReadFile(pipe, Some(buf), None, Some(state)) }
        });
        match result {
            Err(e) if is(&e, ERROR_BROKEN_PIPE) || is(&e, ERROR_PIPE_NOT_CONNECTED) => Ok(0),
            result => result,
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.finish(time_left(self.until)?, |pipe, state| {
            // SAFETY: see `finish`.
            unsafe { WriteFile(pipe, Some(buf), None, Some(state)) }
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn is(e: &io::Error, code: WIN32_ERROR) -> bool {
    e.raw_os_error() == Some(code.0 as i32)
}

/// Whether this process has more rights than the user's normal programs. Those
/// can still connect, because Windows does not label the pipe. If Windows does
/// not say, the answer is the careful one.
pub fn elevated() -> bool {
    is_elevated()
}

/// Whether the pipe was made by this user, and not by a program that has fewer
/// rights than normal ones, such as the inside of a browser.
fn is_trusted(pipe: HANDLE, user: &str) -> io::Result<bool> {
    let mut id = PSID::default();
    let mut labels = std::ptr::null_mut();
    let mut label = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `id` and the labels are in the descriptor, which is freed after
    // their use. The level of a label is the first and only part of its id.
    unsafe {
        GetSecurityInfo(
            pipe,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
            Some(&mut id),
            None,
            None,
            Some(&mut labels),
            Some(&mut descriptor),
        )
        .ok()?;
        let _descriptor = Allocated(descriptor.0);
        if id_text(id)? != user {
            return Ok(false);
        }
        // Windows labels whatever such a program makes. No label means normal.
        if labels.is_null() || (*labels).AceCount == 0 {
            return Ok(true);
        }
        GetAce(labels, 0, &mut label)?;
        let label = label.cast::<SYSTEM_MANDATORY_LABEL_ACE>();
        let level = PSID((&raw mut (*label).SidStart).cast());
        Ok(*GetSidSubAuthority(level, 0) >= NORMAL_LEVEL)
    }
}

/// # Safety
/// `id` must point to a valid security identifier.
unsafe fn id_text(id: PSID) -> io::Result<String> {
    let mut text = PWSTR::null();
    // SAFETY: the text is copied before it is freed.
    unsafe {
        ConvertSidToStringSidW(id, &mut text)?;
        let _text = Allocated(text.0.cast());
        text.to_string().map_err(io::Error::other)
    }
}

pub struct Allocated(pub *mut c_void);

impl Drop for Allocated {
    fn drop(&mut self) {
        // SAFETY: the system allocated it for us, and it is freed once.
        unsafe {
            LocalFree(Some(HLOCAL(self.0)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::Client;
    use super::super::tests::{echo, first, running};
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW,
        ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
        GetSecurityInfo, SDDL_REVISION_1, SE_KERNEL_OBJECT,
    };
    use windows::Win32::Security::{
        CREATE_RESTRICTED_TOKEN_FLAGS, CreateRestrictedToken, DACL_SECURITY_INFORMATION,
        ImpersonateLoggedOnUser, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        RevertToSelf, SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT,
        TOKEN_DUPLICATE, TOKEN_IMPERSONATE, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
        TokenIntegrityLevel,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::core::{HSTRING, PWSTR};

    fn text(descriptor: PSECURITY_DESCRIPTOR) -> String {
        let mut text = PWSTR::null();
        unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                SDDL_REVISION_1,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut text,
                None,
            )
            .unwrap();
            let _descriptor = Allocated(descriptor.0);
            let _text = Allocated(text.0.cast());
            text.to_string().unwrap()
        }
    }

    fn rights(pipe: HANDLE) -> String {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            GetSecurityInfo(
                pipe,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                None,
                None,
                None,
                None,
                Some(&mut descriptor),
            )
            .ok()
            .unwrap();
        }
        text(descriptor)
    }

    // Windows shortens some names, so what we expect has to go through it.
    fn as_windows_writes(rights: &str) -> String {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(rights),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
            .unwrap();
        }
        text(descriptor)
    }

    const SANDBOXED_LEVEL: u32 = 0x1000;
    const SE_GROUP_INTEGRITY: u32 = 0x20;

    fn id(text: &str) -> Allocated {
        let mut id = PSID::default();
        unsafe { ConvertStringSidToSidW(&HSTRING::from(text), &mut id).unwrap() };
        Allocated(id.0)
    }

    // Lets this thread act with our own rights at an integrity level. Without
    // the right to be let in as `user`, that is how any other account looks
    // to the pipe.
    fn as_program<T>(level: u32, user: Option<&str>, act: impl FnOnce() -> T) -> T {
        let user = user.map(id);
        let without: Vec<_> = user
            .iter()
            .map(|user| SID_AND_ATTRIBUTES {
                Sid: PSID(user.0),
                Attributes: 0,
            })
            .collect();
        let level = id(&format!("S-1-16-{level}"));
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: PSID(level.0),
                Attributes: SE_GROUP_INTEGRITY,
            },
        };
        let mut ours = HANDLE::default();
        let mut other = HANDLE::default();
        unsafe {
            let access = TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_IMPERSONATE | TOKEN_ADJUST_DEFAULT;
            OpenProcessToken(GetCurrentProcess(), access, &mut ours).unwrap();
            let ours = OwnedHandle::from_raw_handle(ours.0);
            CreateRestrictedToken(
                HANDLE(ours.as_raw_handle()),
                CREATE_RESTRICTED_TOKEN_FLAGS(0),
                Some(&without),
                None,
                None,
                &mut other,
            )
            .unwrap();
            let other = OwnedHandle::from_raw_handle(other.0);
            let token = HANDLE(other.as_raw_handle());
            SetTokenInformation(
                token,
                TokenIntegrityLevel,
                (&raw const label).cast(),
                size_of_val(&label) as u32,
            )
            .unwrap();
            ImpersonateLoggedOnUser(token).unwrap();
            let result = act();
            RevertToSelf().unwrap();
            result
        }
    }

    fn connect(client: &Client) -> io::Result<Stream> {
        client.0.connect(Instant::now() + TURN_LIMIT)
    }

    #[test]
    fn other_users_cannot_connect() {
        let dir = tempfile::tempdir().unwrap();
        let server = first(dir.path());
        let client = running(dir.path());
        let user = client.0.user.clone();
        // FA is what all rights come to on a pipe.
        assert_eq!(
            rights(server.0.0.handle()),
            as_windows_writes(&format!("O:{user}D:P(A;;FA;;;{user})"))
        );

        let stranger = as_program(NORMAL_LEVEL, Some(&user), || connect(&client));
        let error = stranger.err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);

        // The same caller gets into a pipe that is open to everyone.
        let mut open = running(dir.path());
        open.0.name += "-open";
        let _open = create(&open.0.name, &format!("O:{user}D:(A;;GA;;;WD)")).unwrap();
        as_program(NORMAL_LEVEL, Some(&user), || connect(&open)).unwrap();
    }

    #[test]
    fn a_normal_installer_can_quit_an_elevated_copy() {
        let dir = tempfile::tempdir().unwrap();
        first(dir.path()).serve(echo).unwrap();
        let client = running(dir.path());
        let answer = as_program(NORMAL_LEVEL, None, || client.send(&Command::Quit));
        assert_eq!(answer.unwrap(), Ok("quit".into()));
    }

    #[test]
    fn sandboxed_programs_are_kept_out() {
        let dir = tempfile::tempdir().unwrap();
        let _server = first(dir.path());
        let client = running(dir.path());
        let inside = as_program(SANDBOXED_LEVEL, None, || connect(&client));
        let error = inside.err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_pipe_of_a_sandboxed_program_is_not_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let _server = first(dir.path());
        let mut client = running(dir.path());
        client.0.name += "-taken";
        let rights = format!("O:{}D:(A;;GA;;;WD)", client.0.user);
        let make = || create(&client.0.name, &rights);

        let taken = as_program(SANDBOXED_LEVEL, None, make).unwrap();
        let error = connect(&client).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        drop(taken);

        let _ours = make().unwrap();
        connect(&client).unwrap();
    }

    #[test]
    fn another_session_cannot_ask_for_the_window() {
        let dir = tempfile::tempdir().unwrap();
        first(dir.path()).serve(echo).unwrap();
        let mut client = running(dir.path());
        // Saying that we are elsewhere makes our own session the other one.
        client.0.session += 1;
        for command in [Command::Start { hidden: false }, Command::Show] {
            let answer = client.send(&command).unwrap().unwrap_err();
            assert!(answer.contains("another session"), "{answer}");
        }
        assert_eq!(client.send(&Command::Quit).unwrap(), Ok("quit".into()));
    }

    #[test]
    fn elevation_is_noticed() {
        // Only administrators may open a whole disk.
        let disk = File::open(r"\\.\PhysicalDrive0");
        assert_eq!(elevated(), disk.is_ok());
    }

    #[test]
    fn a_pipe_of_another_user_is_not_trusted() {
        let dir = tempfile::tempdir().unwrap();
        first(dir.path())
            .serve(|command| panic!("{command:?} got through"))
            .unwrap();
        // Expecting somebody else makes our own pipe the foreign one.
        let mut client = running(dir.path());
        client.0.user = "S-1-5-18".into();
        let error = client.send(&Command::Show).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn letter_case_does_not_matter() {
        let dir = tempfile::tempdir().unwrap();
        let _server = first(&dir.path().join("Data"));
        running(&dir.path().join("DATA"));
    }
}
