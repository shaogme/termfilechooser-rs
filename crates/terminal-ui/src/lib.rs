//! Request presentation and configured manager dispatch for the terminal helper.

mod chooser;
mod prompt;
mod run;

pub use chooser::{
    ChooserApi, ChooserDriver, ChooserError, ChooserInteraction, ChooserOutcome, ManagedAppSession,
};
pub use prompt::TerminalChooserInteraction;

use std::process::exit;

use termfilechooser_logging::init;
use tracing::error;

pub struct TerminalUi;

impl TerminalUi {
    pub fn run() -> ! {
        let logger = match init() {
            Ok(logger) => logger,
            Err(_) => exit(2),
        };
        match run::UiRunner::run(logger) {
            Ok(()) => exit(0),
            Err(error) => {
                error!(error_code = %error, "terminal helper stopped after an error");
                exit(2);
            }
        }
    }
}
