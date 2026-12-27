use std::{
    collections::BTreeMap,
    error::Error as StdError,
    ffi::OsString,
    fmt::{self, Display, Formatter},
    io::ErrorKind,
    path::PathBuf,
    process::Stdio,
    sync::Arc,
};

use termfilechooser_routing_protocol::RouteDecision;
use termfilechooser_session_channel::SessionBootstrap;
use tokio::process::{Child, Command};
use tracing::{debug, error, warn};

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ExecutionLocationId(String);

impl ExecutionLocationId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionPlacement {
    location_id: ExecutionLocationId,
}

impl ExecutionPlacement {
    pub fn new(location_id: ExecutionLocationId) -> Self {
        Self { location_id }
    }

    pub fn resolve(&self, decision: &RouteDecision) -> Option<&ExecutionLocationId> {
        match decision {
            RouteDecision::Matched { .. } => Some(&self.location_id),
            RouteDecision::NoRoute { .. } => None,
        }
    }
}

pub struct LaunchRequest {
    pub helper_binary: PathBuf,
    pub title: String,
    pub bootstrap: SessionBootstrap,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExecutionLocationError {
    InvalidLauncher,
    SpawnFailed(ErrorKind),
    ProcessFailed(Option<i32>),
}

impl ExecutionLocationError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidLauncher => "invalid_launcher",
            Self::SpawnFailed(_) => "spawn_failed",
            Self::ProcessFailed(_) => "process_failed",
        }
    }
}

impl Display for ExecutionLocationError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLauncher => formatter.write_str("terminal launcher argv is invalid"),
            Self::SpawnFailed(kind) => {
                write!(formatter, "terminal process could not start: {kind}")
            }
            Self::ProcessFailed(Some(status)) => {
                write!(formatter, "terminal process exited with status {status}")
            }
            Self::ProcessFailed(None) => {
                formatter.write_str("terminal process exited without a status")
            }
        }
    }
}

impl StdError for ExecutionLocationError {}

pub struct ExecutionHandle {
    child: Child,
    location_id: ExecutionLocationId,
}

pub trait ExecutionLocation: Send + Sync {
    fn id(&self) -> &ExecutionLocationId;

    fn launch(&self, request: LaunchRequest) -> Result<ExecutionHandle, ExecutionLocationError>;
}

#[derive(Default)]
pub struct ExecutionLocationRegistry {
    locations: BTreeMap<ExecutionLocationId, Arc<dyn ExecutionLocation>>,
}

impl ExecutionLocationRegistry {
    pub fn insert(&mut self, location: Arc<dyn ExecutionLocation>) {
        self.locations.insert(location.id().clone(), location);
    }

    pub fn get(&self, id: &ExecutionLocationId) -> Option<&Arc<dyn ExecutionLocation>> {
        self.locations.get(id)
    }
}

pub struct HostTerminalLocation {
    id: ExecutionLocationId,
    launcher: Vec<String>,
}

impl HostTerminalLocation {
    pub fn new(id: ExecutionLocationId, launcher: Vec<String>) -> Self {
        Self { id, launcher }
    }

    fn expand_argument(
        template: &str,
        request: &LaunchRequest,
    ) -> Result<OsString, ExecutionLocationError> {
        let mut expanded = OsString::new();
        let mut remainder = template;
        while let Some(start) = remainder.find('{') {
            expanded.push(&remainder[..start]);
            let placeholder = &remainder[start..];
            if let Some(tail) = placeholder.strip_prefix("{ui}") {
                expanded.push(request.helper_binary.as_os_str());
                remainder = tail;
            } else if let Some(tail) = placeholder.strip_prefix("{session_bootstrap}") {
                expanded.push(request.bootstrap.argument());
                remainder = tail;
            } else if let Some(tail) = placeholder.strip_prefix("{title}") {
                expanded.push(&request.title);
                remainder = tail;
            } else {
                return Err(ExecutionLocationError::InvalidLauncher);
            }
        }
        if remainder.contains('}') {
            return Err(ExecutionLocationError::InvalidLauncher);
        }
        expanded.push(remainder);
        Ok(expanded)
    }
}

impl ExecutionLocation for HostTerminalLocation {
    fn id(&self) -> &ExecutionLocationId {
        &self.id
    }

    fn launch(&self, request: LaunchRequest) -> Result<ExecutionHandle, ExecutionLocationError> {
        let Some(program) = self.launcher.first() else {
            warn!(
                location_id = self.id.as_str(),
                error_code = "invalid_launcher",
                "terminal launcher is invalid"
            );
            return Err(ExecutionLocationError::InvalidLauncher);
        };
        if program.is_empty() {
            warn!(
                location_id = self.id.as_str(),
                error_code = "invalid_launcher",
                "terminal launcher is invalid"
            );
            return Err(ExecutionLocationError::InvalidLauncher);
        }
        let arguments = self.launcher[1..]
            .iter()
            .map(|argument| Self::expand_argument(argument, &request))
            .collect::<Result<Vec<_>, _>>()?;
        let expanded_program = Self::expand_argument(program, &request)?;
        let child = Command::new(expanded_program)
            .args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| {
                error!(
                    location_id = self.id.as_str(),
                    error_kind = ?error.kind(),
                    error_code = "spawn_failed",
                    "terminal process could not start"
                );
                ExecutionLocationError::SpawnFailed(error.kind())
            })?;
        debug!(location_id = self.id.as_str(), "terminal process started");
        Ok(ExecutionHandle {
            child,
            location_id: self.id.clone(),
        })
    }
}

impl ExecutionHandle {
    pub async fn wait(&mut self) -> Result<(), ExecutionLocationError> {
        let status = self.child.wait().await.map_err(|error| {
            error!(
                location_id = self.location_id.as_str(),
                error_kind = ?error.kind(),
                error_code = "wait_failed",
                "terminal process status could not be read"
            );
            ExecutionLocationError::SpawnFailed(error.kind())
        })?;
        if status.success() {
            debug!(
                location_id = self.location_id.as_str(),
                "terminal process exited successfully"
            );
            Ok(())
        } else {
            warn!(
                location_id = self.location_id.as_str(),
                exit_code = status.code(),
                "terminal process exited unsuccessfully"
            );
            Err(ExecutionLocationError::ProcessFailed(status.code()))
        }
    }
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

    use termfilechooser_domain::RequestId;
    use termfilechooser_routing_protocol::{
        ExecutorId, RequestOperation, RouteDecision, RouteMatchReason,
    };
    use termfilechooser_session_channel::{
        SessionChannelFactory, SessionChannelSettings, UnixSessionChannelFactory,
    };

    use super::{
        ExecutionLocation, ExecutionLocationError, ExecutionLocationId, ExecutionPlacement,
        HostTerminalLocation, LaunchRequest,
    };

    #[test]
    fn placement_resolves_route_decisions_to_a_configured_location() {
        let placement = ExecutionPlacement::new(ExecutionLocationId::new("host"));
        let no_route = RouteDecision::NoRoute {
            operation: RequestOperation::OpenFile,
        };
        assert!(placement.resolve(&no_route).is_none());
        let routed = RouteDecision::Matched {
            operation: RequestOperation::OpenFile,
            candidates: vec![ExecutorId::new("files")],
            reason: RouteMatchReason::ExactOperation,
        };
        assert_eq!(
            placement.resolve(&routed).map(ExecutionLocationId::as_str),
            Some("host")
        );
    }

    #[tokio::test]
    async fn host_terminal_rejects_unsupported_launcher_placeholders() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        let runtime = temp_dir().join(format!("tfloc-{stamp}"));
        fs::create_dir(&runtime).expect("runtime directory should be created");
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))
            .expect("runtime directory should be private");
        let factory = UnixSessionChannelFactory::new(
            &runtime,
            SessionChannelSettings::new(
                Duration::from_secs(1),
                Duration::from_secs(1),
                65_536,
                "info",
            ),
        );
        let opened = factory
            .open(RequestId::from_bytes([8; 16]))
            .expect("session channel should open");
        let location = HostTerminalLocation::new(
            ExecutionLocationId::new("host"),
            vec!["terminal".to_owned(), "{session}".to_owned()],
        );
        let request = LaunchRequest {
            helper_binary: PathBuf::from("/bin/helper"),
            title: "Choose".to_owned(),
            bootstrap: opened.bootstrap,
        };
        assert_eq!(
            location.launch(request).err(),
            Some(ExecutionLocationError::InvalidLauncher)
        );
        drop(opened.channel);
        fs::remove_dir_all(runtime).expect("runtime directory should be removed");
    }
}
