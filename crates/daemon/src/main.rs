use std::process::exit;

use termfilechooser_daemon::Daemon;
use termfilechooser_logging::init;
use tracing::error;

#[tokio::main]
async fn main() {
    let logger = match init() {
        Ok(logger) => logger,
        Err(_) => exit(1),
    };
    if Daemon::run(&logger).await.is_err() {
        error!(
            error_code = "daemon_failed",
            "daemon stopped after an error"
        );
        exit(1);
    }
}
