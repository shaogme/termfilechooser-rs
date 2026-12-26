use std::{
    collections::{HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex},
};

use termfilechooser_domain::{
    PortalRequest, RequestError, RequestMode, RequestOutcome, RequestValidator, ResultValidator,
};
use termfilechooser_ui_protocol::{UiErrorCode, UiResult};
use tokio::sync::Semaphore;
use zbus::zvariant::OwnedValue;

use crate::{options::PortalOptionDecoder, response::PortalResponseEncoder};

pub type RequestFuture<'a> = Pin<Box<dyn Future<Output = UiResult> + Send + 'a>>;

pub trait RequestExecutor: Send + Sync + 'static {
    fn execute(&self, request: PortalRequest) -> RequestFuture<'_>;
}

#[derive(Clone, Copy)]
pub struct UnavailableExecutor;

impl RequestExecutor for UnavailableExecutor {
    fn execute(&self, _request: PortalRequest) -> RequestFuture<'_> {
        Box::pin(async { UiResult::Failed(UiErrorCode::Internal) })
    }
}

#[derive(Clone)]
pub struct BackendService {
    executor: Arc<dyn RequestExecutor>,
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
    pub fn new(max_parallel_requests: usize, executor: Arc<dyn RequestExecutor>) -> Self {
        Self {
            executor,
            permits: Arc::new(Semaphore::new(max_parallel_requests.clamp(1, 64))),
            active_handles: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub(crate) async fn dispatch(
        &self,
        invocation: BackendInvocation,
    ) -> (u32, HashMap<String, OwnedValue>) {
        let handle_guard = match self.begin_handle(invocation.handle.clone()) {
            Ok(guard) => guard,
            Err(()) => return PortalResponseEncoder::error(),
        };
        let permit = match self.permits.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => return PortalResponseEncoder::error(),
        };
        let request = match PortalOptionDecoder::decode(invocation) {
            Ok(request) => request,
            Err(_) => return PortalResponseEncoder::error(),
        };
        if RequestValidator::validate(&request).is_err() {
            return PortalResponseEncoder::error();
        }
        let selected = self.executor.execute(request.clone()).await;
        let outcome = Self::validated_outcome(&request, selected);
        let encoded = PortalResponseEncoder::encode(outcome);
        drop(permit);
        drop(handle_guard);
        encoded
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

    fn validated_outcome(request: &PortalRequest, result: UiResult) -> RequestOutcome {
        match result {
            UiResult::Selected(selected) => match ResultValidator::validate(request, selected) {
                Ok(results) => RequestOutcome::Success(results),
                Err(error) => RequestOutcome::Failed(error),
            },
            UiResult::Cancelled => RequestOutcome::Cancelled,
            UiResult::Failed(UiErrorCode::InvalidRequest) => {
                RequestOutcome::Failed(RequestError::InvalidOptions)
            }
            UiResult::Failed(
                UiErrorCode::UnsupportedCapability
                | UiErrorCode::ManagerFailed
                | UiErrorCode::ProtocolMismatch
                | UiErrorCode::Internal,
            ) => RequestOutcome::Failed(RequestError::InvalidSelection),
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
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use termfilechooser_domain::{
        ChoiceSelection, LocalPath, PortalRequest, RequestId, RequestMode, RequestOptions,
        SelectedFiles,
    };
    use termfilechooser_ui_protocol::UiResult;
    use tokio::{spawn, task::yield_now};
    use zbus::zvariant::{OwnedValue, Value};

    use crate::response::PortalResponseEncoder;

    use super::{BackendInvocation, BackendService, RequestExecutor, RequestFuture};

    struct CountingExecutor {
        calls: Arc<AtomicUsize>,
    }

    impl RequestExecutor for CountingExecutor {
        fn execute(&self, _request: PortalRequest) -> RequestFuture<'_> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { UiResult::Cancelled })
        }
    }

    struct PendingExecutor {
        calls: Arc<AtomicUsize>,
    }

    struct SelectedExecutor {
        selection: SelectedFiles,
    }

    impl RequestExecutor for PendingExecutor {
        fn execute(&self, _request: PortalRequest) -> RequestFuture<'_> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(pending())
        }
    }

    impl RequestExecutor for SelectedExecutor {
        fn execute(&self, _request: PortalRequest) -> RequestFuture<'_> {
            let selection = self.selection.clone();
            Box::pin(async move { UiResult::Selected(selection) })
        }
    }

    async fn wait_for_calls(calls: &AtomicUsize, expected: usize) {
        for _ in 0..100 {
            if calls.load(Ordering::SeqCst) >= expected {
                return;
            }
            yield_now().await;
        }
        panic!("request executor was not called {expected} times");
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
    async fn cancelled_and_failed_calls_return_empty_results_and_release_the_handle() {
        let calls = Arc::new(AtomicUsize::new(0));
        let service = BackendService::new(
            1,
            Arc::new(CountingExecutor {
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
    async fn a_dropped_backend_call_releases_its_handle_and_concurrency_permit() {
        let calls = Arc::new(AtomicUsize::new(0));
        let service = BackendService::new(
            1,
            Arc::new(PendingExecutor {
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
            Arc::new(PendingExecutor {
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
    async fn malformed_options_do_not_start_the_executor() {
        let calls = Arc::new(AtomicUsize::new(0));
        let service = BackendService::new(
            2,
            Arc::new(CountingExecutor {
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
            Arc::new(SelectedExecutor {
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
            Arc::new(SelectedExecutor {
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

    #[test]
    fn execution_results_are_validated_before_the_portal_reply() {
        let request = PortalRequest {
            request_id: RequestId::from_bytes([9; 16]),
            app_id: "test.app".to_owned(),
            parent_window: String::new(),
            title: "Choose".to_owned(),
            mode: RequestMode::OpenFile,
            options: RequestOptions {
                accept_label: None,
                modal: false,
                multiple: false,
                directory: false,
                writable: false,
                filters: Vec::new(),
                current_filter: None,
                choices: Vec::new(),
                current_folder: None,
                current_name: None,
                current_file: None,
            },
        };
        let outcome = BackendService::validated_outcome(
            &request,
            UiResult::Selected(selected("/missing/termfilechooser-file", Some(false))),
        );
        let response = PortalResponseEncoder::encode(outcome);
        assert_eq!(response.0, 2);
        assert!(response.1.is_empty());
    }
}
