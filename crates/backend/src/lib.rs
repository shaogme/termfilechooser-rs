//! Frozen D-Bus backend identity and request handling boundary.

mod dbus;
mod options;
mod response;
mod service;
mod session;
mod terminal;

pub use dbus::BackendInterface;
pub use service::{BackendService, RequestExecutor, RequestFuture, UnavailableExecutor};
pub use session::{RequestSession, SessionError};
pub use terminal::{TerminalExecutor, TerminalExecutorOptions};

pub const BACKEND_BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.termfilechooser_rs";
pub const BACKEND_OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";
pub const BACKEND_INTERFACE: &str = "org.freedesktop.impl.portal.FileChooser";
