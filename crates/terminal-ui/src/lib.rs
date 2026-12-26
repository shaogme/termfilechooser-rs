//! Request presentation and configured manager dispatch for the terminal helper.

mod prompt;
mod run;

use std::process::exit;

pub struct TerminalUi;

impl TerminalUi {
    pub fn run() -> ! {
        match run::UiRunner::run() {
            Ok(()) => exit(0),
            Err(error) => {
                eprintln!("termfilechooser-ui: {error}");
                exit(2);
            }
        }
    }
}
