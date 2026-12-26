use std::process::exit;

use termfilechooser_daemon::Daemon;

#[tokio::main]
async fn main() {
    if let Err(error) = Daemon::run().await {
        eprintln!("termfilechooser-daemon: {error}");
        exit(1);
    }
}
