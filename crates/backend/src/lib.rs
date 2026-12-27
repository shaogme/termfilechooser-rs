//! Frozen D-Bus backend identity and request handling boundary.

mod dbus;
mod managed;
mod options;
mod response;
mod runtime;
mod service;

pub use dbus::BackendInterface;
pub use managed::{ManagedAppProvider, ManagedProviderRegistry, ProviderRegistryError};
pub use runtime::{BackendRuntime, BackendRuntimeOptions};
pub use service::{
    BackendService, CompositePipeline, PipelineOutcome, RequestExecutionError, RequestFuture,
    RequestPipeline,
};

pub const BACKEND_BUS_NAME: &str = "org.freedesktop.impl.portal.desktop.termfilechooser_rs";
pub const BACKEND_OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";
pub const BACKEND_INTERFACE: &str = "org.freedesktop.impl.portal.FileChooser";
