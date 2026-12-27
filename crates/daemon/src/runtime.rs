use std::{env, error::Error, ffi::OsString, path::PathBuf, sync::Arc, time::Duration};

use termfilechooser_backend::{
    BACKEND_BUS_NAME, BackendInterface, BackendRuntime, BackendRuntimeOptions, BackendService,
    ManagedProviderRegistry,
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

const VERSION: &str = env!("CARGO_PKG_VERSION");
const USAGE: &str = "Usage: termfilechooser-daemon [--help | --version | --check-config PATH]";

enum DaemonCommand {
    Serve,
    Help,
    Version,
    CheckConfig(PathBuf),
}

pub struct Daemon;

#[derive(Default)]
pub struct DaemonOptions {
    managed_providers: ManagedProviderRegistry,
}

impl DaemonOptions {
    pub fn new(managed_providers: ManagedProviderRegistry) -> Self {
        Self { managed_providers }
    }
}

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
            DaemonCommand::Serve => Self::run_session(logger, DaemonOptions::default()).await,
        }
    }

    pub async fn run_with_options(
        logger: &LoggingHandle,
        options: DaemonOptions,
    ) -> Result<(), Box<dyn Error>> {
        Self::run_session(logger, options).await
    }

    fn check_config(path: PathBuf) -> Result<(), Box<dyn Error>> {
        let config = Config::load_from(path)?;
        println!("configuration valid (schema {})", config.schema_version());
        Ok(())
    }

    async fn run_session(
        logger: &LoggingHandle,
        options: DaemonOptions,
    ) -> Result<(), Box<dyn Error>> {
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
        let pipeline = options.managed_providers.compose(Arc::new(runtime));
        let backend = BackendInterface::new(BackendService::with_limits(
            config.max_parallel_requests(),
            Arc::new(pipeline),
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
