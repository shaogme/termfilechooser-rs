use std::{env, error::Error, ffi::OsString, path::PathBuf, sync::Arc, time::Duration};

use termfilechooser_backend::{
    BACKEND_BUS_NAME, BackendInterface, BackendRuntime, BackendRuntimeOptions, BackendService,
    RequestPipeline,
};
use termfilechooser_config::{Config, InitialDirectory};
use termfilechooser_domain::{LocalPath, SelectionLimits};
use termfilechooser_execution_location::{
    ExecutionLocationId, ExecutionLocationRegistry, ExecutionPlacement, HostTerminalLocation,
};
use termfilechooser_logging::LoggingHandle;
use termfilechooser_routing_protocol::ExactOperationRouter;
use termfilechooser_session_channel::{
    ChooserSettings, ExecutorCandidate, SessionChannelSettings, TaskLimits,
    UnixSessionChannelFactory,
};
use tokio::signal::ctrl_c;
use tracing::{debug, error, info};
use zbus::Connection;

#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(test)]
use termfilechooser_backend::{PipelineOutcome, RequestExecutionError, RequestFuture};
#[cfg(test)]
use termfilechooser_domain::{
    GrantValidatedSelection, GrantVerificationError, GrantVerifier, PortalRequest, RequestId,
    RequestMode, RequestOptions, SelectedFiles,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const USAGE: &str = "Usage: termfilechooser-daemon [--help | --version | --check-config PATH]";

enum DaemonCommand {
    Serve,
    Help,
    Version,
    CheckConfig(PathBuf),
}

pub struct Daemon;

impl DaemonCommand {
    fn parse(mut arguments: impl Iterator<Item = OsString>) -> Result<Self, Box<dyn Error>> {
        let Some(argument) = arguments.next() else {
            return Ok(Self::Serve);
        };
        match argument.as_os_str() {
            argument if argument == "--version" => {
                Self::reject_extra_arguments(arguments)?;
                Ok(Self::Version)
            }
            argument if argument == "--help" || argument == "-h" => {
                Self::reject_extra_arguments(arguments)?;
                Ok(Self::Help)
            }
            argument if argument == "--check-config" => {
                let Some(path) = arguments.next() else {
                    return Err("--check-config expects a config file path".into());
                };
                Self::reject_extra_arguments(arguments)?;
                Ok(Self::CheckConfig(PathBuf::from(path)))
            }
            argument => Err(format!("unknown argument: {}", argument.to_string_lossy()).into()),
        }
    }

    fn reject_extra_arguments(
        mut arguments: impl Iterator<Item = OsString>,
    ) -> Result<(), Box<dyn Error>> {
        if arguments.next().is_some() {
            return Err("unexpected extra command-line argument".into());
        }
        Ok(())
    }
}

impl Daemon {
    pub async fn run(logger: &LoggingHandle) -> Result<(), Box<dyn Error>> {
        match DaemonCommand::parse(env::args_os().skip(1))? {
            DaemonCommand::Version => {
                println!("termfilechooser-daemon {VERSION}");
                Ok(())
            }
            DaemonCommand::Help => {
                println!("{USAGE}");
                Ok(())
            }
            DaemonCommand::CheckConfig(path) => Self::check_config(path),
            DaemonCommand::Serve => Self::run_session(logger, |host| host).await,
        }
    }

    /// Starts the daemon service with a downstream pipeline around the host runtime.
    pub async fn run_with_pipeline_factory<F>(
        logger: &LoggingHandle,
        factory: F,
    ) -> Result<(), Box<dyn Error>>
    where
        F: FnOnce(Arc<dyn RequestPipeline>) -> Arc<dyn RequestPipeline>,
    {
        Self::run_session(logger, factory).await
    }

    fn check_config(path: PathBuf) -> Result<(), Box<dyn Error>> {
        let config = Config::load_from(path)?;
        println!("configuration valid (schema {})", config.schema_version());
        Ok(())
    }

    async fn run_session<F>(logger: &LoggingHandle, factory: F) -> Result<(), Box<dyn Error>>
    where
        F: FnOnce(Arc<dyn RequestPipeline>) -> Arc<dyn RequestPipeline>,
    {
        let config = Config::load()?;
        logger.set_level(config.log_level())?;
        info!(
            schema_version = config.schema_version(),
            "configuration loaded"
        );
        info!("daemon starting");
        let connection = Connection::session().await.inspect_err(|_| {
            error!(
                error_kind = "session_bus_connection",
                "session bus connection failed"
            );
        })?;
        debug!("session bus connected");
        let daemon_path = env::current_exe()?;
        let ui_path = daemon_path
            .parent()
            .ok_or("daemon executable path has no parent directory")?
            .join("termfilechooser-ui");
        let interaction_timeout = match config.interaction_timeout_ms() {
            0 => None,
            milliseconds => Some(Duration::from_millis(milliseconds)),
        };
        let channels =
            UnixSessionChannelFactory::from_runtime_environment(SessionChannelSettings::new(
                Duration::from_millis(config.request_start_timeout_ms()),
                Duration::from_millis(config.ipc_timeout_ms()),
                config.max_frame_bytes(),
                config.log_level(),
            ))
            .inspect_err(|error| {
                error!(
                    error_code = error.code(),
                    "session channel initialization failed"
                );
            })?;
        let mut locations = ExecutionLocationRegistry::default();
        for location in config.execution_locations() {
            locations.insert(Arc::new(HostTerminalLocation::new(
                ExecutionLocationId::new(location.id()),
                location.launcher().to_vec(),
            )));
        }
        let executors = config
            .executors()
            .iter()
            .map(|executor| ExecutorCandidate {
                id: executor.id().to_owned(),
                display_name: executor.display_name().to_owned(),
                command: executor.command().to_vec(),
            })
            .collect();
        let location_config = config
            .execution_location(config.placement_id())
            .ok_or("configured default execution location was not found")?;
        let current_directory = env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        let default_directory = match config.initial_directory() {
            InitialDirectory::Current => current_directory,
            InitialDirectory::Home => env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_dir())
                .unwrap_or(current_directory),
        };
        let runtime = BackendRuntime::new(BackendRuntimeOptions {
            router: Arc::new(ExactOperationRouter),
            routes: config.routes(),
            executors,
            channels: Arc::new(channels),
            locations,
            placement: ExecutionPlacement::new(ExecutionLocationId::new(config.placement_id())),
            helper_binary: ui_path,
            title_format: location_config.title_format().to_owned(),
            chooser: ChooserSettings {
                default_directory: LocalPath::new(default_directory),
                interaction_timeout_ms: config.interaction_timeout_ms(),
            },
            limits: TaskLimits::new(config.max_uri_count(), config.max_path_bytes()),
            interaction_timeout,
        });
        let pipeline = create_pipeline(Arc::new(runtime), factory);
        let backend = BackendInterface::new(BackendService::with_limits(
            config.max_parallel_requests(),
            pipeline,
            SelectionLimits::new(config.max_uri_count(), config.max_path_bytes()),
        ));
        backend.register(&connection).await.inspect_err(|_| {
            error!(
                error_kind = "portal_interface_registration",
                "portal interface registration failed"
            );
        })?;
        info!("portal interface registered");
        connection
            .request_name(BACKEND_BUS_NAME)
            .await
            .inspect_err(|_| {
                error!(
                    error_kind = "session_bus_name_acquisition",
                    "session bus name acquisition failed"
                );
            })?;
        info!(bus_name = BACKEND_BUS_NAME, "session bus name acquired");
        Self::wait_for_shutdown().await?;
        info!("daemon shutdown requested");
        drop(connection);
        Ok(())
    }

    async fn wait_for_shutdown() -> Result<(), Box<dyn Error>> {
        ctrl_c().await?;
        Ok(())
    }
}

fn create_pipeline<F>(host: Arc<dyn RequestPipeline>, factory: F) -> Arc<dyn RequestPipeline>
where
    F: FnOnce(Arc<dyn RequestPipeline>) -> Arc<dyn RequestPipeline>,
{
    factory(host)
}

#[cfg(test)]
struct HostPipeline {
    calls: Arc<AtomicUsize>,
}

#[cfg(test)]
struct GrantIdentityVerifier;

#[cfg(test)]
struct ManagedWrapper {
    host: Arc<dyn RequestPipeline>,
    managed_app_id: String,
    managed_calls: Arc<AtomicUsize>,
}

#[cfg(test)]
impl RequestPipeline for HostPipeline {
    fn execute(&self, _request: PortalRequest) -> RequestFuture<'_> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(PipelineOutcome::Cancelled) })
    }
}

#[cfg(test)]
impl GrantVerifier for GrantIdentityVerifier {
    fn verify_and_map(
        &self,
        _request: &PortalRequest,
        candidates: &[LocalPath],
    ) -> Result<Vec<LocalPath>, GrantVerificationError> {
        Ok(candidates.to_vec())
    }
}

#[cfg(test)]
impl RequestPipeline for ManagedWrapper {
    fn execute(&self, request: PortalRequest) -> RequestFuture<'_> {
        if request.app_id != self.managed_app_id {
            return self.host.execute(request);
        }
        self.managed_calls.fetch_add(1, Ordering::SeqCst);
        let selection = SelectedFiles {
            paths: vec![LocalPath::new("/sandbox/selection.txt")],
            selected_filter: None,
            choices: Vec::new(),
            writable: None,
        };
        let outcome = GrantValidatedSelection::verify(
            &request,
            selection,
            &GrantIdentityVerifier,
            SelectionLimits::default(),
        )
        .map(PipelineOutcome::SelectedGranted)
        .map_err(|_| RequestExecutionError::GrantDenied);
        Box::pin(async move { outcome })
    }
}

#[cfg(test)]
fn request(app_id: &str, mode: RequestMode) -> PortalRequest {
    PortalRequest {
        request_id: RequestId::from_bytes([1; 16]),
        app_id: app_id.to_owned(),
        parent_window: String::new(),
        title: "Choose a file".to_owned(),
        mode,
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

#[cfg(test)]
#[tokio::test]
async fn factory_runs_once_and_can_route_managed_requests_while_delegating_to_host() {
    let host_calls = Arc::new(AtomicUsize::new(0));
    let managed_calls = Arc::new(AtomicUsize::new(0));
    let factory_calls = Arc::new(AtomicUsize::new(0));
    let host: Arc<dyn RequestPipeline> = Arc::new(HostPipeline {
        calls: Arc::clone(&host_calls),
    });
    let pipeline = create_pipeline(host, {
        let factory_calls = Arc::clone(&factory_calls);
        let managed_calls = Arc::clone(&managed_calls);
        move |host| {
            factory_calls.fetch_add(1, Ordering::SeqCst);
            Arc::new(ManagedWrapper {
                host,
                managed_app_id: "sandbox.app".to_owned(),
                managed_calls,
            }) as Arc<dyn RequestPipeline>
        }
    });

    assert_eq!(factory_calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        pipeline
            .execute(request("desktop.app", RequestMode::OpenFile))
            .await,
        Ok(PipelineOutcome::Cancelled)
    ));
    assert!(matches!(
        pipeline
            .execute(request("sandbox.app", RequestMode::SaveFile))
            .await,
        Ok(PipelineOutcome::SelectedGranted(_))
    ));
    assert_eq!(host_calls.load(Ordering::SeqCst), 1);
    assert_eq!(managed_calls.load(Ordering::SeqCst), 1);
}

#[cfg(test)]
#[tokio::test]
async fn identity_factory_preserves_the_host_pipeline_for_default_serve() {
    let host_calls = Arc::new(AtomicUsize::new(0));
    let host: Arc<dyn RequestPipeline> = Arc::new(HostPipeline {
        calls: Arc::clone(&host_calls),
    });
    let pipeline = create_pipeline(host, |host| host);

    assert!(matches!(
        pipeline
            .execute(request("desktop.app", RequestMode::OpenFile))
            .await,
        Ok(PipelineOutcome::Cancelled)
    ));
    assert_eq!(host_calls.load(Ordering::SeqCst), 1);
}
