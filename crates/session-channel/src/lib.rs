mod app_instance;

pub use app_instance::{
    AppInstanceAuthenticator, AppInstanceChannel, AppInstanceChannelFuture, AppInstanceEndpoint,
    AppInstanceFailure, AppInstanceFuture, AppInstanceHandler, AppInstanceIdentity,
    AppInstanceOutcome, AppInstanceRequest, AppInstanceResponse, AppInstanceServer,
    AppInstanceServerSettings, AppRegistrationCapabilities, ExactAppInstanceAuthenticator,
    UnixAppInstanceChannel,
};

use std::{
    env,
    error::Error as StdError,
    ffi::{OsStr, OsString},
    fmt::{self, Display, Formatter},
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Cursor, ErrorKind, Read, Write},
    mem::{MaybeUninit, size_of},
    os::fd::{AsRawFd, RawFd},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::UnixListener as StdUnixListener,
    },
    path::{Path, PathBuf},
    time::Duration,
};

use ciborium::{de::from_reader, ser::into_writer};
use getrandom::fill;
use libc::{SO_PEERCRED, SOL_SOCKET, geteuid, getsockopt, socklen_t, ucred as UserCredentials};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use termfilechooser_domain::{LocalPath, PortalRequest, RequestId, SelectedFiles, SelectionLimits};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    time::timeout,
};
use tracing::{debug, error, trace, warn};

const PRIVATE_ROOT_NAME: &str = "termfilechooser-rs";
const SOCKET_NAME: &str = "channel.sock";
const BOOTSTRAP_NAME: &str = "helper.bootstrap";
const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
const PRIVATE_FILE_MODE: u32 = 0o600;
const MAX_BOOTSTRAP_BYTES: usize = 65_536;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionChannelError {
    RuntimeUnavailable,
    UnsafeRuntimeDirectory,
    SessionAlreadyExists,
    EntropyUnavailable,
    BootstrapInvalid,
    PeerCredentialsUnavailable,
    PeerUserMismatch,
    AuthenticationFailed,
    AppInstanceOffline,
    DuplicateInstance,
    UnexpectedMessage,
    IdentifierMismatch,
    FrameTooLarge,
    ProtocolIo(ErrorKind),
    Timeout,
}

impl SessionChannelError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::RuntimeUnavailable => "runtime_unavailable",
            Self::UnsafeRuntimeDirectory => "unsafe_runtime_directory",
            Self::SessionAlreadyExists => "session_already_exists",
            Self::EntropyUnavailable => "entropy_unavailable",
            Self::BootstrapInvalid => "bootstrap_invalid",
            Self::PeerCredentialsUnavailable => "peer_credentials_unavailable",
            Self::PeerUserMismatch => "peer_user_mismatch",
            Self::AuthenticationFailed => "authentication_failed",
            Self::AppInstanceOffline => "app_instance_offline",
            Self::DuplicateInstance => "duplicate_instance",
            Self::UnexpectedMessage => "unexpected_message",
            Self::IdentifierMismatch => "identifier_mismatch",
            Self::FrameTooLarge => "frame_too_large",
            Self::ProtocolIo(_) => "protocol_io",
            Self::Timeout => "timeout",
        }
    }
}

impl Display for SessionChannelError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::RuntimeUnavailable => "XDG_RUNTIME_DIR is unavailable",
            Self::UnsafeRuntimeDirectory => "runtime directory permissions are unsafe",
            Self::SessionAlreadyExists => "session channel directory already exists",
            Self::EntropyUnavailable => "secure random bytes are unavailable",
            Self::BootstrapInvalid => "session bootstrap is invalid or unsafe",
            Self::PeerCredentialsUnavailable => "Unix peer credentials are unavailable",
            Self::PeerUserMismatch => "Unix peer belongs to a different user",
            Self::AuthenticationFailed => "session one-time credential was rejected",
            Self::AppInstanceOffline => "managed app instance is offline",
            Self::DuplicateInstance => "managed app instance registration is ambiguous",
            Self::UnexpectedMessage => "session message arrived in an invalid order",
            Self::IdentifierMismatch => "session or request identifier does not match",
            Self::FrameTooLarge => "session frame exceeds the configured limit",
            Self::ProtocolIo(kind) => {
                return write!(formatter, "session channel I/O failed: {kind}");
            }
            Self::Timeout => "session channel timed out",
        };
        formatter.write_str(message)
    }
}

impl StdError for SessionChannelError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionErrorCode {
    InvalidTask,
    ManagerFailed,
    Internal,
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(transparent)]
pub struct SessionId(String);

impl SessionId {
    fn random() -> Result<Self, SessionChannelError> {
        let mut bytes = [0_u8; 16];
        fill(&mut bytes).map_err(|_| SessionChannelError::EntropyUnavailable)?;
        let value = bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutorCandidate {
    pub id: String,
    pub display_name: String,
    pub command: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChooserSettings {
    pub default_directory: LocalPath,
    pub interaction_timeout_ms: u64,
}

pub type TaskLimits = SelectionLimits;

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecuteTask {
    pub request: PortalRequest,
    pub candidates: Vec<ExecutorCandidate>,
    pub chooser: ChooserSettings,
    pub limits: TaskLimits,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "status", content = "value")]
pub enum ExecutionResult {
    Selected(SelectedFiles),
    Cancelled,
    Failed(ExecutionErrorCode),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BootstrapDocument {
    session_id: SessionId,
    request_id: RequestId,
    endpoint: Vec<u8>,
    credential: Vec<u8>,
    log_level: String,
    ipc_timeout_ms: u64,
    max_frame_bytes: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachMessage {
    session_id: SessionId,
    request_id: RequestId,
    credential: Vec<u8>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecuteTaskMessage {
    session_id: SessionId,
    request_id: RequestId,
    task: ExecuteTask,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecutionResultMessage {
    session_id: SessionId,
    request_id: RequestId,
    result: ExecutionResult,
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "type",
    content = "message",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum SessionMessage {
    Attach(AttachMessage),
    ExecuteTask(Box<ExecuteTaskMessage>),
    ExecutionResult(ExecutionResultMessage),
}

pub(crate) struct FrameCodec {
    max_frame_bytes: usize,
}

pub struct SessionBootstrap {
    argument: OsString,
}

pub struct SessionChannel {
    listener: UnixListener,
    directory: PathBuf,
    session_id: SessionId,
    request_id: RequestId,
    credential: Vec<u8>,
    request_start_timeout: Duration,
    ipc_timeout: Duration,
    max_frame_bytes: usize,
}

struct SessionDirectoryGuard {
    path: PathBuf,
    active: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ClientPhase {
    AwaitingTask,
    AwaitingResult,
    Complete,
}

pub struct SessionClient {
    stream: UnixStream,
    session_id: SessionId,
    request_id: RequestId,
    log_level: String,
    ipc_timeout: Duration,
    max_frame_bytes: usize,
    phase: ClientPhase,
}

pub struct OpenedSession {
    pub channel: SessionChannel,
    pub bootstrap: SessionBootstrap,
}

impl SessionBootstrap {
    pub fn argument(&self) -> &OsStr {
        &self.argument
    }
}

pub trait SessionChannelFactory: Send + Sync {
    fn open(&self, request_id: RequestId) -> Result<OpenedSession, SessionChannelError>;
}

pub struct SessionChannelSettings {
    request_start_timeout: Duration,
    ipc_timeout: Duration,
    max_frame_bytes: usize,
    log_level: String,
}

pub struct UnixSessionChannelFactory {
    runtime_directory: PathBuf,
    settings: SessionChannelSettings,
}

impl SessionChannelSettings {
    pub fn new(
        request_start_timeout: Duration,
        ipc_timeout: Duration,
        max_frame_bytes: usize,
        log_level: impl Into<String>,
    ) -> Self {
        Self {
            request_start_timeout,
            ipc_timeout,
            max_frame_bytes,
            log_level: log_level.into(),
        }
    }
}

impl UnixSessionChannelFactory {
    pub fn from_runtime_environment(
        settings: SessionChannelSettings,
    ) -> Result<Self, SessionChannelError> {
        let runtime_directory = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .ok_or(SessionChannelError::RuntimeUnavailable)?;
        Ok(Self::new(runtime_directory, settings))
    }

    pub fn new(runtime_directory: impl Into<PathBuf>, settings: SessionChannelSettings) -> Self {
        Self {
            runtime_directory: runtime_directory.into(),
            settings,
        }
    }
}

impl SessionChannelFactory for UnixSessionChannelFactory {
    fn open(&self, request_id: RequestId) -> Result<OpenedSession, SessionChannelError> {
        validate_runtime_directory(&self.runtime_directory)?;
        if !valid_log_level(&self.settings.log_level) {
            return Err(SessionChannelError::BootstrapInvalid);
        }
        if self.settings.max_frame_bytes == 0 || self.settings.max_frame_bytes > u32::MAX as usize {
            return Err(SessionChannelError::FrameTooLarge);
        }
        let private_root = self.runtime_directory.join(PRIVATE_ROOT_NAME);
        create_private_directory(&private_root)?;
        let session_id = SessionId::random()?;
        let directory = private_root.join(format!("session-{}", session_id.as_str()));
        let mut builder = DirBuilder::new();
        builder.mode(PRIVATE_DIRECTORY_MODE);
        builder.create(&directory).map_err(|error| {
            if error.kind() == ErrorKind::AlreadyExists {
                SessionChannelError::SessionAlreadyExists
            } else {
                SessionChannelError::ProtocolIo(error.kind())
            }
        })?;
        let cleanup = SessionDirectoryGuard::new(directory.clone());

        let socket_path = directory.join(SOCKET_NAME);
        let std_listener = StdUnixListener::bind(&socket_path)
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(PRIVATE_FILE_MODE))
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        std_listener
            .set_nonblocking(true)
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        let listener = UnixListener::from_std(std_listener)
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        let mut credential = vec![0_u8; 32];
        fill(&mut credential).map_err(|_| SessionChannelError::EntropyUnavailable)?;
        let document = BootstrapDocument {
            session_id: session_id.clone(),
            request_id: request_id.clone(),
            endpoint: socket_path.as_os_str().as_bytes().to_vec(),
            credential: credential.clone(),
            log_level: self.settings.log_level.clone(),
            ipc_timeout_ms: self.settings.ipc_timeout.as_millis().min(u64::MAX as u128) as u64,
            max_frame_bytes: self.settings.max_frame_bytes,
        };
        let bootstrap_path = directory.join(BOOTSTRAP_NAME);
        write_bootstrap(&bootstrap_path, &document)?;
        let opened = OpenedSession {
            channel: SessionChannel {
                listener,
                directory,
                session_id,
                request_id,
                credential,
                request_start_timeout: self.settings.request_start_timeout,
                ipc_timeout: self.settings.ipc_timeout,
                max_frame_bytes: self.settings.max_frame_bytes,
            },
            bootstrap: SessionBootstrap {
                argument: bootstrap_path.into_os_string(),
            },
        };
        cleanup.disarm();
        Ok(opened)
    }
}

impl SessionChannel {
    pub async fn exchange(
        self,
        task: ExecuteTask,
        interaction_timeout: Option<Duration>,
    ) -> Result<ExecutionResult, SessionChannelError> {
        if task.request.request_id != self.request_id {
            return Err(SessionChannelError::IdentifierMismatch);
        }
        debug!(request_id = %self.request_id.as_str(), "waiting for helper session attach");
        let (mut stream, _) = timeout(self.request_start_timeout, self.listener.accept())
            .await
            .map_err(|_| SessionChannelError::Timeout)?
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        validate_peer(stream.as_raw_fd())?;
        let codec = FrameCodec {
            max_frame_bytes: self.max_frame_bytes,
        };
        let attach = timeout(self.ipc_timeout, codec.read_message(&mut stream))
            .await
            .map_err(|_| SessionChannelError::Timeout)??
            .ok_or(SessionChannelError::UnexpectedMessage)?;
        match attach {
            SessionMessage::Attach(message) => {
                self.validate_ids(&message.session_id, &message.request_id)?;
                if !credentials_equal(&message.credential, &self.credential) {
                    warn!(
                        request_id = %self.request_id.as_str(),
                        error_code = "authentication_failed",
                        "helper session attach rejected"
                    );
                    return Err(SessionChannelError::AuthenticationFailed);
                }
                trace!(request_id = %self.request_id.as_str(), "helper session attached");
            }
            _ => return Err(SessionChannelError::UnexpectedMessage),
        }
        let request = SessionMessage::ExecuteTask(Box::new(ExecuteTaskMessage {
            session_id: self.session_id.clone(),
            request_id: self.request_id.clone(),
            task,
        }));
        timeout(self.ipc_timeout, codec.write_message(&mut stream, &request))
            .await
            .map_err(|_| SessionChannelError::Timeout)??;
        trace!(
            request_id = %self.request_id.as_str(),
            phase = "task_sent",
            "session message exchanged"
        );
        let response = match interaction_timeout {
            Some(result_timeout) => timeout(result_timeout, codec.read_message(&mut stream))
                .await
                .map_err(|_| SessionChannelError::Timeout)??,
            None => codec.read_message(&mut stream).await?,
        }
        .ok_or(SessionChannelError::UnexpectedMessage)?;
        match response {
            SessionMessage::ExecutionResult(message) => {
                self.validate_ids(&message.session_id, &message.request_id)?;
                debug!(
                    request_id = %self.request_id.as_str(),
                    phase = "result_received",
                    "helper session completed"
                );
                Ok(message.result)
            }
            _ => Err(SessionChannelError::UnexpectedMessage),
        }
    }

    fn validate_ids(
        &self,
        session_id: &SessionId,
        request_id: &RequestId,
    ) -> Result<(), SessionChannelError> {
        if *session_id != self.session_id || *request_id != self.request_id {
            return Err(SessionChannelError::IdentifierMismatch);
        }
        Ok(())
    }
}

impl Drop for SessionChannel {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.directory)
            && error.kind() != ErrorKind::NotFound
        {
            error!(
                request_id = %self.request_id.as_str(),
                error_kind = ?error.kind(),
                "session resources could not be removed"
            );
        }
    }
}

impl SessionDirectoryGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(mut self) {
        self.active = false;
    }
}

impl Drop for SessionDirectoryGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

impl SessionClient {
    pub async fn connect(bootstrap_path: impl AsRef<Path>) -> Result<Self, SessionChannelError> {
        let document = read_bootstrap(bootstrap_path.as_ref())?;
        if !valid_log_level(&document.log_level) {
            return Err(SessionChannelError::BootstrapInvalid);
        }
        let endpoint = PathBuf::from(OsString::from_vec(document.endpoint));
        let stream = UnixStream::connect(endpoint)
            .await
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        validate_peer(stream.as_raw_fd())?;
        let mut client = Self {
            stream,
            session_id: document.session_id,
            request_id: document.request_id,
            log_level: document.log_level,
            ipc_timeout: Duration::from_millis(document.ipc_timeout_ms),
            max_frame_bytes: document.max_frame_bytes,
            phase: ClientPhase::AwaitingTask,
        };
        let message = SessionMessage::Attach(AttachMessage {
            session_id: client.session_id.clone(),
            request_id: client.request_id.clone(),
            credential: document.credential,
        });
        let codec = client.codec();
        timeout(
            client.ipc_timeout,
            codec.write_message(&mut client.stream, &message),
        )
        .await
        .map_err(|_| SessionChannelError::Timeout)??;
        trace!(request_id = %client.request_id.as_str(), "helper session attach sent");
        Ok(client)
    }

    pub fn log_level(&self) -> &str {
        &self.log_level
    }

    pub fn request_id(&self) -> &RequestId {
        &self.request_id
    }

    pub async fn receive_task(&mut self) -> Result<ExecuteTask, SessionChannelError> {
        if self.phase != ClientPhase::AwaitingTask {
            return Err(SessionChannelError::UnexpectedMessage);
        }
        let codec = self.codec();
        let message = timeout(self.ipc_timeout, codec.read_message(&mut self.stream))
            .await
            .map_err(|_| SessionChannelError::Timeout)??
            .ok_or(SessionChannelError::UnexpectedMessage)?;
        let SessionMessage::ExecuteTask(message) = message else {
            return Err(SessionChannelError::UnexpectedMessage);
        };
        self.validate_ids(&message.session_id, &message.request_id)?;
        if message.task.request.request_id != self.request_id {
            return Err(SessionChannelError::IdentifierMismatch);
        }
        self.phase = ClientPhase::AwaitingResult;
        trace!(
            request_id = %self.request_id.as_str(),
            phase = "task_received",
            "session message received"
        );
        Ok(message.task)
    }

    pub async fn send_result(
        &mut self,
        result: ExecutionResult,
    ) -> Result<(), SessionChannelError> {
        if self.phase != ClientPhase::AwaitingResult {
            return Err(SessionChannelError::UnexpectedMessage);
        }
        let codec = self.codec();
        let message = SessionMessage::ExecutionResult(ExecutionResultMessage {
            session_id: self.session_id.clone(),
            request_id: self.request_id.clone(),
            result,
        });
        timeout(
            self.ipc_timeout,
            codec.write_message(&mut self.stream, &message),
        )
        .await
        .map_err(|_| SessionChannelError::Timeout)??;
        self.phase = ClientPhase::Complete;
        debug!(
            request_id = %self.request_id.as_str(),
            phase = "result_sent",
            "helper session result sent"
        );
        Ok(())
    }

    fn codec(&self) -> FrameCodec {
        FrameCodec {
            max_frame_bytes: self.max_frame_bytes,
        }
    }

    fn validate_ids(
        &self,
        session_id: &SessionId,
        request_id: &RequestId,
    ) -> Result<(), SessionChannelError> {
        if *session_id != self.session_id || *request_id != self.request_id {
            return Err(SessionChannelError::IdentifierMismatch);
        }
        Ok(())
    }
}

impl FrameCodec {
    pub(crate) async fn read_message<T>(
        &self,
        stream: &mut UnixStream,
    ) -> Result<Option<T>, SessionChannelError>
    where
        T: DeserializeOwned,
    {
        let mut first = [0_u8; 1];
        let read = stream
            .read(&mut first)
            .await
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        if read == 0 {
            return Ok(None);
        }
        let mut length_bytes = [0_u8; 4];
        length_bytes[0] = first[0];
        stream
            .read_exact(&mut length_bytes[1..])
            .await
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        let length = u32::from_be_bytes(length_bytes) as usize;
        if length == 0 || length > self.max_frame_bytes {
            return Err(SessionChannelError::FrameTooLarge);
        }
        let mut payload = vec![0_u8; length];
        stream
            .read_exact(&mut payload)
            .await
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        let mut cursor = Cursor::new(payload.as_slice());
        let message =
            from_reader(&mut cursor).map_err(|_| SessionChannelError::UnexpectedMessage)?;
        if cursor.position() != length as u64 {
            return Err(SessionChannelError::UnexpectedMessage);
        }
        Ok(Some(message))
    }

    pub(crate) async fn write_message<T>(
        &self,
        stream: &mut UnixStream,
        message: &T,
    ) -> Result<(), SessionChannelError>
    where
        T: Serialize,
    {
        let mut payload = Vec::new();
        into_writer(message, &mut payload).map_err(|_| SessionChannelError::UnexpectedMessage)?;
        if payload.is_empty()
            || payload.len() > self.max_frame_bytes
            || payload.len() > u32::MAX as usize
        {
            return Err(SessionChannelError::FrameTooLarge);
        }
        let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&payload);
        stream
            .write_all(&frame)
            .await
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))
    }
}

fn validate_runtime_directory(path: &Path) -> Result<(), SessionChannelError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|_| SessionChannelError::UnsafeRuntimeDirectory)?;
    if !metadata.is_dir()
        || metadata.uid() != unsafe { geteuid() }
        || metadata.mode() & 0o777 != PRIVATE_DIRECTORY_MODE
    {
        return Err(SessionChannelError::UnsafeRuntimeDirectory);
    }
    Ok(())
}

pub(crate) fn create_private_directory(path: &Path) -> Result<(), SessionChannelError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.file_type().is_dir()
                || metadata.uid() != unsafe { geteuid() }
                || metadata.mode() & 0o777 != PRIVATE_DIRECTORY_MODE
            {
                return Err(SessionChannelError::UnsafeRuntimeDirectory);
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.mode(PRIVATE_DIRECTORY_MODE);
            builder
                .create(path)
                .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        }
        Err(error) => return Err(SessionChannelError::ProtocolIo(error.kind())),
    }
    Ok(())
}

fn write_bootstrap(path: &Path, document: &BootstrapDocument) -> Result<(), SessionChannelError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PRIVATE_FILE_MODE)
        .open(path)
        .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
    let mut bytes = Vec::new();
    into_writer(document, &mut bytes).map_err(|_| SessionChannelError::BootstrapInvalid)?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))
}

fn read_bootstrap(path: &Path) -> Result<BootstrapDocument, SessionChannelError> {
    let metadata = fs::symlink_metadata(path).map_err(|_| SessionChannelError::BootstrapInvalid)?;
    let parent = path.parent().ok_or(SessionChannelError::BootstrapInvalid)?;
    let parent_metadata =
        fs::symlink_metadata(parent).map_err(|_| SessionChannelError::BootstrapInvalid)?;
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { geteuid() }
        || metadata.mode() & 0o777 != PRIVATE_FILE_MODE
        || !parent_metadata.file_type().is_dir()
        || parent_metadata.uid() != unsafe { geteuid() }
        || parent_metadata.mode() & 0o777 != PRIVATE_DIRECTORY_MODE
    {
        return Err(SessionChannelError::BootstrapInvalid);
    }
    let mut file = File::open(path).map_err(|_| SessionChannelError::BootstrapInvalid)?;
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take((MAX_BOOTSTRAP_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| SessionChannelError::BootstrapInvalid)?;
    if bytes.is_empty() || bytes.len() > MAX_BOOTSTRAP_BYTES {
        return Err(SessionChannelError::BootstrapInvalid);
    }
    let mut cursor = Cursor::new(bytes.as_slice());
    let document: BootstrapDocument =
        from_reader(&mut cursor).map_err(|_| SessionChannelError::BootstrapInvalid)?;
    if cursor.position() != bytes.len() as u64 {
        return Err(SessionChannelError::BootstrapInvalid);
    }
    if document.credential.len() != 32
        || document.endpoint.is_empty()
        || document.max_frame_bytes == 0
        || document.max_frame_bytes > u32::MAX as usize
    {
        return Err(SessionChannelError::BootstrapInvalid);
    }
    Ok(document)
}

pub(crate) fn credentials_equal(received: &[u8], expected: &[u8]) -> bool {
    if received.len() != expected.len() {
        return false;
    }
    received
        .iter()
        .zip(expected)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

fn valid_log_level(value: &str) -> bool {
    matches!(value, "error" | "warn" | "info" | "debug" | "trace")
}

pub(crate) fn validate_peer(fd: RawFd) -> Result<(), SessionChannelError> {
    let mut credentials = MaybeUninit::<UserCredentials>::uninit();
    let mut length = size_of::<UserCredentials>() as socklen_t;
    let result = unsafe {
        getsockopt(
            fd,
            SOL_SOCKET,
            SO_PEERCRED,
            credentials.as_mut_ptr().cast(),
            &mut length,
        )
    };
    if result != 0 || length as usize != size_of::<UserCredentials>() {
        return Err(SessionChannelError::PeerCredentialsUnavailable);
    }
    let credentials = unsafe { credentials.assume_init() };
    if credentials.uid != unsafe { geteuid() } {
        return Err(SessionChannelError::PeerUserMismatch);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        env::temp_dir,
        fs,
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use ciborium::{de::from_reader, ser::into_writer};
    use serde::{Deserialize, Serialize};
    use termfilechooser_domain::{
        LocalPath, PortalRequest, RequestId, RequestMode, RequestOptions,
    };
    use tokio::{io::AsyncWriteExt, net::UnixStream, task::spawn, time::sleep};

    use super::{
        ChooserSettings, ExecuteTask, ExecutionResult, ExecutorCandidate, SessionChannelError,
        SessionChannelFactory, SessionChannelSettings, SessionClient, TaskLimits,
        UnixSessionChannelFactory,
    };

    #[derive(Deserialize, Serialize)]
    struct BootstrapFixture {
        session_id: String,
        request_id: String,
        endpoint: Vec<u8>,
        credential: Vec<u8>,
        log_level: String,
        ipc_timeout_ms: u64,
        max_frame_bytes: usize,
    }

    #[derive(Serialize)]
    struct LegacyBootstrapFixture {
        session_id: String,
        request_id: String,
        endpoint: Vec<u8>,
        credential: Vec<u8>,
        ipc_timeout_ms: u64,
        max_frame_bytes: usize,
    }

    fn temporary_directory() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        let path = temp_dir().join(format!("tfch-{stamp}"));
        fs::create_dir(&path).expect("runtime directory should be created");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
            .expect("runtime directory should be private");
        path
    }

    fn channel_factory(
        runtime_directory: &PathBuf,
        request_start_timeout: Duration,
        ipc_timeout: Duration,
        max_frame_bytes: usize,
    ) -> UnixSessionChannelFactory {
        UnixSessionChannelFactory::new(
            runtime_directory,
            SessionChannelSettings::new(
                request_start_timeout,
                ipc_timeout,
                max_frame_bytes,
                "debug",
            ),
        )
    }

    fn request(request_id: RequestId) -> PortalRequest {
        PortalRequest {
            request_id,
            app_id: "test.app".to_owned(),
            parent_window: String::new(),
            title: "Choose".to_owned(),
            mode: RequestMode::OpenFile,
            options: RequestOptions {
                accept_label: None,
                modal: false,
                multiple: false,
                directory: false,
                writable: false,
                filters: Vec::new(),
                current_filter: None,
                choices: Vec::new(),
                current_folder: None,
                current_name: None,
                current_file: None,
            },
        }
    }

    fn task(request_id: RequestId) -> ExecuteTask {
        ExecuteTask {
            request: request(request_id),
            candidates: vec![ExecutorCandidate {
                id: "files".to_owned(),
                display_name: "Files".to_owned(),
                command: vec!["manager".to_owned(), "{result_file}".to_owned()],
            }],
            chooser: ChooserSettings {
                default_directory: LocalPath::new("/tmp"),
                interaction_timeout_ms: 0,
            },
            limits: TaskLimits::new(256, 4096),
        }
    }

    fn read_bootstrap_fixture(path: &PathBuf) -> BootstrapFixture {
        let bytes = fs::read(path).expect("bootstrap should read");
        from_reader(bytes.as_slice()).expect("bootstrap should decode")
    }

    fn write_bootstrap_fixture(path: &PathBuf, document: &BootstrapFixture) {
        let mut bytes = Vec::new();
        into_writer(document, &mut bytes).expect("bootstrap should encode");
        fs::write(path, bytes).expect("bootstrap should be replaced");
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .expect("bootstrap should remain private");
    }

    #[tokio::test]
    async fn helper_attaches_receives_the_daemon_snapshot_and_returns_a_result() {
        let runtime = temporary_directory();
        let factory = channel_factory(
            &runtime,
            Duration::from_secs(2),
            Duration::from_secs(2),
            65_536,
        );
        let request_id = RequestId::from_bytes([3; 16]);
        let opened = factory
            .open(request_id.clone())
            .expect("channel should open");
        let bootstrap = PathBuf::from(opened.bootstrap.argument());
        let session_directory = bootstrap
            .parent()
            .expect("bootstrap should have a parent")
            .to_path_buf();
        assert_eq!(
            fs::metadata(&session_directory)
                .expect("session directory should exist")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&bootstrap)
                .expect("bootstrap should exist")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let request_task = task(request_id);
        let server = spawn(async move {
            opened
                .channel
                .exchange(request_task, Some(Duration::from_secs(2)))
                .await
        });
        let mut helper = SessionClient::connect(bootstrap)
            .await
            .expect("helper should authenticate");
        assert_eq!(helper.log_level(), "debug");
        let received = helper
            .receive_task()
            .await
            .expect("task should be received");
        assert_eq!(received.candidates[0].id, "files");
        helper
            .send_result(ExecutionResult::Cancelled)
            .await
            .expect("result should be sent");
        assert!(matches!(
            helper.receive_task().await,
            Err(SessionChannelError::UnexpectedMessage)
        ));
        assert_eq!(
            helper.send_result(ExecutionResult::Cancelled).await,
            Err(SessionChannelError::UnexpectedMessage)
        );
        assert_eq!(
            server.await.expect("server task should finish"),
            Ok(ExecutionResult::Cancelled)
        );
        assert!(!session_directory.exists());
        fs::remove_dir_all(runtime).expect("runtime directory should be removed");
    }

    #[tokio::test]
    async fn helper_rejects_missing_or_unknown_bootstrap_log_levels() {
        for missing_level in [false, true] {
            let runtime = temporary_directory();
            let factory = channel_factory(
                &runtime,
                Duration::from_secs(2),
                Duration::from_secs(2),
                65_536,
            );
            let opened = factory
                .open(RequestId::from_bytes([12; 16]))
                .expect("channel should open");
            let bootstrap = PathBuf::from(opened.bootstrap.argument());
            let mut document = read_bootstrap_fixture(&bootstrap);
            if missing_level {
                let legacy = LegacyBootstrapFixture {
                    session_id: document.session_id,
                    request_id: document.request_id,
                    endpoint: document.endpoint,
                    credential: document.credential,
                    ipc_timeout_ms: document.ipc_timeout_ms,
                    max_frame_bytes: document.max_frame_bytes,
                };
                let mut bytes = Vec::new();
                into_writer(&legacy, &mut bytes).expect("legacy bootstrap should encode");
                fs::write(&bootstrap, bytes).expect("legacy bootstrap should replace fixture");
                fs::set_permissions(&bootstrap, fs::Permissions::from_mode(0o600))
                    .expect("bootstrap should remain private");
            } else {
                document.log_level = "verbose".to_owned();
                write_bootstrap_fixture(&bootstrap, &document);
            }
            assert_eq!(
                SessionClient::connect(&bootstrap).await.err(),
                Some(SessionChannelError::BootstrapInvalid)
            );
            drop(opened.channel);
            fs::remove_dir_all(runtime).expect("runtime directory should be removed");
        }
    }

    #[tokio::test]
    async fn disabled_interaction_timeout_is_not_limited_by_the_ipc_timeout() {
        let runtime = temporary_directory();
        let factory = channel_factory(
            &runtime,
            Duration::from_secs(2),
            Duration::from_secs(1),
            65_536,
        );
        let request_id = RequestId::from_bytes([10; 16]);
        let opened = factory
            .open(request_id.clone())
            .expect("channel should open");
        let bootstrap = PathBuf::from(opened.bootstrap.argument());
        let request_task = task(request_id);
        let server = spawn(async move { opened.channel.exchange(request_task, None).await });
        let mut helper = SessionClient::connect(bootstrap)
            .await
            .expect("helper should authenticate");
        let _received = helper
            .receive_task()
            .await
            .expect("task should be received within the IPC timeout");
        sleep(Duration::from_millis(1_100)).await;
        helper
            .send_result(ExecutionResult::Cancelled)
            .await
            .expect("result should be sent");
        assert_eq!(
            server.await.expect("server task should finish"),
            Ok(ExecutionResult::Cancelled)
        );
        fs::remove_dir_all(runtime).expect("runtime directory should be removed");
    }

    #[tokio::test]
    async fn an_invalid_one_time_credential_is_rejected() {
        let runtime = temporary_directory();
        let factory = channel_factory(
            &runtime,
            Duration::from_secs(2),
            Duration::from_secs(2),
            65_536,
        );
        let request_id = RequestId::from_bytes([4; 16]);
        let opened = factory
            .open(request_id.clone())
            .expect("channel should open");
        let bootstrap = PathBuf::from(opened.bootstrap.argument());
        let mut document = read_bootstrap_fixture(&bootstrap);
        assert!(!document.session_id.is_empty());
        assert!(!document.request_id.is_empty());
        assert!(!document.endpoint.is_empty());
        assert!(document.ipc_timeout_ms > 0);
        assert!(document.max_frame_bytes > 0);
        document.credential.fill(0);
        write_bootstrap_fixture(&bootstrap, &document);
        let request_task = task(request_id);
        let server = spawn(async move {
            opened
                .channel
                .exchange(request_task, Some(Duration::from_secs(2)))
                .await
        });
        let helper = SessionClient::connect(bootstrap)
            .await
            .expect("helper should connect before credential validation");
        drop(helper);
        assert_eq!(
            server.await.expect("server task should finish"),
            Err(SessionChannelError::AuthenticationFailed)
        );
        fs::remove_dir_all(runtime).expect("runtime directory should be removed");
    }

    #[tokio::test]
    async fn mismatched_session_and_request_ids_are_rejected() {
        for mismatch_session_id in [true, false] {
            let runtime = temporary_directory();
            let factory = channel_factory(
                &runtime,
                Duration::from_secs(2),
                Duration::from_secs(2),
                65_536,
            );
            let request_id = RequestId::from_bytes([9; 16]);
            let opened = factory
                .open(request_id.clone())
                .expect("channel should open");
            let bootstrap = PathBuf::from(opened.bootstrap.argument());
            let mut document = read_bootstrap_fixture(&bootstrap);
            if mismatch_session_id {
                document.session_id = "0".repeat(32);
            } else {
                document.request_id = "0".repeat(32);
            }
            write_bootstrap_fixture(&bootstrap, &document);
            let request_task = task(request_id);
            let server = spawn(async move {
                opened
                    .channel
                    .exchange(request_task, Some(Duration::from_secs(2)))
                    .await
            });
            let helper = SessionClient::connect(bootstrap)
                .await
                .expect("helper should attach before IDs are checked");
            drop(helper);
            assert_eq!(
                server.await.expect("server task should finish"),
                Err(SessionChannelError::IdentifierMismatch)
            );
            fs::remove_dir_all(runtime).expect("runtime directory should be removed");
        }
    }

    #[tokio::test]
    async fn wrong_message_order_is_rejected_and_channel_drop_removes_bootstrap() {
        let runtime = temporary_directory();
        let factory = channel_factory(
            &runtime,
            Duration::from_secs(2),
            Duration::from_secs(2),
            65_536,
        );
        let request_id = RequestId::from_bytes([5; 16]);
        let opened = factory
            .open(request_id.clone())
            .expect("channel should open");
        let bootstrap = PathBuf::from(opened.bootstrap.argument());
        let session_directory = bootstrap
            .parent()
            .expect("bootstrap should have a parent")
            .to_path_buf();
        let stream = UnixStream::connect(session_directory.join("channel.sock"))
            .await
            .expect("helper should connect");
        let server = spawn(async move {
            opened
                .channel
                .exchange(task(request_id), Some(Duration::from_secs(2)))
                .await
        });
        drop(stream);
        assert!(server.await.expect("server task should finish").is_err());
        assert!(!session_directory.exists());
        fs::remove_dir_all(runtime).expect("runtime directory should be removed");
    }

    #[tokio::test]
    async fn oversized_length_prefix_is_rejected() {
        let runtime = temporary_directory();
        let factory = channel_factory(&runtime, Duration::from_secs(2), Duration::from_secs(2), 8);
        let request_id = RequestId::from_bytes([6; 16]);
        let opened = factory
            .open(request_id.clone())
            .expect("channel should open");
        let bootstrap = PathBuf::from(opened.bootstrap.argument());
        let session_directory = bootstrap.parent().expect("bootstrap should have parent");
        let server = spawn(async move {
            opened
                .channel
                .exchange(task(request_id), Some(Duration::from_secs(2)))
                .await
        });
        let mut stream = UnixStream::connect(session_directory.join("channel.sock"))
            .await
            .expect("helper should connect");
        stream
            .write_all(&100_u32.to_be_bytes())
            .await
            .expect("length prefix should be written");
        drop(stream);
        assert_eq!(
            server.await.expect("server task should finish"),
            Err(SessionChannelError::FrameTooLarge)
        );
        fs::remove_dir_all(runtime).expect("runtime directory should be removed");
    }
}
