use std::{error::Error, fmt, io};

use tracing::subscriber::set_global_default;
use tracing_subscriber::{
    Registry, filter::LevelFilter, fmt as subscriber_fmt, layer::SubscriberExt, reload,
};

#[derive(Debug)]
pub enum LoggingError {
    AlreadyInitialized,
    InvalidLevel,
}

pub struct LoggingHandle {
    filter: reload::Handle<LevelFilter, Registry>,
}

impl LoggingHandle {
    pub fn set_level(&self, value: &str) -> Result<(), LoggingError> {
        self.filter
            .reload(parse_level(value)?)
            .map_err(|_| LoggingError::AlreadyInitialized)
    }
}

pub fn init() -> Result<LoggingHandle, LoggingError> {
    let (filter, handle) = reload::Layer::new(LevelFilter::ERROR);
    let formatter = subscriber_fmt::layer()
        .with_target(true)
        .with_ansi(false)
        .with_writer(io::stderr);
    let subscriber = Registry::default().with(filter).with(formatter);
    set_global_default(subscriber).map_err(|_| LoggingError::AlreadyInitialized)?;
    Ok(LoggingHandle { filter: handle })
}

fn parse_level(value: &str) -> Result<LevelFilter, LoggingError> {
    match value {
        "error" => Ok(LevelFilter::ERROR),
        "warn" => Ok(LevelFilter::WARN),
        "info" => Ok(LevelFilter::INFO),
        "debug" => Ok(LevelFilter::DEBUG),
        "trace" => Ok(LevelFilter::TRACE),
        _ => Err(LoggingError::InvalidLevel),
    }
}

impl fmt::Display for LoggingError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyInitialized => {
                formatter.write_str("the process logger is already initialized")
            }
            Self::InvalidLevel => formatter.write_str("the configured log level is invalid"),
        }
    }
}

impl Error for LoggingError {}

#[cfg(test)]
mod tests {
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
    };

    use super::init;
    use tracing::{debug, error, info, info_span, subscriber::with_default, trace, warn};
    use tracing_subscriber::{Registry, fmt, fmt::writer::MakeWriter, layer::SubscriberExt};

    #[derive(Clone)]
    struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

    impl<'writer> MakeWriter<'writer> for CaptureWriter {
        type Writer = Self;

        fn make_writer(&'writer self) -> Self::Writer {
            self.clone()
        }
    }

    impl Write for CaptureWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .map_err(|_| io::Error::other("capture writer lock is poisoned"))?
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn logger_level_updates_preserve_target_and_request_span_fields() {
        let logger = init().expect("process logger should initialize");
        for level in ["error", "warn", "info", "debug", "trace"] {
            logger
                .set_level(level)
                .expect("configured level should apply");
        }
        assert!(logger.set_level("off").is_err());
        assert!(logger.set_level("INFO").is_err());

        let bytes = Arc::new(Mutex::new(Vec::new()));
        let writer = CaptureWriter(Arc::clone(&bytes));
        let formatter = fmt::layer()
            .with_target(true)
            .with_ansi(false)
            .with_writer(writer);
        let subscriber = Registry::default().with(formatter);

        with_default(subscriber, || {
            error!(marker = "error_event", "logger test event");
            warn!(marker = "warn_event", "logger test event");
            info!(marker = "info_event", "logger test event");
            debug!(marker = "debug_event", "logger test event");
            let span = info_span!(
                "portal_request",
                request_id = "request-test",
                operation = "open-file"
            );
            span.in_scope(|| trace!(marker = "trace_event", "logger test event"));
        });

        let output = String::from_utf8(bytes.lock().expect("writer should unlock").clone())
            .expect("logger output should be UTF-8");
        for marker in [
            "error_event",
            "warn_event",
            "info_event",
            "debug_event",
            "trace_event",
            "request-test",
            "open-file",
        ] {
            assert!(
                output.contains(marker),
                "logger output should contain {marker}"
            );
        }
        assert!(output.contains("termfilechooser_logging::tests"));
        assert!(!output.contains('\u{1b}'));
    }
}
