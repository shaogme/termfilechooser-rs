use std::{
    collections::{HashMap, HashSet},
    error::Error as StdError,
    fmt::{self, Display, Formatter},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use termfilechooser_domain::{
    GrantValidatedSelection, PortalRequest, RequestError, RequestMode, RequestOutcome,
    RequestValidator, ResultValidator, SelectedFiles, SelectionLimits,
};
use termfilechooser_execution_location::ExecutionLocationError;
use termfilechooser_routing_protocol::RequestOperation;
use termfilechooser_session_channel::SessionChannelError;
use tokio::sync::Semaphore;
use tracing::{Instrument, debug, info_span, warn};
use zbus::zvariant::OwnedValue;

use crate::{options::PortalOptionDecoder, response::PortalResponseEncoder};

#[derive(Debug)]
pub enum RequestExecutionError {
    NoRoute(RequestOperation),
    ProviderNotRegistered(String),
    AppInstanceOffline(String),
    GrantDenied,
    ProtocolError,
    Timeout,
    SessionChannel(SessionChannelError),
    ExecutionLocation(ExecutionLocationError),
    LocationNotFound(String),
    ExecutorCatalogMismatch(String),
    HelperExited,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PipelineOutcome {
    SelectedHost(SelectedFiles),
    SelectedGranted(GrantValidatedSelection),
    Cancelled,
    Failed(RequestError),
}

pub type RequestFuture<'a> =
    Pin<Box<dyn Future<Output = Result<PipelineOutcome, RequestExecutionError>> + Send + 'a>>;

pub trait RequestPipeline: Send + Sync + 'static {
    fn execute(&self, request: PortalRequest) -> RequestFuture<'_>;
}

pub struct CompositePipeline {
    host: Arc<dyn RequestPipeline>,
    managed_app_ids: HashSet<String>,
    managed_providers: HashMap<String, Arc<dyn RequestPipeline>>,
}

impl CompositePipeline {
    pub fn new(
        host: Arc<dyn RequestPipeline>,
        managed_app_ids: impl IntoIterator<Item = String>,
        managed_providers: HashMap<String, Arc<dyn RequestPipeline>>,
    ) -> Self {
        Self {
            host,
            managed_app_ids: managed_app_ids.into_iter().collect(),
            managed_providers,
        }
    }

    pub fn execute_request(&self, request: PortalRequest) -> RequestFuture<'_> {
        if self.managed_app_ids.contains(&request.app_id) {
            if let Some(provider) = self.managed_providers.get(&request.app_id) {
                return provider.execute(request);
            }
            let app_id = request.app_id;
            return Box::pin(
                async move { Err(RequestExecutionError::ProviderNotRegistered(app_id)) },
            );
        }
        self.host.execute(request)
    }
}

impl RequestPipeline for CompositePipeline {
    fn execute(&self, request: PortalRequest) -> RequestFuture<'_> {
        self.execute_request(request)
    }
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
            Self::ProviderNotRegistered(app_id) => {
                write!(
                    formatter,
                    "managed provider for '{app_id}' is not registered"
                )
            }
            Self::AppInstanceOffline(app_id) => {
                write!(formatter, "managed app instance for '{app_id}' is offline")
            }
            Self::GrantDenied => formatter.write_str("application grant verification failed"),
            Self::ProtocolError => formatter.write_str("managed app session protocol failed"),
            Self::Timeout => formatter.write_str("managed app request timed out"),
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
    limits: SelectionLimits,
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
        Self::with_limits(max_parallel_requests, pipeline, SelectionLimits::default())
    }

    pub fn with_limits(
        max_parallel_requests: usize,
        pipeline: Arc<dyn RequestPipeline>,
        limits: SelectionLimits,
    ) -> Self {
        Self {
            pipeline,
            limits,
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
            Ok(result) => Self::validated_outcome(&request, result, self.limits),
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

    fn validated_outcome(
        request: &PortalRequest,
        result: PipelineOutcome,
        limits: SelectionLimits,
    ) -> RequestOutcome {
        match result {
            PipelineOutcome::SelectedHost(selected) => {
                match ResultValidator::validate_host(request, selected, limits) {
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
            PipelineOutcome::SelectedGranted(selected) => {
                match ResultValidator::validate_granted(request, selected, limits) {
                    Ok(results) => RequestOutcome::Success(results),
                    Err(error) => {
                        warn!(
                            request_id = %request.request_id.as_str(),
                            error_code = "grant_result_validation_failed",
                            "managed result rejected"
                        );
                        RequestOutcome::Failed(error)
                    }
                }
            }
            PipelineOutcome::Cancelled => RequestOutcome::Cancelled,
            PipelineOutcome::Failed(error) => RequestOutcome::Failed(error),
        }
    }

    fn pipeline_failure(error: RequestExecutionError) -> RequestOutcome {
        match error {
            RequestExecutionError::NoRoute(_) => {
                RequestOutcome::Failed(RequestError::UnsupportedSelection)
            }
            RequestExecutionError::ProviderNotRegistered(_)
            | RequestExecutionError::AppInstanceOffline(_)
            | RequestExecutionError::GrantDenied
            | RequestExecutionError::ProtocolError
            | RequestExecutionError::Timeout
            | RequestExecutionError::SessionChannel(_)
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
        collections::HashMap,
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
        ChoiceSelection, GrantValidatedSelection, GrantVerificationError, GrantVerifier, LocalPath,
        PortalRequest, PortalResponseCode, RequestError, RequestId, RequestMode, RequestOutcome,
        SelectedFiles, SelectionLimits,
    };
    use termfilechooser_execution_location::ExecutionLocationError;
    use termfilechooser_routing_protocol::RequestOperation;
    use termfilechooser_session_channel::SessionChannelError;
    use tokio::{spawn, task::yield_now};
    use zbus::zvariant::{OwnedValue, Value};

    use crate::{options::PortalOptionDecoder, response::PortalResponseEncoder};

    use super::{
        BackendInvocation, BackendService, CompositePipeline, PipelineOutcome,
        RequestExecutionError, RequestFuture, RequestPipeline,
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

    struct OfflinePipeline;

    struct IdentityVerifier;

    impl GrantVerifier for IdentityVerifier {
        fn verify_and_map(
            &self,
            _request: &PortalRequest,
            candidates: &[LocalPath],
        ) -> Result<Vec<LocalPath>, GrantVerificationError> {
            Ok(candidates.to_vec())
        }
    }

    impl RequestPipeline for CountingPipeline {
        fn execute(&self, _request: PortalRequest) -> RequestFuture<'_> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(PipelineOutcome::Cancelled) })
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
            Box::pin(async move { Ok(PipelineOutcome::SelectedHost(selection)) })
        }
    }

    impl RequestPipeline for OfflinePipeline {
        fn execute(&self, _request: PortalRequest) -> RequestFuture<'_> {
            Box::pin(async {
                Err(RequestExecutionError::AppInstanceOffline(
                    "test.app".to_owned(),
                ))
            })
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
    async fn managed_app_routing_has_no_host_fallback_when_provider_is_missing_or_offline() {
        let calls = Arc::new(AtomicUsize::new(0));
        let host: Arc<dyn RequestPipeline> = Arc::new(CountingPipeline {
            calls: Arc::clone(&calls),
        });
        let request = PortalOptionDecoder::decode(invocation("/request/managed"))
            .expect("request options should decode");
        let no_provider =
            CompositePipeline::new(Arc::clone(&host), [request.app_id.clone()], HashMap::new());
        assert!(matches!(
            no_provider.execute(request.clone()).await,
            Err(RequestExecutionError::ProviderNotRegistered(_))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let providers: HashMap<String, Arc<dyn RequestPipeline>> = HashMap::from([(
            request.app_id.clone(),
            Arc::new(OfflinePipeline) as Arc<dyn RequestPipeline>,
        )]);
        let offline =
            CompositePipeline::new(Arc::clone(&host), [request.app_id.clone()], providers);
        assert!(matches!(
            offline.execute(request).await,
            Err(RequestExecutionError::AppInstanceOffline(_))
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let mut unmanaged = PortalOptionDecoder::decode(invocation("/request/host"))
            .expect("request options should decode");
        unmanaged.app_id = "other.app".to_owned();
        let result = offline.execute(unmanaged).await;
        assert!(matches!(result, Ok(PipelineOutcome::Cancelled)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn backend_encodes_granted_app_visible_paths_without_host_metadata() {
        let request = PortalOptionDecoder::decode(invocation("/request/grant"))
            .expect("request options should decode");
        let selection = SelectedFiles {
            paths: vec![LocalPath::from_bytes(
                b"/sandbox/path-hidden-from-host\xff".to_vec(),
            )],
            selected_filter: None,
            choices: Vec::new(),
            writable: Some(false),
        };
        let granted = GrantValidatedSelection::verify(
            &request,
            selection,
            &IdentityVerifier,
            SelectionLimits::default(),
        )
        .expect("grant verifier should validate the app-visible path");
        let outcome = BackendService::validated_outcome(
            &request,
            PipelineOutcome::SelectedGranted(granted),
            SelectionLimits::default(),
        );
        let RequestOutcome::Success(results) = outcome else {
            panic!("grant-validated path should become a portal success");
        };
        assert!(results.uris[0].contains("%FF"));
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
