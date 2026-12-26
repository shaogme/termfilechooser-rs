use std::{
    env,
    error::Error as StdError,
    fmt::{self, Display, Formatter},
    fs::{self, DirBuilder},
    io::{self, ErrorKind},
    mem::{MaybeUninit, size_of},
    os::fd::{AsRawFd, RawFd},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
};

use libc::{SO_PEERCRED, SOL_SOCKET, geteuid, getsockopt, socklen_t, ucred as UserCredentials};
use termfilechooser_domain::RequestId;

const PRIVATE_ROOT_NAME: &str = "termfilechooser-rs";
const SESSION_SOCKET_NAME: &str = "helper.sock";
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
const PRIVATE_SOCKET_MODE: u32 = 0o600;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionError {
    RuntimeDirectoryUnavailable,
    UnsafeRuntimeDirectory,
    SessionDirectoryExists,
    InactiveSession,
    Io(ErrorKind),
    PeerCredentialsUnavailable,
    PeerUserMismatch,
    SocketPermission(ErrorKind),
    ListenerMode(ErrorKind),
}

impl Display for SessionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::RuntimeDirectoryUnavailable => "XDG_RUNTIME_DIR is unavailable",
            Self::UnsafeRuntimeDirectory => "runtime directory ownership or permissions are unsafe",
            Self::SessionDirectoryExists => "request session directory already exists",
            Self::InactiveSession => "request session has already been cleaned up",
            Self::Io(kind) => return write!(formatter, "request session I/O error: {kind}"),
            Self::PeerCredentialsUnavailable => "IPC peer credentials are unavailable",
            Self::PeerUserMismatch => "IPC peer belongs to a different user",
            Self::SocketPermission(kind) => {
                return write!(formatter, "IPC socket permission error: {kind}");
            }
            Self::ListenerMode(kind) => {
                return write!(formatter, "IPC listener mode error: {kind}");
            }
        };
        formatter.write_str(message)
    }
}

impl StdError for SessionError {}

pub struct RequestSession {
    directory: PathBuf,
    socket_path: PathBuf,
    active: bool,
}

impl RequestSession {
    pub fn from_runtime_environment(request_id: RequestId) -> Result<Self, SessionError> {
        let runtime_directory = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .ok_or(SessionError::RuntimeDirectoryUnavailable)?;
        Self::create(runtime_directory, request_id)
    }

    pub fn create(
        runtime_directory: impl AsRef<Path>,
        request_id: RequestId,
    ) -> Result<Self, SessionError> {
        Self::create_with_subdir(runtime_directory, PRIVATE_ROOT_NAME, request_id)
    }

    pub fn create_with_subdir(
        runtime_directory: impl AsRef<Path>,
        runtime_subdir: &str,
        request_id: RequestId,
    ) -> Result<Self, SessionError> {
        let runtime_directory = runtime_directory.as_ref();
        Self::validate_runtime_directory(runtime_directory)?;
        if !Self::is_safe_component(runtime_subdir) {
            return Err(SessionError::UnsafeRuntimeDirectory);
        }
        let private_root = runtime_directory.join(runtime_subdir);
        Self::create_or_validate_private_root(&private_root)?;
        let directory = private_root.join(request_id.as_str());
        let mut builder = DirBuilder::new();
        builder.mode(PRIVATE_DIRECTORY_MODE);
        builder.create(&directory).map_err(|error| {
            if error.kind() == ErrorKind::AlreadyExists {
                SessionError::SessionDirectoryExists
            } else {
                SessionError::Io(error.kind())
            }
        })?;
        if let Err(error) = fs::set_permissions(
            &directory,
            fs::Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
        ) {
            let _ = fs::remove_dir(&directory);
            return Err(SessionError::Io(error.kind()));
        }
        let socket_path = directory.join(SESSION_SOCKET_NAME);
        Ok(Self {
            directory,
            socket_path,
            active: true,
        })
    }

    pub fn directory_for(
        runtime_directory: impl AsRef<Path>,
        runtime_subdir: &str,
        request_id: &RequestId,
    ) -> PathBuf {
        runtime_directory
            .as_ref()
            .join(runtime_subdir)
            .join(request_id.as_str())
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn bind_listener(&self) -> Result<UnixListener, SessionError> {
        if !self.active {
            return Err(SessionError::InactiveSession);
        }
        let listener = UnixListener::bind(&self.socket_path)
            .map_err(|error| SessionError::Io(error.kind()))?;
        if let Err(error) = fs::set_permissions(
            &self.socket_path,
            fs::Permissions::from_mode(PRIVATE_SOCKET_MODE),
        ) {
            drop(listener);
            let _ = fs::remove_file(&self.socket_path);
            return Err(SessionError::SocketPermission(error.kind()));
        }
        listener
            .set_nonblocking(true)
            .map_err(|error| SessionError::ListenerMode(error.kind()))?;
        Ok(listener)
    }

    pub fn cleanup(&mut self) -> Result<(), SessionError> {
        if !self.active {
            return Ok(());
        }
        match fs::remove_dir_all(&self.directory) {
            Ok(()) => {
                self.active = false;
                Ok(())
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                self.active = false;
                Ok(())
            }
            Err(error) => Err(SessionError::Io(error.kind())),
        }
    }

    fn validate_runtime_directory(path: &Path) -> Result<(), SessionError> {
        if !path.is_absolute() {
            return Err(SessionError::UnsafeRuntimeDirectory);
        }
        Self::validate_owned_private_directory(path, false)
    }

    fn create_or_validate_private_root(path: &Path) -> Result<(), SessionError> {
        match fs::symlink_metadata(path) {
            Ok(_) => Self::validate_owned_private_directory(path, true),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let mut builder = DirBuilder::new();
                builder.mode(PRIVATE_DIRECTORY_MODE);
                match builder.create(path) {
                    Ok(()) => fs::set_permissions(
                        path,
                        fs::Permissions::from_mode(PRIVATE_DIRECTORY_MODE),
                    )
                    .map_err(|error| {
                        let _ = fs::remove_dir(path);
                        SessionError::Io(error.kind())
                    }),
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                        Self::validate_owned_private_directory(path, true)
                    }
                    Err(error) => Err(SessionError::Io(error.kind())),
                }
            }
            Err(error) => Err(SessionError::Io(error.kind())),
        }
    }

    fn validate_owned_private_directory(
        path: &Path,
        require_private_mode: bool,
    ) -> Result<(), SessionError> {
        let metadata =
            fs::symlink_metadata(path).map_err(|error| SessionError::Io(error.kind()))?;
        if !metadata.file_type().is_dir() || metadata.uid() != Self::effective_user_id() {
            return Err(SessionError::UnsafeRuntimeDirectory);
        }
        let mode = metadata.mode() & 0o777;
        if mode & 0o077 != 0 || (require_private_mode && mode != PRIVATE_DIRECTORY_MODE) {
            return Err(SessionError::UnsafeRuntimeDirectory);
        }
        if mode & 0o700 != 0o700 {
            return Err(SessionError::UnsafeRuntimeDirectory);
        }
        Ok(())
    }

    fn effective_user_id() -> u32 {
        unsafe { geteuid() }
    }

    fn is_safe_component(component: &str) -> bool {
        !component.is_empty()
            && component != "."
            && component != ".."
            && !component.contains('/')
            && !component.contains('\0')
    }

    pub fn accept_helper(&self, listener: &UnixListener) -> Result<UnixStream, SessionError> {
        if !self.active {
            return Err(SessionError::InactiveSession);
        }
        let (stream, _) = listener
            .accept()
            .map_err(|error| SessionError::Io(error.kind()))?;
        self.validate_helper_stream(&stream)?;
        Ok(stream)
    }

    pub fn validate_helper_stream(&self, stream: &impl AsRawFd) -> Result<(), SessionError> {
        if Self::peer_user_id(stream.as_raw_fd())? == Self::effective_user_id() {
            Ok(())
        } else {
            Err(SessionError::PeerUserMismatch)
        }
    }

    fn peer_user_id(descriptor: RawFd) -> Result<u32, SessionError> {
        let mut credentials = MaybeUninit::<UserCredentials>::zeroed();
        let mut length = size_of::<UserCredentials>() as socklen_t;
        // The kernel initializes this buffer when getsockopt succeeds with the full ucred size.
        let status = unsafe {
            getsockopt(
                descriptor,
                SOL_SOCKET,
                SO_PEERCRED,
                credentials.as_mut_ptr().cast(),
                &mut length,
            )
        };
        if status != 0 {
            return Err(SessionError::Io(io::Error::last_os_error().kind()));
        }
        if length as usize != size_of::<UserCredentials>() {
            return Err(SessionError::PeerCredentialsUnavailable);
        }
        // SAFETY: getsockopt returned success and reported exactly the ucred buffer size.
        let credentials = unsafe { credentials.assume_init() };
        Ok(credentials.uid)
    }
}

impl Drop for RequestSession {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_dir_all(&self.directory);
            self.active = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env::temp_dir,
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        os::unix::net::UnixStream,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use termfilechooser_domain::RequestId;

    use super::{RequestSession, SessionError};

    fn runtime_directory(label: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        let path = temp_dir().join(format!("tfc-{label}-{stamp}"));
        fs::create_dir(&path).expect("runtime directory should be created");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
            .expect("runtime directory should be private");
        path
    }

    #[test]
    fn request_session_uses_private_directory_and_socket_and_cleans_up_on_drop() {
        let runtime = runtime_directory("private");
        let request_id = RequestId::from_bytes([21; 16]);
        let session_directory;
        {
            let session = RequestSession::create(&runtime, request_id)
                .expect("private runtime should create a request session");
            session_directory = session.directory().to_owned();
            assert_eq!(
                fs::metadata(&session_directory)
                    .expect("directory exists")
                    .mode()
                    & 0o777,
                0o700
            );
            let listener = session
                .bind_listener()
                .expect("private listener should bind");
            let socket_mode = fs::metadata(session.socket_path())
                .expect("socket should exist")
                .mode()
                & 0o777;
            assert_eq!(socket_mode, 0o600);
            drop(listener);
        }
        assert!(!session_directory.exists());
        assert!(runtime.join("termfilechooser-rs").exists());
        fs::remove_dir_all(runtime).expect("runtime test directory should be removed");
    }

    #[test]
    fn request_session_rejects_runtime_directories_visible_to_other_users() {
        let runtime = runtime_directory("unsafe");
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755))
            .expect("test runtime should be made unsafe");
        assert_eq!(
            RequestSession::create(&runtime, RequestId::from_bytes([22; 16])).err(),
            Some(SessionError::UnsafeRuntimeDirectory)
        );
        fs::remove_dir_all(runtime).expect("runtime test directory should be removed");
    }

    #[test]
    fn request_session_rejects_duplicate_request_ids_and_cleans_owned_session() {
        let runtime = runtime_directory("duplicate");
        let request_id = RequestId::from_bytes([23; 16]);
        let session = RequestSession::create(&runtime, request_id.clone())
            .expect("first session should be created");
        assert_eq!(
            RequestSession::create(&runtime, request_id).err(),
            Some(SessionError::SessionDirectoryExists)
        );
        let directory = session.directory().to_owned();
        drop(session);
        assert!(!directory.exists());
        fs::remove_dir_all(runtime).expect("runtime test directory should be removed");
    }

    #[test]
    fn explicit_cleanup_is_idempotent_and_disables_listener_creation() {
        let runtime = runtime_directory("cleanup");
        let mut session = RequestSession::create(&runtime, RequestId::from_bytes([24; 16]))
            .expect("session should be created");
        session.cleanup().expect("cleanup should succeed");
        session
            .cleanup()
            .expect("second cleanup should be harmless");
        assert_eq!(
            session.bind_listener().err(),
            Some(SessionError::InactiveSession)
        );
        fs::remove_dir_all(runtime).expect("runtime test directory should be removed");
    }

    #[test]
    fn accepted_unix_socket_helper_has_the_current_user_credentials() {
        let runtime = runtime_directory("peer");
        let session = RequestSession::create(&runtime, RequestId::from_bytes([25; 16]))
            .expect("session should be created");
        let listener = session.bind_listener().expect("listener should bind");
        let client = UnixStream::connect(session.socket_path()).expect("helper should connect");
        let server = session
            .accept_helper(&listener)
            .expect("same-user helper should be accepted");
        assert!(server.peer_addr().is_ok());
        assert!(client.peer_addr().is_ok());
        drop(server);
        drop(client);
        drop(listener);
        drop(session);
        fs::remove_dir_all(runtime).expect("runtime test directory should be removed");
    }
}
