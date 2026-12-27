use std::{
    collections::{HashMap, HashSet},
    error::Error as StdError,
    fmt::{self, Display, Formatter},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use termfilechooser_domain::{
    PortalRequest, RequestError, RequestMode, RequestOutcome, RequestValidator, ResultValidator,
};
use termfilechooser_execution_location::ExecutionLocationError;
use termfilechooser_routing_protocol::RequestOperation;
use termfilechooser_session_channel::{ExecutionErrorCode, ExecutionResult, SessionChannelError};
use tokio::sync::Semaphore;
use tracing::{Instrument, debug, info_span, warn};
use zbus::zvariant::OwnedValue;

use crate::{options::PortalOptionDecoder, response::PortalResponseEncoder};

#[derive(Debug)]
pub enum RequestExecutionError {
    NoRoute(RequestOperation),
    SessionChannel(SessionChannelError),
    ExecutionLocation(ExecutionLocationError),
    LocationNotFound(String),
    ExecutorCatalogMismatch(String),
    HelperExited,
}

pub type RequestFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ExecutionResult, RequestExecutionError>> + Send + 'a>>;

pub trait RequestPipeline: Send + Sync + 'static {
    fn execute(&self, request: PortalRequest) -> RequestFuture<'_>;
}

impl Display for RequestExecutionError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoRoute(operation) => {
                write!(
                    formatter,
                    "no executor route matches {}",
                    operation.as_str()
                )
            }
            Self::SessionChannel(error) => write!(formatter, "session channel failed: {error}"),
            Self::ExecutionLocation(error) => {
                write!(formatter, "execution location failed: {error}")
            }
            Self::LocationNotFound(id) => {
                write!(formatter, "execution location '{id}' is not configured")
            }
            Self::ExecutorCatalogMismatch(id) => {
                write!(formatter, "route references unknown executor '{id}'")
            }
            Self::HelperExited => formatter.write_str("UI helper exited before returning a result"),
        }
    }
}

impl StdError for RequestExecutionError {}

#[derive(Clone)]
pub struct BackendService {
    pipeline: Arc<dyn RequestPipeline>,
    permits: Arc<Semaphore>,
    active_handles: Arc<Mutex<HashSet<String>>>,
}

pub(crate) struct BackendInvocation {
    pub(crate) handle: String,
    pub(crate) app_id: String,
    pub(crate) parent_window: String,
    pub(crate) title: String,
    pub(crate) mode: RequestMode,
    pub(crate) options: HashMap<String, OwnedValue>,
}

struct ActiveHandleGuard {
    active_handles: Arc<Mutex<HashSet<String>>>,
    handle: String,
}

impl BackendService {
    pub fn new(max_parallel_requests: usize, pipeline: Arc<dyn RequestPipeline>) -> Self {
        Self {
            pipeline,
            permits: Arc::new(Semaphore::new(max_parallel_requests.clamp(1, 64))),
            active_handles: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub(crate) async fn dispatch(
        &self,
        invocation: BackendInvocation,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let _handle_guard = match self.begin_handle(invocation.handle.clone()) {
            Ok(guard) => guard,
            Err(()) => {
                warn!(
                    error_code = "duplicate_or_unavailable_handle",
                    "portal request rejected"
                );
                return PortalResponseEncoder::error();
            }
        };
        let _permit = match self.permits.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                warn!(
                    error_code = "parallel_capacity_exhausted",
                    "portal request rejected"
                );
                return PortalResponseEncoder::error();
            }
        };
        let request = match PortalOptionDecoder::decode(invocation) {
            Ok(request) => request,
            Err(_) => {
                warn!(
                    error_code = "invalid_portal_options",
                    "portal request rejected"
                );
                return PortalResponseEncoder::error();
            }
        };
        let operation = RequestOperation::from_request(&request);
        let span = info_span!(
            "portal_request",
            request_id = %request.request_id.as_str(),
            operation = operation.as_str()
        );
        if RequestValidator::validate(&request).is_err() {
            warn!(
                request_id = %request.request_id.as_str(),
                operation = operation.as_str(),
                error_code = "request_validation_failed",
                "portal request rejected"
            );
            return PortalResponseEncoder::error();
        }
        let outcome = match self
            .pipeline
            .execute(request.clone())
            .instrument(span)
            .await
        {
            Ok(result) => Self::validated_outcome(&request, result),
            Err(error) => Self::pipeline_failure(error),
        };
        let response = PortalResponseEncoder::encode(outcome);
        debug!(
            request_id = %request.request_id.as_str(),
            operation = operation.as_str(),
            response_code = response.0,
            "portal response completed"
        );
        response
    }

    fn begin_handle(&self, handle: String) -> Result<ActiveHandleGuard, ()> {
        let mut active_handles = self.active_handles.lock().map_err(|_| ())?;
        if !active_handles.insert(handle.clone()) {
            return Err(());
        }
        drop(active_handles);
        Ok(ActiveHandleGuard {
            active_handles: Arc::clone(&self.active_handles),
            handle,
        })
    }

    fn validated_outcome(request: &PortalRequest, result: ExecutionResult) -> RequestOutcome {
        match result {
            ExecutionResult::Selected(selected) => {
                match ResultValidator::validate(request, selected) {
                    Ok(results) => RequestOutcome::Success(results),
                    Err(error) => {
                        warn!(
                            request_id = %request.request_id.as_str(),
                            error_code = "result_validation_failed",
                            "helper result rejected"
                        );
                        RequestOutcome::Failed(error)
                    }
                }
            }
            ExecutionResult::Cancelled => RequestOutcome::Cancelled,
            ExecutionResult::Failed(ExecutionErrorCode::InvalidTask) => {
                RequestOutcome::Failed(RequestError::InvalidOptions)
            }
            ExecutionResult::Failed(
                ExecutionErrorCode::ManagerFailed | ExecutionErrorCode::Internal,
            ) => RequestOutcome::Failed(RequestError::InvalidSelection),
        }
    }

    fn pipeline_failure(error: RequestExecutionError) -> RequestOutcome {
        match error {
            RequestExecutionError::NoRoute(_) => {
                RequestOutcome::Failed(RequestError::UnsupportedSelection)
            }
            RequestExecutionError::SessionChannel(_)
            | RequestExecutionError::ExecutionLocation(_)
            | RequestExecutionError::LocationNotFound(_)
            | RequestExecutionError::ExecutorCatalogMismatch(_)
            | RequestExecutionError::HelperExited => {
                RequestOutcome::Failed(RequestError::InvalidSelection)
            }
        }
    }
}

impl Drop for ActiveHandleGuard {
    fn drop(&mut self) {
        if let Ok(mut active_handles) = self.active_handles.lock() {
            active_handles.remove(&self.handle);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env::temp_dir,
        fs,
        future::pending,
        io::ErrorKind,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use termfilechooser_domain::{
        ChoiceSelection, LocalPath, PortalRequest, PortalResponseCode, RequestError, RequestId,
        RequestMode, RequestOutcome, SelectedFiles,
    };
    use termfilechooser_execution_location::ExecutionLocationError;
    use termfilechooser_routing_protocol::RequestOperation;
    use termfilechooser_session_channel::{ExecutionResult, SessionChannelError};
    use tokio::{spawn, task::yield_now};
    use zbus::zvariant::{OwnedValue, Value};

    use crate::response::PortalResponseEncoder;

    use super::{
        BackendInvocation, BackendService, RequestExecutionError, RequestFuture, RequestPipeline,
    };

    struct CountingPipeline {
        calls: Arc<AtomicUsize>,
    }

    struct PendingPipeline {
        calls: Arc<AtomicUsize>,
    }

    struct SelectedPipeline {
        selection: SelectedFiles,
    }

    impl RequestPipeline for CountingPipeline {
        fn execute(&self, _request: PortalRequest) -> RequestFuture<'_> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(ExecutionResult::Cancelled) })
        }
    }

    impl RequestPipeline for PendingPipeline {
        fn execute(&self, _request: PortalRequest) -> RequestFuture<'_> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(pending())
        }
    }

    impl RequestPipeline for SelectedPipeline {
        fn execute(&self, _request: PortalRequest) -> RequestFuture<'_> {
            let selection = self.selection.clone();
            Box::pin(async move { Ok(ExecutionResult::Selected(selection)) })
        }
    }

    async fn wait_for_calls(calls: &AtomicUsize, expected: usize) {
        for _ in 0..100 {
            if calls.load(Ordering::SeqCst) >= expected {
                return;
            }
            yield_now().await;
        }
        panic!("request pipeline was not called {expected} times");
    }

    fn invocation(handle: &str) -> BackendInvocation {
        BackendInvocation {
            handle: handle.to_owned(),
            app_id: "test.app".to_owned(),
            parent_window: String::new(),
            title: "Choose".to_owned(),
            mode: RequestMode::OpenFile,
            options: Default::default(),
        }
    }

    fn selected(path: &str, writable: Option<bool>) -> SelectedFiles {
        SelectedFiles {
            paths: vec![LocalPath::new(path)],
            selected_filter: None,
            choices: Vec::<ChoiceSelection>::new(),
            writable,
        }
    }

    #[tokio::test]
    async fn cancellation_returns_an_empty_reply_and_releases_the_portal_handle() {
        let calls = Arc::new(AtomicUsize::new(0));
        let service = BackendService::new(
            1,
            Arc::new(CountingPipeline {
                calls: Arc::clone(&calls),
            }),
        );
        let first = service.dispatch(invocation("/request/first")).await;
        let second = service.dispatch(invocation("/request/first")).await;
        assert_eq!(first.0, 1);
        assert!(first.1.is_empty());
        assert_eq!(second.0, 1);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn dropped_backend_calls_release_duplicate_handle_and_capacity_guards() {
        let calls = Arc::new(AtomicUsize::new(0));
        let service = BackendService::new(
            1,
            Arc::new(PendingPipeline {
                calls: Arc::clone(&calls),
            }),
        );
        let request_service = service.clone();
        let task = spawn(async move {
            request_service
                .dispatch(invocation("/request/pending"))
                .await
        });
        wait_for_calls(&calls, 1).await;
        let duplicate = service.dispatch(invocation("/request/pending")).await;
        assert_eq!(duplicate.0, 2);
        task.abort();
        let _ = task.await;
        let request_service = service.clone();
        let task = spawn(async move {
            request_service
                .dispatch(invocation("/request/pending"))
                .await
        });
        wait_for_calls(&calls, 2).await;
        task.abort();
        let _ = task.await;
    }

    #[tokio::test]
    async fn parallel_request_limit_rejects_overload_without_waiting() {
        let calls = Arc::new(AtomicUsize::new(0));
        let service = BackendService::new(
            1,
            Arc::new(PendingPipeline {
                calls: Arc::clone(&calls),
            }),
        );
        let request_service = service.clone();
        let task = spawn(async move { request_service.dispatch(invocation("/request/one")).await });
        wait_for_calls(&calls, 1).await;
        let overloaded = service.dispatch(invocation("/request/two")).await;
        assert_eq!(overloaded.0, 2);
        assert!(overloaded.1.is_empty());
        task.abort();
        let _ = task.await;
    }

    #[tokio::test]
    async fn malformed_options_do_not_start_the_request_pipeline() {
        let calls = Arc::new(AtomicUsize::new(0));
        let service = BackendService::new(
            2,
            Arc::new(CountingPipeline {
                calls: Arc::clone(&calls),
            }),
        );
        let mut malformed = invocation("/request/malformed");
        malformed.options.insert(
            "multiple".to_owned(),
            OwnedValue::try_from(Value::new("true".to_owned()))
                .expect("string option should be representable"),
        );
        let result = service.dispatch(malformed).await;
        assert_eq!(result.0, 2);
        assert!(result.1.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn open_and_save_results_are_validated_and_encoded_without_touching_save_targets() {
        let directory = temp_dir().join(format!(
            "termfilechooser-backend-result-{}",
            RequestId::from_bytes([37; 16]).as_str()
        ));
        fs::create_dir(&directory).expect("test directory should be created");
        let existing_file = directory.join("existing file #1.txt");
        fs::write(&existing_file, b"content").expect("test file should be created");
        let open_service = BackendService::new(
            1,
            Arc::new(SelectedPipeline {
                selection: selected(
                    existing_file.to_str().expect("test path is UTF-8"),
                    Some(false),
                ),
            }),
        );
        let opened = open_service.dispatch(invocation("/request/open")).await;
        assert_eq!(opened.0, 0);
        let opened_uris = Vec::<String>::try_from(
            opened
                .1
                .get("uris")
                .expect("successful reply includes URIs")
                .clone(),
        )
        .expect("URI field is an array of strings");
        assert_eq!(opened_uris.len(), 1);
        assert!(opened_uris[0].contains("existing%20file%20%231.txt"));

        let save_target = directory.join("new file $.txt");
        let save_service = BackendService::new(
            1,
            Arc::new(SelectedPipeline {
                selection: selected(save_target.to_str().expect("test path is UTF-8"), None),
            }),
        );
        let mut save_invocation = invocation("/request/save");
        save_invocation.mode = RequestMode::SaveFile;
        let saved = save_service.dispatch(save_invocation).await;
        assert_eq!(saved.0, 0);
        assert!(!saved.1.contains_key("writable"));
        assert!(!save_target.exists());
        fs::remove_dir_all(directory).expect("test directory should be removed");
    }

    #[tokio::test]
    async fn route_session_launch_and_helper_failures_map_to_empty_portal_errors() {
        let failures = [
            RequestExecutionError::NoRoute(RequestOperation::OpenFile),
            RequestExecutionError::SessionChannel(SessionChannelError::Timeout),
            RequestExecutionError::ExecutionLocation(ExecutionLocationError::SpawnFailed(
                ErrorKind::NotFound,
            )),
            RequestExecutionError::ExecutorCatalogMismatch("missing".to_owned()),
            RequestExecutionError::LocationNotFound("host".to_owned()),
            RequestExecutionError::HelperExited,
        ];
        assert_eq!(
            BackendService::pipeline_failure(RequestExecutionError::NoRoute(
                RequestOperation::OpenFile
            )),
            RequestOutcome::Failed(RequestError::UnsupportedSelection)
        );
        for failure in failures {
            assert_eq!(
                BackendService::pipeline_failure(failure).response_code(),
                PortalResponseCode::Error
            );
        }
        let response = PortalResponseEncoder::encode(BackendService::pipeline_failure(
            RequestExecutionError::HelperExited,
        ));
        assert_eq!(response.0, 2);
        assert!(response.1.is_empty());
    }
}
