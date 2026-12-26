use std::{env, error::Error, ffi::OsString, path::PathBuf, sync::Arc, time::Duration};

use termfilechooser_backend::{
    BACKEND_BUS_NAME, BackendInterface, BackendService, TerminalExecutor, TerminalExecutorOptions,
};
use termfilechooser_config::Config;
use tokio::signal::ctrl_c;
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
    pub async fn run() -> Result<(), Box<dyn Error>> {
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
            DaemonCommand::Serve => Self::run_session().await,
        }
    }

    fn check_config(path: PathBuf) -> Result<(), Box<dyn Error>> {
        let config = Config::load_from(path)?;
        println!("configuration valid (schema {})", config.schema_version());
        Ok(())
    }

    async fn run_session() -> Result<(), Box<dyn Error>> {
        let config = Config::load()?;
        println!(
            "starting termfilechooser-rs daemon with config schema {}",
            config.schema_version()
        );
        let connection = Connection::session().await?;
        let daemon_path = env::current_exe()?;
        let ui_path = daemon_path
            .parent()
            .ok_or("daemon executable path has no parent directory")?
            .join("termfilechooser-ui");
        let interaction_timeout = match config.interaction_timeout_ms() {
            0 => None,
            milliseconds => Some(Duration::from_millis(milliseconds)),
        };
        let executor = TerminalExecutor::new(TerminalExecutorOptions {
            launcher: config.terminal_launcher().to_vec(),
            title_format: config.terminal_title_format().to_owned(),
            ui_path,
            runtime_subdir: config.runtime_subdir().to_owned(),
            request_start_timeout: Duration::from_millis(config.request_start_timeout_ms()),
            interaction_timeout,
            ipc_timeout: Duration::from_millis(config.ipc_timeout_ms()),
            max_frame_bytes: config.max_ipc_frame_bytes(),
        });
        let backend = BackendInterface::new(BackendService::new(
            config.max_parallel_requests(),
            Arc::new(executor),
        ));
        backend.register(&connection).await?;
        connection.request_name(BACKEND_BUS_NAME).await?;
        println!("owned session bus name {BACKEND_BUS_NAME}");
        Self::wait_for_shutdown().await?;
        drop(connection);
        Ok(())
    }

    async fn wait_for_shutdown() -> Result<(), Box<dyn Error>> {
        ctrl_c().await?;
        Ok(())
    }
}
