use super::*;
use std::fs::{self, DirBuilder, File, Permissions, TryLockError};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

// The limit on macOS, with the closing zero. Linux allows four more.
const MAX_SOCKET_PATH: usize = 104;

pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    // Held for as long as this is the first instance. The system lets go
    // of it even after a crash.
    _lock: File,
}

pub struct Client {
    path: PathBuf,
    user: libc::uid_t,
}

pub struct Stream {
    socket: UnixStream,
    pub until: Instant,
}

pub fn claim(dir: &Path) -> io::Result<Claim> {
    let client = client(dir)?;
    let folder = private_folder(dir.join("run"))?;
    let path = client.path.clone();
    if let Some(far) = path.parent().filter(|place| *place != folder) {
        private_folder(far.into())?;
    }
    let lock = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(folder.join("lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Ok(Claim::Running(super::Client(client)));
        }
        Err(TryLockError::Error(e)) => return Err(e),
    }
    // Somebody may have deleted the lock file of a running instance, so
    // the socket only goes once nobody answers there.
    match UnixStream::connect(&path) {
        Ok(_) => return Ok(Claim::Running(super::Client(client))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => fs::remove_file(&path)?,
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(&path)?;
    fs::set_permissions(&path, Permissions::from_mode(0o600))?;
    Ok(Claim::First(super::Server(Server {
        listener,
        path,
        _lock: lock,
    })))
}

/// For a Hoardling that may be running with this folder.
pub fn client(dir: &Path) -> io::Result<Client> {
    Ok(Client {
        path: socket_path(&dir.join("run")),
        user: user(),
    })
}

/// All programs of a user have the same rights here, and no other user can
/// connect.
pub fn elevated() -> bool {
    false
}

/// Beside the lock, unless that is too long for a socket. Then it is in a folder
/// for temporary files, under a name that every start arrives at. The lock stays
/// where it is: were the system to tidy up that folder, the next start would
/// otherwise be first too.
fn socket_path(folder: &Path) -> PathBuf {
    let path = folder.join("socket");
    if path.as_os_str().len() < MAX_SOCKET_PATH {
        return path;
    }
    let name = blake3::hash(folder.as_os_str().as_encoded_bytes()).to_hex();
    far_socket(own_temporary_folder(), &name[..32])
}

/// In /tmp another user could take the name first, and Hoardling would not start.
fn far_socket(own: Option<PathBuf>, name: &str) -> PathBuf {
    own.map(|own| own.join(format!("hoardling-{name}/socket")))
        .filter(|path| path.is_absolute() && path.as_os_str().len() < MAX_SOCKET_PATH)
        .unwrap_or_else(|| format!("/tmp/hoardling-{}-{name}/socket", user()).into())
}

/// The folder that macOS keeps for this user alone. Asks the system, because
/// TMPDIR can differ from one start to the next.
#[cfg(target_os = "macos")]
fn own_temporary_folder() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let mut path = vec![0u8; 1024];
    // SAFETY: the size given is that of `path`.
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            path.as_mut_ptr().cast(),
            path.len(),
        )
    };
    // The length counts the closing zero, and is 0 after an error.
    path.truncate(len.checked_sub(1)?);
    Some(std::ffi::OsString::from_vec(path).into())
}

#[cfg(not(target_os = "macos"))]
fn own_temporary_folder() -> Option<PathBuf> {
    None
}

/// Makes a folder that only we can enter, or makes sure that it is one.
fn private_folder(folder: PathBuf) -> io::Result<PathBuf> {
    match DirBuilder::new().mode(0o700).create(&folder) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let found = fs::symlink_metadata(&folder)?;
    if !found.is_dir() || found.uid() != user() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a folder of this user", folder.display()),
        ));
    }
    fs::set_permissions(&folder, Permissions::from_mode(0o700))?;
    Ok(folder)
}

fn user() -> libc::uid_t {
    // SAFETY: always succeeds and touches no memory.
    unsafe { libc::geteuid() }
}

/// The user that the other side runs as.
fn peer(socket: &UnixStream) -> io::Result<libc::uid_t> {
    #[cfg(target_os = "linux")]
    let (result, user) = {
        let mut peer = libc::ucred {
            pid: 0,
            uid: libc::uid_t::MAX,
            gid: 0,
        };
        let mut size = size_of_val(&peer) as libc::socklen_t;
        // SAFETY: the size given is that of `peer`.
        let result = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut peer).cast(),
                &mut size,
            )
        };
        (result, peer.uid)
    };
    #[cfg(not(target_os = "linux"))]
    let (result, user) = {
        let (mut user, mut group) = (libc::uid_t::MAX, 0);
        // SAFETY: both pointers are to values that outlive the call.
        let result = unsafe { libc::getpeereid(socket.as_raw_fd(), &mut user, &mut group) };
        (result, user)
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(user)
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Server {
    pub fn next(&mut self, talk: impl FnOnce(&mut Stream)) -> io::Result<()> {
        let (socket, _) = self.listener.accept()?;
        talk(&mut Stream::new(socket, user(), Instant::now())?);
        Ok(())
    }
}

impl Client {
    pub fn connect(&self, until: Instant) -> io::Result<Stream> {
        Stream::new(UnixStream::connect(&self.path)?, self.user, until)
    }

    /// A user has only one desktop here.
    pub fn is_elsewhere(&self, _: &Stream) -> bool {
        false
    }
}

/// The first instance has its lock before it has its socket.
pub fn not_ready(e: &io::Error) -> bool {
    nobody(e)
}

/// No instance has a socket.
pub fn nobody(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

impl Stream {
    // Waits with poll, because macOS refuses to set a time limit on a
    // socket whose other side has already closed.
    fn new(socket: UnixStream, user: libc::uid_t, until: Instant) -> io::Result<Stream> {
        // The folder may be inside one that somebody else can write to, and be
        // another one by now.
        if peer(&socket)? != user {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "another user has taken the place of Hoardling",
            ));
        }
        socket.set_nonblocking(true)?;
        Ok(Stream { socket, until })
    }

    fn when_ready(
        &mut self,
        event: libc::c_short,
        mut attempt: impl FnMut(&mut UnixStream) -> io::Result<usize>,
    ) -> io::Result<usize> {
        loop {
            let left = time_left(self.until)?;
            match attempt(&mut self.socket) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                done => return done,
            }
            let mut poll = libc::pollfd {
                fd: self.socket.as_raw_fd(),
                events: event,
                revents: 0,
            };
            // SAFETY: points to one entry, and the socket stays open.
            if unsafe { libc::poll(&mut poll, 1, left as libc::c_int) } < 0 {
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.when_ready(libc::POLLIN, |socket| socket.read(buf))
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.when_ready(libc::POLLOUT, |socket| socket.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{echo, first, running};
    use super::*;
    use crate::data_folder::HISTORY;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::os::unix::net::UnixListener;

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn other_users_cannot_connect() {
        let dir = tempfile::tempdir().unwrap();
        let open = fs::Permissions::from_mode(0o777);
        fs::set_permissions(dir.path(), open.clone()).unwrap();
        fs::write(dir.path().join(HISTORY), "").unwrap();
        fs::create_dir(dir.path().join("run")).unwrap();
        fs::set_permissions(dir.path().join("run"), open).unwrap();
        let _server = first(dir.path());
        assert_eq!(mode(&dir.path().join("run")), 0o700);
        assert_eq!(mode(&dir.path().join("run/socket")), 0o600);
        assert_eq!(mode(&dir.path().join("run/lock")), 0o600);
    }

    #[test]
    fn a_socket_of_another_user_is_not_trusted() {
        let dir = tempfile::tempdir().unwrap();
        first(dir.path())
            .serve(|command| panic!("{command:?} got through"))
            .unwrap();
        // Expecting somebody else makes our own socket the foreign one.
        let mut client = running(dir.path());
        client.0.user += 1;
        let error = client.send(&Command::Show).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_folder_that_leads_elsewhere_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        symlink(elsewhere.path(), dir.path().join("run")).unwrap();
        let error = claim(dir.path()).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn stale_socket_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(HISTORY), "").unwrap();
        fs::create_dir(dir.path().join("run")).unwrap();
        // Dropping a listener leaves its file, as a crash does.
        drop(UnixListener::bind(dir.path().join("run/socket")).unwrap());
        first(dir.path()).serve(echo).unwrap();
        let answer = running(dir.path()).send(&Command::Show).unwrap();
        assert_eq!(answer, Ok("show".into()));
    }

    #[test]
    fn a_socket_that_answers_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        first(dir.path()).serve(echo).unwrap();
        fs::remove_file(dir.path().join("run/lock")).unwrap();
        let answer = running(dir.path()).send(&Command::Show).unwrap();
        assert_eq!(answer, Ok("show".into()));
    }

    #[test]
    fn a_long_folder_name_works() {
        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("long name ".repeat(12));
        first(&dir).serve(echo).unwrap();
        let client = running(&dir);
        let folder = client.0.path.parent().unwrap();
        let answer = client.send(&Command::Show);
        let mode = mode(folder);
        // As a system that tidies up temporary files does.
        fs::remove_dir_all(folder).unwrap();
        running(&dir);
        fs::remove_dir_all(folder).unwrap();
        assert_eq!(answer.unwrap(), Ok("show".into()));
        assert_eq!(mode, 0o700);
        assert!(!folder.starts_with(parent.path()));
        #[cfg(target_os = "macos")]
        assert!(!folder.starts_with("/tmp"), "{}", folder.display());
    }

    #[test]
    fn a_far_socket_is_in_the_folder_of_the_user_if_it_fits() {
        let name = "0123456789abcdef".repeat(2);
        // As long as the one of macOS.
        let own = format!("/var/folders/zz/{}/T/", "x".repeat(30));
        let far = |own: &str| far_socket(Some(own.into()), &name);
        let expected = format!("{own}hoardling-{name}/socket");
        assert_eq!(far(&own), Path::new(&expected));
        assert!(expected.len() < MAX_SOCKET_PATH);

        let shared = far_socket(None, &name);
        assert!(shared.starts_with("/tmp"));
        assert!(shared.as_os_str().len() < MAX_SOCKET_PATH);
        assert_eq!(far(&format!("/{}", "x".repeat(60))), shared);
        assert_eq!(far(""), shared);
    }
}
