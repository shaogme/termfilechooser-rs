use std::{
    collections::{HashSet, VecDeque},
    error::Error as StdError,
    fmt::{self, Display, Formatter},
    fs,
    future::Future,
    io::ErrorKind,
    os::fd::AsRawFd,
    os::unix::{fs::PermissionsExt, net::UnixListener as StdUnixListener},
    path::{Path, PathBuf},
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use getrandom::fill;
use serde::{Deserialize, Serialize};
use termfilechooser_domain::{GrantValidatedSelection, PortalRequest, RequestId};
use tokio::{
    net::{UnixListener, UnixStream},
    pin, select,
    task::JoinSet,
    time::timeout,
};

use super::{
    FrameCodec, SessionChannelError, create_private_directory, credentials_equal, validate_peer,
};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppRegistrationCapabilities {
    pub protocol_version: u16,
    pub grant_validated_results: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppInstanceIdentity {
    app_id: String,
    instance_id: String,
}

impl AppInstanceIdentity {
    pub fn new(
        app_id: impl Into<String>,
        instance_id: impl Into<String>,
    ) -> Result<Self, SessionChannelError> {
        let identity = Self {
            app_id: app_id.into(),
            instance_id: instance_id.into(),
        };
        if identity.app_id.is_empty()
            || identity.instance_id.is_empty()
            || identity.app_id.len() > 4096
            || identity.instance_id.len() > 4096
            || identity.app_id.contains('\0')
            || identity.instance_id.contains('\0')
        {
            return Err(SessionChannelError::BootstrapInvalid);
        }
        Ok(identity)
    }

    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }
}

pub trait AppInstanceAuthenticator: Send + Sync {
    fn authenticate(
        &self,
        expected: &AppInstanceIdentity,
        registered: &AppInstanceIdentity,
        capabilities: &AppRegistrationCapabilities,
    ) -> bool;
}

pub struct ExactAppInstanceAuthenticator;

impl AppInstanceAuthenticator for ExactAppInstanceAuthenticator {
    fn authenticate(
        &self,
        expected: &AppInstanceIdentity,
        registered: &AppInstanceIdentity,
        capabilities: &AppRegistrationCapabilities,
    ) -> bool {
        expected == registered
            && capabilities.protocol_version == 1
            && capabilities.grant_validated_results
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AppInstanceServerSettings {
    max_frame_bytes: usize,
    request_timeout: Duration,
}

impl AppInstanceServerSettings {
    pub fn new(
        max_frame_bytes: usize,
        request_timeout: Duration,
    ) -> Result<Self, SessionChannelError> {
        Self {
            max_frame_bytes,
            request_timeout,
        }
        .validate()
    }

    pub const fn max_frame_bytes(self) -> usize {
        self.max_frame_bytes
    }

    pub const fn request_timeout(self) -> Duration {
        self.request_timeout
    }

    fn validate(self) -> Result<Self, SessionChannelError> {
        if self.max_frame_bytes == 0 || self.max_frame_bytes > u32::MAX as usize {
            return Err(SessionChannelError::FrameTooLarge);
        }
        Ok(self)
    }
}

#[derive(Clone, Debug)]
pub struct AppInstanceEndpoint {
    identity: AppInstanceIdentity,
    socket_path: PathBuf,
    credential: Vec<u8>,
    settings: AppInstanceServerSettings,
}

impl AppInstanceEndpoint {
    pub fn new(
        identity: AppInstanceIdentity,
        socket_path: impl Into<PathBuf>,
        credential: Vec<u8>,
        settings: AppInstanceServerSettings,
    ) -> Result<Self, SessionChannelError> {
        if credential.len() != 32 {
            return Err(SessionChannelError::BootstrapInvalid);
        }
        Ok(Self {
            identity,
            socket_path: socket_path.into(),
            credential,
            settings: settings.validate()?,
        })
    }

    pub fn identity(&self) -> &AppInstanceIdentity {
        &self.identity
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppInstanceRequest {
    pub request_id: RequestId,
    pub deadline_unix_ms: u64,
    pub request: PortalRequest,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AppInstanceFailure {
    ChooserFailed,
    GrantDenied,
    InvalidRequest,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "status", content = "value")]
pub enum AppInstanceOutcome {
    Selected(GrantValidatedSelection),
    Cancelled,
    Failed(AppInstanceFailure),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AppInstanceResponse {
    pub request_id: RequestId,
    pub instance_id: String,
    pub outcome: AppInstanceOutcome,
}

pub type AppInstanceFuture<'a> = Pin<Box<dyn Future<Output = AppInstanceOutcome> + Send + 'a>>;

pub trait AppInstanceHandler: Send + Sync + 'static {
    fn handle(&self, request: AppInstanceRequest) -> AppInstanceFuture<'_>;
}

pub type AppInstanceChannelFuture<'a> =
    Pin<Box<dyn Future<Output = Result<AppInstanceOutcome, SessionChannelError>> + Send + 'a>>;

pub trait AppInstanceChannel: Send + Sync {
    fn identity(&self) -> &AppInstanceIdentity;

    fn execute(&self, request: AppInstanceRequest) -> AppInstanceChannelFuture<'_>;
}

pub struct UnixAppInstanceChannel {
    endpoint: AppInstanceEndpoint,
    authenticator: Arc<dyn AppInstanceAuthenticator>,
}

impl UnixAppInstanceChannel {
    pub fn new(endpoint: AppInstanceEndpoint) -> Self {
        Self::with_authenticator(endpoint, Arc::new(ExactAppInstanceAuthenticator))
    }

    pub fn with_authenticator(
        endpoint: AppInstanceEndpoint,
        authenticator: Arc<dyn AppInstanceAuthenticator>,
    ) -> Self {
        Self {
            endpoint,
            authenticator,
        }
    }
}

pub struct AppInstanceServer {
    listener: UnixListener,
    socket_path: Option<PathBuf>,
    identity: AppInstanceIdentity,
    credential: Vec<u8>,
    capabilities: AppRegistrationCapabilities,
    settings: AppInstanceServerSettings,
}

struct UsedRequestCredentials {
    recent: VecDeque<Vec<u8>>,
    values: HashSet<Vec<u8>>,
}

struct AppInstanceConnection {
    identity: AppInstanceIdentity,
    credential: Vec<u8>,
    capabilities: AppRegistrationCapabilities,
    settings: AppInstanceServerSettings,
    used_credentials: Arc<Mutex<UsedRequestCredentials>>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AppRegistration {
    identity: AppInstanceIdentity,
    credential: Vec<u8>,
    capabilities: AppRegistrationCapabilities,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AppRequestEnvelope {
    request: AppInstanceRequest,
    credential: Vec<u8>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AppResponseEnvelope {
    response: AppInstanceResponse,
    credential: Vec<u8>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    rename_all = "snake_case",
    tag = "type",
    content = "message",
    deny_unknown_fields
)]
pub(super) enum AppInstanceMessage {
    Register(AppRegistration),
    Registered(AppInstanceIdentity),
    Request(AppRequestEnvelope),
    Response(AppResponseEnvelope),
    Cancel(RequestId),
}

struct SocketPathGuard {
    path: Option<PathBuf>,
}

impl SocketPathGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for SocketPathGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.as_ref() {
            let _ = fs::remove_file(path);
        }
    }
}

impl UsedRequestCredentials {
    fn new() -> Self {
        Self {
            recent: VecDeque::new(),
            values: HashSet::new(),
        }
    }

    fn remember(&mut self, credential: Vec<u8>) -> bool {
        if self.values.contains(&credential) {
            return false;
        }
        if self.recent.len() == 4096
            && let Some(expired) = self.recent.pop_front()
        {
            self.values.remove(&expired);
        }
        self.values.insert(credential.clone());
        self.recent.push_back(credential);
        true
    }
}

impl AppInstanceServer {
    pub fn bind(
        socket_path: impl Into<PathBuf>,
        identity: AppInstanceIdentity,
        credential: Vec<u8>,
        settings: AppInstanceServerSettings,
    ) -> Result<Self, SessionChannelError> {
        if credential.len() != 32 {
            return Err(SessionChannelError::BootstrapInvalid);
        }
        let settings = settings.validate()?;
        let socket_path = socket_path.into();
        let parent = socket_path
            .parent()
            .ok_or(SessionChannelError::UnsafeRuntimeDirectory)?;
        create_private_directory(parent)?;
        let std_listener = StdUnixListener::bind(&socket_path)
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        let mut cleanup = SocketPathGuard::new(socket_path.clone());
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        std_listener
            .set_nonblocking(true)
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        let listener = UnixListener::from_std(std_listener)
            .map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
        let server = Self::from_listener_with_path(
            listener,
            identity,
            credential,
            settings,
            Some(socket_path),
        )?;
        cleanup.disarm();
        Ok(server)
    }

    pub fn from_listener(
        listener: UnixListener,
        identity: AppInstanceIdentity,
        credential: Vec<u8>,
        settings: AppInstanceServerSettings,
    ) -> Result<Self, SessionChannelError> {
        Self::from_listener_with_path(listener, identity, credential, settings, None)
    }

    fn from_listener_with_path(
        listener: UnixListener,
        identity: AppInstanceIdentity,
        credential: Vec<u8>,
        settings: AppInstanceServerSettings,
        socket_path: Option<PathBuf>,
    ) -> Result<Self, SessionChannelError> {
        if credential.len() != 32 {
            return Err(SessionChannelError::BootstrapInvalid);
        }
        Ok(Self {
            listener,
            socket_path,
            identity,
            credential,
            capabilities: AppRegistrationCapabilities {
                protocol_version: 1,
                grant_validated_results: true,
            },
            settings: settings.validate()?,
        })
    }

    pub async fn serve_until(
        &self,
        handler: Arc<dyn AppInstanceHandler>,
        shutdown: impl Future<Output = ()> + Send,
    ) -> Result<(), SessionChannelError> {
        let mut tasks = JoinSet::new();
        let used_credentials = Arc::new(Mutex::new(UsedRequestCredentials::new()));
        pin!(shutdown);
        loop {
            select! {
                _ = &mut shutdown => break,
                accepted = self.listener.accept() => {
                    let (stream, _) = accepted.map_err(|error| SessionChannelError::ProtocolIo(error.kind()))?;
                    let context = AppInstanceConnection {
                        identity: self.identity.clone(),
                        credential: self.credential.clone(),
                        capabilities: self.capabilities.clone(),
                        settings: self.settings,
                        used_credentials: Arc::clone(&used_credentials),
                    };
                    let handler = Arc::clone(&handler);
                    tasks.spawn(async move {
                        Self::serve_connection(stream, context, handler).await
                    });
                }
                Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            }
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        Ok(())
    }

    async fn serve_connection(
        mut stream: UnixStream,
        context: AppInstanceConnection,
        handler: Arc<dyn AppInstanceHandler>,
    ) -> Result<(), SessionChannelError> {
        let AppInstanceConnection {
            identity,
            credential,
            capabilities,
            settings,
            used_credentials,
        } = context;
        validate_peer(stream.as_raw_fd())?;
        let codec = FrameCodec {
            max_frame_bytes: settings.max_frame_bytes,
        };
        let registration = AppInstanceMessage::Register(AppRegistration {
            identity: identity.clone(),
            credential,
            capabilities,
        });
        timeout(
            settings.request_timeout,
            codec.write_message(&mut stream, &registration),
        )
        .await
        .map_err(|_| SessionChannelError::Timeout)??;
        let accepted = timeout(settings.request_timeout, codec.read_message(&mut stream))
            .await
            .map_err(|_| SessionChannelError::Timeout)??
            .ok_or(SessionChannelError::UnexpectedMessage)?;
        match accepted {
            AppInstanceMessage::Registered(registered) if registered == identity => {}
            _ => return Err(SessionChannelError::AuthenticationFailed),
        }
        let request = timeout(settings.request_timeout, codec.read_message(&mut stream))
            .await
            .map_err(|_| SessionChannelError::Timeout)??
            .ok_or(SessionChannelError::UnexpectedMessage)?;
        let AppInstanceMessage::Request(envelope) = request else {
            return Err(SessionChannelError::UnexpectedMessage);
        };
        if envelope.request.request_id != envelope.request.request.request_id {
            return Err(SessionChannelError::IdentifierMismatch);
        }
        if envelope.credential.len() != 32 {
            return Err(SessionChannelError::AuthenticationFailed);
        }
        let request_credential = envelope.credential;
        let credential_is_new = {
            let mut used = used_credentials
                .lock()
                .map_err(|_| SessionChannelError::AuthenticationFailed)?;
            used.remember(request_credential.clone())
        };
        if !credential_is_new {
            return Err(SessionChannelError::AuthenticationFailed);
        }
        let request = envelope.request;
        let request_timeout =
            deadline_remaining(request.deadline_unix_ms, settings.request_timeout);
        if request_timeout.is_zero() {
            return Err(SessionChannelError::Timeout);
        }
        let request_id = request.request_id.clone();
        let handle = handler.handle(request);
        let handler_timeout = request_timeout.saturating_add(Duration::from_millis(100));
        let outcome = select! {
            outcome = timeout(handler_timeout, handle) => outcome.map_err(|_| SessionChannelError::Timeout)?,
            cancelled = codec.read_message(&mut stream) => {
                match cancelled? {
                    Some(AppInstanceMessage::Cancel(cancelled_id)) if cancelled_id == request_id => return Ok(()),
                    Some(_) => return Err(SessionChannelError::UnexpectedMessage),
                    None => return Err(SessionChannelError::UnexpectedMessage),
                }
            }
        };
        let response = AppInstanceMessage::Response(AppResponseEnvelope {
            response: AppInstanceResponse {
                request_id,
                instance_id: identity.instance_id,
                outcome,
            },
            credential: request_credential,
        });
        timeout(
            settings.request_timeout,
            codec.write_message(&mut stream, &response),
        )
        .await
        .map_err(|_| SessionChannelError::Timeout)??;
        Ok(())
    }
}

impl Drop for AppInstanceServer {
    fn drop(&mut self) {
        if let Some(path) = self.socket_path.as_ref() {
            let _ = fs::remove_file(path);
        }
    }
}

impl AppInstanceChannel for UnixAppInstanceChannel {
    fn identity(&self) -> &AppInstanceIdentity {
        &self.endpoint.identity
    }

    fn execute(&self, request: AppInstanceRequest) -> AppInstanceChannelFuture<'_> {
        Box::pin(async move {
            if request.request_id != request.request.request_id {
                return Err(SessionChannelError::IdentifierMismatch);
            }
            let settings = self.endpoint.settings;
            let connect = UnixStream::connect(&self.endpoint.socket_path);
            let mut stream = timeout(settings.request_timeout, connect)
                .await
                .map_err(|_| SessionChannelError::Timeout)?
                .map_err(|error| {
                    if error.kind() == ErrorKind::NotFound
                        || error.kind() == ErrorKind::ConnectionRefused
                    {
                        SessionChannelError::AppInstanceOffline
                    } else {
                        SessionChannelError::ProtocolIo(error.kind())
                    }
                })?;
            validate_peer(stream.as_raw_fd())?;
            let codec = FrameCodec {
                max_frame_bytes: settings.max_frame_bytes,
            };
            let registration = timeout(settings.request_timeout, codec.read_message(&mut stream))
                .await
                .map_err(|_| SessionChannelError::Timeout)??
                .ok_or(SessionChannelError::UnexpectedMessage)?;
            let registered_identity = match registration {
                AppInstanceMessage::Register(registration)
                    if credentials_equal(&registration.credential, &self.endpoint.credential)
                        && registration.capabilities.protocol_version == 1
                        && registration.capabilities.grant_validated_results
                        && self.authenticator.authenticate(
                            &self.endpoint.identity,
                            &registration.identity,
                            &registration.capabilities,
                        ) =>
                {
                    registration.identity
                }
                _ => return Err(SessionChannelError::AuthenticationFailed),
            };
            let registered = AppInstanceMessage::Registered(registered_identity.clone());
            timeout(
                settings.request_timeout,
                codec.write_message(&mut stream, &registered),
            )
            .await
            .map_err(|_| SessionChannelError::Timeout)??;
            let request_id = request.request_id.clone();
            let deadline_unix_ms = request.deadline_unix_ms;
            let request_timeout =
                deadline_remaining(request.deadline_unix_ms, settings.request_timeout);
            if request_timeout.is_zero() {
                return Err(SessionChannelError::Timeout);
            }
            let mut request_credential = vec![0_u8; 32];
            fill(&mut request_credential).map_err(|_| SessionChannelError::EntropyUnavailable)?;
            let request_message = AppInstanceMessage::Request(AppRequestEnvelope {
                request,
                credential: request_credential.clone(),
            });
            timeout(
                settings.request_timeout,
                codec.write_message(&mut stream, &request_message),
            )
            .await
            .map_err(|_| SessionChannelError::Timeout)??;
            let response = match timeout(
                request_timeout,
                codec.read_message::<AppInstanceMessage>(&mut stream),
            )
            .await
            {
                Ok(response) => response?,
                Err(_) => {
                    let cancel = AppInstanceMessage::Cancel(request_id);
                    let _ = codec.write_message(&mut stream, &cancel).await;
                    return Err(SessionChannelError::Timeout);
                }
            }
            .ok_or_else(|| {
                if deadline_remaining(deadline_unix_ms, settings.request_timeout).is_zero() {
                    SessionChannelError::Timeout
                } else {
                    SessionChannelError::UnexpectedMessage
                }
            })?;
            match response {
                AppInstanceMessage::Response(envelope)
                    if credentials_equal(&envelope.credential, &request_credential)
                        && envelope.response.request_id == request_id
                        && envelope.response.instance_id == registered_identity.instance_id =>
                {
                    if let AppInstanceOutcome::Selected(selection) = &envelope.response.outcome
                        && selection.request_id() != &request_id
                    {
                        return Err(SessionChannelError::IdentifierMismatch);
                    }
                    Ok(envelope.response.outcome)
                }
                AppInstanceMessage::Response(_) => Err(SessionChannelError::IdentifierMismatch),
                _ => Err(SessionChannelError::UnexpectedMessage),
            }
        })
    }
}

impl Display for AppInstanceFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::ChooserFailed => "the app-side chooser failed",
            Self::GrantDenied => "the app-side grant verifier denied a selection",
            Self::InvalidRequest => "the app-side chooser rejected the request",
        };
        formatter.write_str(message)
    }
}

impl StdError for AppInstanceFailure {}

fn deadline_remaining(deadline_unix_ms: u64, fallback: Duration) -> Duration {
    if deadline_unix_ms == 0 || deadline_unix_ms == u64::MAX {
        return fallback;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64;
    Duration::from_millis(deadline_unix_ms.saturating_sub(now)).min(fallback)
}

#[cfg(test)]
mod tests {
    use std::{
        env::temp_dir,
        fs,
        future::pending,
        os::unix::{
            fs::{MetadataExt, PermissionsExt},
            net::UnixListener as StdUnixListener,
        },
        path::PathBuf,
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use termfilechooser_domain::{
        ChoiceSelection, GrantValidatedSelection, GrantVerificationError, GrantVerifier, LocalPath,
        PortalRequest, RequestId, RequestMode, RequestOptions, SelectedFiles, SelectionLimits,
    };
    use tokio::{
        join,
        net::UnixListener,
        task::{JoinHandle, spawn, yield_now},
        time::timeout,
    };

    use super::{
        super::FrameCodec, AppInstanceChannel, AppInstanceEndpoint, AppInstanceFailure,
        AppInstanceFuture, AppInstanceHandler, AppInstanceIdentity, AppInstanceMessage,
        AppInstanceOutcome, AppInstanceRequest, AppInstanceResponse, AppInstanceServer,
        AppInstanceServerSettings, AppRegistration, AppRegistrationCapabilities,
        AppResponseEnvelope, SessionChannelError, UnixAppInstanceChannel,
    };

    struct IdentityVerifier;

    impl GrantVerifier for IdentityVerifier {
        fn verify_and_map(
            &self,
            _request: &PortalRequest,
            candidates: &[LocalPath],
        ) -> Result<Vec<LocalPath>, GrantVerificationError> {
            Ok(candidates.to_vec())
        }
    }

    struct EchoHandler;

    impl AppInstanceHandler for EchoHandler {
        fn handle(&self, request: AppInstanceRequest) -> AppInstanceFuture<'_> {
            Box::pin(async move {
                if request
                    .request
                    .options
                    .current_folder
                    .as_ref()
                    .is_none_or(|path| path.as_bytes() != b"/sandbox/current-\xfe")
                {
                    return AppInstanceOutcome::Failed(AppInstanceFailure::InvalidRequest);
                }
                let selected = SelectedFiles {
                    paths: vec![LocalPath::from_bytes(
                        b"/app-visible/result-\xff.txt".to_vec(),
                    )],
                    selected_filter: None,
                    choices: Vec::<ChoiceSelection>::new(),
                    writable: Some(request.request.options.writable),
                };
                let grant = GrantValidatedSelection::verify(
                    &request.request,
                    selected,
                    &IdentityVerifier,
                    SelectionLimits::default(),
                )
                .expect("test grant verifier should accept the result");
                AppInstanceOutcome::Selected(grant)
            })
        }
    }

    struct DenyingHandler;

    impl AppInstanceHandler for DenyingHandler {
        fn handle(&self, _request: AppInstanceRequest) -> AppInstanceFuture<'_> {
            Box::pin(async { AppInstanceOutcome::Failed(AppInstanceFailure::GrantDenied) })
        }
    }

    struct DropSignal(Arc<AtomicBool>);

    impl Drop for DropSignal {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    struct DropAwarePendingHandler {
        started: Arc<AtomicBool>,
        cancelled: Arc<AtomicBool>,
    }

    impl AppInstanceHandler for DropAwarePendingHandler {
        fn handle(&self, _request: AppInstanceRequest) -> AppInstanceFuture<'_> {
            let started = Arc::clone(&self.started);
            let cancelled = Arc::clone(&self.cancelled);
            Box::pin(async move {
                let _drop_signal = DropSignal(cancelled);
                started.store(true, Ordering::Release);
                pending().await
            })
        }
    }

    struct ConcurrentEchoHandler {
        arrivals: Arc<AtomicUsize>,
    }

    impl AppInstanceHandler for ConcurrentEchoHandler {
        fn handle(&self, request: AppInstanceRequest) -> AppInstanceFuture<'_> {
            let arrivals = Arc::clone(&self.arrivals);
            Box::pin(async move {
                arrivals.fetch_add(1, Ordering::AcqRel);
                while arrivals.load(Ordering::Acquire) < 2 {
                    yield_now().await;
                }
                let selected = SelectedFiles {
                    paths: vec![LocalPath::from_bytes(
                        b"/app-visible/concurrent-result-\xff.txt".to_vec(),
                    )],
                    selected_filter: None,
                    choices: Vec::<ChoiceSelection>::new(),
                    writable: Some(request.request.options.writable),
                };
                let grant = GrantValidatedSelection::verify(
                    &request.request,
                    selected,
                    &IdentityVerifier,
                    SelectionLimits::default(),
                )
                .expect("test grant verifier should accept concurrent results");
                AppInstanceOutcome::Selected(grant)
            })
        }
    }

    struct AppInstanceFixture {
        server: Arc<AppInstanceServer>,
        channel: Arc<UnixAppInstanceChannel>,
        server_task: JoinHandle<()>,
        shutdown: Arc<AtomicBool>,
        directory: PathBuf,
    }

    impl AppInstanceFixture {
        async fn stop(self) {
            self.shutdown.store(true, Ordering::Release);
            self.server_task
                .await
                .expect("app instance server task should stop cleanly");
            drop(self.server);
            fs::remove_dir_all(self.directory).expect("test directory should be removed");
        }
    }

    fn temporary_directory() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        let path = temp_dir().join(format!("termfilechooser-app-instance-{stamp}"));
        fs::create_dir(&path).expect("test directory should be created");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
            .expect("test directory should be private");
        path
    }

    fn request() -> PortalRequest {
        PortalRequest {
            request_id: RequestId::from_bytes([61; 16]),
            app_id: "example.sandboxed".to_owned(),
            parent_window: String::new(),
            title: "Select".to_owned(),
            mode: RequestMode::OpenFile,
            options: RequestOptions {
                accept_label: None,
                modal: false,
                multiple: false,
                directory: false,
                writable: true,
                filters: Vec::new(),
                current_filter: None,
                choices: Vec::new(),
                current_folder: Some(LocalPath::from_bytes(b"/sandbox/current-\xfe".to_vec())),
                current_name: None,
                current_file: None,
            },
        }
    }

    async fn setup(
        handler: Arc<dyn AppInstanceHandler>,
        request_timeout: Duration,
    ) -> AppInstanceFixture {
        let directory = temporary_directory();
        let socket_path = directory.join("app.sock");
        let std_listener =
            StdUnixListener::bind(&socket_path).expect("app instance socket should be created");
        std_listener
            .set_nonblocking(true)
            .expect("app instance socket should be nonblocking");
        let listener = UnixListener::from_std(std_listener)
            .expect("listener should use the current Tokio runtime");
        let identity = AppInstanceIdentity::new("example.sandboxed", "instance-1")
            .expect("instance identity should be valid");
        let credential = vec![92; 32];
        let settings = AppInstanceServerSettings::new(65_536, request_timeout)
            .expect("app instance server settings should be valid");
        let server = Arc::new(
            AppInstanceServer::from_listener(
                listener,
                identity.clone(),
                credential.clone(),
                settings,
            )
            .expect("app instance server should be created"),
        );
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_task = {
            let server = Arc::clone(&server);
            let shutdown_signal = Arc::clone(&shutdown);
            spawn(async move {
                let _ = server
                    .serve_until(handler, async {
                        while !shutdown_signal.load(Ordering::Acquire) {
                            yield_now().await;
                        }
                    })
                    .await;
            })
        };
        let endpoint = AppInstanceEndpoint::new(identity, socket_path, credential, settings)
            .expect("app instance endpoint should be valid");
        AppInstanceFixture {
            server,
            channel: Arc::new(UnixAppInstanceChannel::new(endpoint)),
            server_task,
            shutdown,
            directory,
        }
    }

    fn app_request(request: PortalRequest) -> AppInstanceRequest {
        AppInstanceRequest {
            request_id: request.request_id.clone(),
            deadline_unix_ms: u64::MAX,
            request,
        }
    }

    async fn wait_for_flag(flag: &AtomicBool, message: &str) {
        timeout(Duration::from_secs(1), async {
            while !flag.load(Ordering::Acquire) {
                yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{message}"));
    }

    #[tokio::test]
    async fn authenticated_app_instance_round_trip_preserves_request_and_non_utf8_selection() {
        let fixture = setup(Arc::new(EchoHandler), Duration::from_secs(1)).await;
        let request = request();
        let response = fixture
            .channel
            .execute(app_request(request.clone()))
            .await
            .expect("authenticated app instance should return a result");
        let AppInstanceOutcome::Selected(selection) = response else {
            panic!("app handler should return a selection");
        };
        assert_eq!(selection.request_id(), &request.request_id);
        assert_eq!(
            selection.selection().paths[0].as_bytes(),
            b"/app-visible/result-\xff.txt"
        );
        fixture.stop().await;
    }

    #[tokio::test]
    async fn app_instance_returns_grant_failure_without_converting_it_to_cancel() {
        let fixture = setup(Arc::new(DenyingHandler), Duration::from_secs(1)).await;
        let request = request();
        assert_eq!(
            fixture.channel.execute(app_request(request)).await,
            Ok(AppInstanceOutcome::Failed(AppInstanceFailure::GrantDenied))
        );
        fixture.stop().await;
    }

    #[tokio::test]
    async fn app_instance_timeout_sends_cancel_and_cleans_up_connection() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let handler = Arc::new(DropAwarePendingHandler {
            started: Arc::new(AtomicBool::new(false)),
            cancelled: Arc::clone(&cancelled),
        });
        let fixture = setup(handler, Duration::from_millis(80)).await;
        let request = request();
        assert_eq!(
            fixture
                .channel
                .execute(AppInstanceRequest {
                    deadline_unix_ms: 0,
                    ..app_request(request)
                })
                .await,
            Err(SessionChannelError::Timeout)
        );
        wait_for_flag(&cancelled, "server should drop the cancelled chooser task").await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn app_instance_accepts_concurrent_requests_on_separate_channels() {
        let fixture = setup(
            Arc::new(ConcurrentEchoHandler {
                arrivals: Arc::new(AtomicUsize::new(0)),
            }),
            Duration::from_secs(2),
        )
        .await;
        let mut first_request = request();
        first_request.request_id = RequestId::from_bytes([62; 16]);
        let mut second_request = request();
        second_request.request_id = RequestId::from_bytes([63; 16]);
        let (first, second) = join!(
            fixture.channel.execute(app_request(first_request.clone())),
            fixture.channel.execute(app_request(second_request.clone())),
        );
        let AppInstanceOutcome::Selected(first) =
            first.expect("first concurrent request should succeed")
        else {
            panic!("first request should return a selection");
        };
        let AppInstanceOutcome::Selected(second) =
            second.expect("second concurrent request should succeed")
        else {
            panic!("second request should return a selection");
        };
        assert_eq!(first.request_id(), &first_request.request_id);
        assert_eq!(second.request_id(), &second_request.request_id);
        fixture.stop().await;
    }

    #[tokio::test]
    async fn app_instance_rejects_a_replayed_response_from_an_earlier_request() {
        let directory = temporary_directory();
        let socket_path = directory.join("app.sock");
        let std_listener =
            StdUnixListener::bind(&socket_path).expect("replay-test socket should bind");
        std_listener
            .set_nonblocking(true)
            .expect("replay-test socket should be nonblocking");
        let listener = UnixListener::from_std(std_listener)
            .expect("replay-test listener should use the current Tokio runtime");
        let identity = AppInstanceIdentity::new("example.sandboxed", "instance-replay")
            .expect("replay-test identity should be valid");
        let credential = vec![93; 32];
        let settings = AppInstanceServerSettings::new(65_536, Duration::from_secs(1))
            .expect("replay-test settings should be valid");
        let endpoint =
            AppInstanceEndpoint::new(identity.clone(), &socket_path, credential.clone(), settings)
                .expect("replay-test endpoint should be valid");
        let server_task = spawn(async move {
            let codec = FrameCodec {
                max_frame_bytes: settings.max_frame_bytes(),
            };
            let mut stale_response = None;
            for _ in 0..2 {
                let (mut stream, _) = listener
                    .accept()
                    .await
                    .expect("client connection should be accepted");
                let registration = AppInstanceMessage::Register(AppRegistration {
                    identity: identity.clone(),
                    credential: credential.clone(),
                    capabilities: AppRegistrationCapabilities {
                        protocol_version: 1,
                        grant_validated_results: true,
                    },
                });
                codec
                    .write_message(&mut stream, &registration)
                    .await
                    .expect("server should send registration");
                let registered = codec
                    .read_message::<AppInstanceMessage>(&mut stream)
                    .await
                    .expect("client registration response should be readable");
                assert!(matches!(
                    registered,
                    Some(AppInstanceMessage::Registered(ref registered))
                        if registered == &identity
                ));
                let request = codec
                    .read_message::<AppInstanceMessage>(&mut stream)
                    .await
                    .expect("client request should be readable");
                let Some(AppInstanceMessage::Request(request)) = request else {
                    panic!("client should send a request");
                };
                let response = stale_response.clone().unwrap_or_else(|| {
                    AppInstanceMessage::Response(AppResponseEnvelope {
                        response: AppInstanceResponse {
                            request_id: request.request.request_id.clone(),
                            instance_id: identity.instance_id().to_owned(),
                            outcome: AppInstanceOutcome::Cancelled,
                        },
                        credential: request.credential,
                    })
                });
                if stale_response.is_none() {
                    stale_response = Some(response.clone());
                }
                codec
                    .write_message(&mut stream, &response)
                    .await
                    .expect("server should send the response");
            }
        });
        let channel = UnixAppInstanceChannel::new(endpoint);
        let first_request = request();
        assert_eq!(
            channel.execute(app_request(first_request)).await,
            Ok(AppInstanceOutcome::Cancelled)
        );
        let mut second_request = request();
        second_request.request_id = RequestId::from_bytes([64; 16]);
        assert_eq!(
            channel.execute(app_request(second_request)).await,
            Err(SessionChannelError::IdentifierMismatch)
        );
        server_task.await.expect("replay-test server should finish");
        fs::remove_dir_all(directory).expect("test directory should be removed");
    }

    #[tokio::test]
    async fn disconnected_app_client_drops_the_active_chooser_task() {
        let started = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let fixture = setup(
            Arc::new(DropAwarePendingHandler {
                started: Arc::clone(&started),
                cancelled: Arc::clone(&cancelled),
            }),
            Duration::from_secs(5),
        )
        .await;
        let channel = Arc::clone(&fixture.channel);
        let request = request();
        let client_task = {
            let channel = Arc::clone(&channel);
            spawn(async move { channel.execute(app_request(request)).await })
        };
        wait_for_flag(&started, "server should start the chooser task").await;
        client_task.abort();
        wait_for_flag(&cancelled, "disconnect should drop the chooser task").await;
        fixture.stop().await;
    }

    #[tokio::test]
    async fn app_instance_shutdown_cancels_active_requests_and_stops_the_server() {
        let started = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let fixture = setup(
            Arc::new(DropAwarePendingHandler {
                started: Arc::clone(&started),
                cancelled: Arc::clone(&cancelled),
            }),
            Duration::from_secs(5),
        )
        .await;
        let channel = Arc::clone(&fixture.channel);
        let request = request();
        let client_task = {
            let channel = Arc::clone(&channel);
            spawn(async move { channel.execute(app_request(request)).await })
        };
        wait_for_flag(&started, "server should start the chooser task").await;
        let AppInstanceFixture {
            server,
            server_task,
            shutdown,
            directory,
            ..
        } = fixture;
        shutdown.store(true, Ordering::Release);
        server_task
            .await
            .expect("app instance server should stop cleanly");
        wait_for_flag(&cancelled, "shutdown should drop the active chooser task").await;
        let _ = timeout(Duration::from_secs(1), client_task)
            .await
            .expect("client should observe the server shutdown");
        drop(server);
        fs::remove_dir_all(directory).expect("test directory should be removed");
    }

    #[tokio::test]
    async fn bound_app_instance_socket_is_private_and_removed_on_drop() {
        let directory = temporary_directory();
        let socket_path = directory.join("app.sock");
        let identity = AppInstanceIdentity::new("example.sandboxed", "instance-1")
            .expect("instance identity should be valid");
        let server = AppInstanceServer::bind(
            &socket_path,
            identity,
            vec![92; 32],
            AppInstanceServerSettings::new(65_536, Duration::from_secs(1))
                .expect("app instance settings should be valid"),
        )
        .expect("private app-instance socket should bind");
        let mode = fs::symlink_metadata(&socket_path)
            .expect("socket should exist")
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        drop(server);
        assert!(!socket_path.exists());
        fs::remove_dir_all(directory).expect("test directory should be removed");
    }
}
