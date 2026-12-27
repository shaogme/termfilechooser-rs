use std::{
    collections::HashMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use termfilechooser_domain::{LocalPath, PortalRequest, RequestError};
use termfilechooser_execution_location::{
    ExecutionHandle, ExecutionLocationRegistry, ExecutionPlacement, LaunchRequest,
};
use termfilechooser_routing_protocol::{
    RequestOperation, RequestRouter, RouteDecision, RouteQuery, RouteTable,
};
use termfilechooser_session_channel::{
    ChooserSettings, ExecuteTask, ExecutionErrorCode, ExecutionResult, ExecutorCandidate,
    SessionChannel, SessionChannelFactory, TaskLimits,
};
use tokio::{pin, select, time::timeout};
use tracing::{debug, error, trace, warn};

use crate::service::{PipelineOutcome, RequestExecutionError, RequestFuture, RequestPipeline};

pub struct BackendRuntimeOptions {
    pub router: Arc<dyn RequestRouter>,
    pub routes: RouteTable,
    pub executors: Vec<ExecutorCandidate>,
    pub channels: Arc<dyn SessionChannelFactory>,
    pub locations: ExecutionLocationRegistry,
    pub placement: ExecutionPlacement,
    pub helper_binary: PathBuf,
    pub title_format: String,
    pub chooser: ChooserSettings,
    pub limits: TaskLimits,
    pub interaction_timeout: Option<Duration>,
}

pub struct BackendRuntime {
    router: Arc<dyn RequestRouter>,
    routes: RouteTable,
    executors: HashMap<String, ExecutorCandidate>,
    channels: Arc<dyn SessionChannelFactory>,
    locations: ExecutionLocationRegistry,
    placement: ExecutionPlacement,
    helper_binary: PathBuf,
    title_format: String,
    chooser: ChooserSettings,
    limits: TaskLimits,
    interaction_timeout: Option<Duration>,
}

impl BackendRuntime {
    pub fn new(options: BackendRuntimeOptions) -> Self {
        Self {
            router: options.router,
            routes: options.routes,
            executors: options
                .executors
                .into_iter()
                .map(|executor| (executor.id.clone(), executor))
                .collect(),
            channels: options.channels,
            locations: options.locations,
            placement: options.placement,
            helper_binary: options.helper_binary,
            title_format: options.title_format,
            chooser: options.chooser,
            limits: options.limits,
            interaction_timeout: options.interaction_timeout,
        }
    }

    async fn execute_request(
        &self,
        request: PortalRequest,
    ) -> Result<ExecutionResult, RequestExecutionError> {
        let query = RouteQuery {
            request_id: request.request_id.clone(),
            app_id: request.app_id.clone(),
            operation: RequestOperation::from_request(&request),
            hints: Vec::new(),
        };
        let decision = self.router.route(&query, &self.routes);
        let executor_ids = match &decision {
            RouteDecision::Matched { candidates, .. } => {
                debug!(candidate_count = candidates.len(), "request route matched");
                candidates
            }
            RouteDecision::NoRoute { operation } => {
                warn!(
                    operation = operation.as_str(),
                    error_code = "no_route",
                    "request route missed"
                );
                return Err(RequestExecutionError::NoRoute(*operation));
            }
        };
        let candidates = executor_ids
            .iter()
            .map(|id| {
                self.executors.get(id.as_str()).cloned().ok_or_else(|| {
                    error!(
                        error_code = "executor_catalog_mismatch",
                        "request route references an unavailable executor"
                    );
                    RequestExecutionError::ExecutorCatalogMismatch(id.as_str().to_owned())
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let opened = self
            .channels
            .open(request.request_id.clone())
            .map_err(|error| {
                error!(
                    error_code = error.code(),
                    "session channel could not be opened"
                );
                RequestExecutionError::SessionChannel(error)
            })?;
        trace!("session channel opened");
        let location_id = self.placement.resolve(&decision).ok_or_else(|| {
            warn!(
                error_code = "execution_placement_missing",
                "request placement could not be resolved"
            );
            RequestExecutionError::NoRoute(query.operation)
        })?;
        let location = self.locations.get(location_id).ok_or_else(|| {
            error!(
                error_code = "location_not_found",
                "configured execution location is unavailable"
            );
            RequestExecutionError::LocationNotFound(location_id.as_str().to_owned())
        })?;
        let title = Self::display_title(&format!("{}: {}", self.title_format, request.title));
        let task = ExecuteTask {
            chooser: Self::resolve_chooser(&request, &self.chooser),
            request,
            candidates,
            limits: self.limits,
        };
        let channel = opened.channel;
        let handle = location
            .launch(LaunchRequest {
                helper_binary: self.helper_binary.clone(),
                title,
                bootstrap: opened.bootstrap,
            })
            .map_err(RequestExecutionError::ExecutionLocation)?;
        debug!(
            location_id = location_id.as_str(),
            "terminal helper started"
        );
        self.exchange(channel, handle, task).await
    }

    async fn exchange(
        &self,
        channel: SessionChannel,
        mut handle: ExecutionHandle,
        task: ExecuteTask,
    ) -> Result<ExecutionResult, RequestExecutionError> {
        let exchange = channel.exchange(task, self.interaction_timeout);
        pin!(exchange);
        select! {
            biased;
            result = &mut exchange => {
                let result = result.map_err(|error| {
                    if error.code() != "authentication_failed" {
                        error!(error_code = error.code(), "helper session failed");
                    }
                    RequestExecutionError::SessionChannel(error)
                })?;
                drop(handle);
                Ok(result)
            }
            status = handle.wait() => {
                status.map_err(RequestExecutionError::ExecutionLocation)?;
                match timeout(Duration::from_millis(250), &mut exchange).await {
                    Ok(result) => result.map_err(RequestExecutionError::SessionChannel),
                    Err(_) => {
                        warn!(error_code = "helper_exited_before_result", "terminal helper exited before returning a result");
                        Err(RequestExecutionError::HelperExited)
                    }
                }
            }
        }
    }

    fn display_title(title: &str) -> String {
        title
            .chars()
            .filter(|character| !character.is_control())
            .take(160)
            .collect()
    }

    fn resolve_chooser(request: &PortalRequest, defaults: &ChooserSettings) -> ChooserSettings {
        let requested = request
            .options
            .current_file
            .as_ref()
            .and_then(|path| path.as_path().parent())
            .or_else(|| {
                request
                    .options
                    .current_folder
                    .as_ref()
                    .map(LocalPath::as_path)
            })
            .filter(|path| path.is_dir());
        let default_directory = requested
            .map(PathBuf::from)
            .unwrap_or_else(|| defaults.default_directory.as_path().to_path_buf());
        ChooserSettings {
            default_directory: LocalPath::new(default_directory),
            interaction_timeout_ms: defaults.interaction_timeout_ms,
        }
    }
}

impl RequestPipeline for BackendRuntime {
    fn execute(&self, request: PortalRequest) -> RequestFuture<'_> {
        Box::pin(async move {
            let request_id = request.request_id.as_str().to_owned();
            let operation = RequestOperation::from_request(&request);
            let started = Instant::now();
            let result = self
                .execute_request(request)
                .await
                .map(|result| match result {
                    ExecutionResult::Selected(selected) => PipelineOutcome::SelectedHost(selected),
                    ExecutionResult::Cancelled => PipelineOutcome::Cancelled,
                    ExecutionResult::Failed(ExecutionErrorCode::InvalidTask) => {
                        PipelineOutcome::Failed(RequestError::InvalidOptions)
                    }
                    ExecutionResult::Failed(
                        ExecutionErrorCode::ManagerFailed | ExecutionErrorCode::Internal,
                    ) => PipelineOutcome::Failed(RequestError::InvalidSelection),
                });
            let elapsed_ms = started.elapsed().as_millis();
            let result_kind = match &result {
                Ok(PipelineOutcome::SelectedHost(_)) => "selected_host",
                Ok(PipelineOutcome::SelectedGranted(_)) => "selected_granted",
                Ok(PipelineOutcome::Cancelled) => "cancelled",
                Ok(PipelineOutcome::Failed(_)) => "failed",
                Err(_) => "error",
            };
            debug!(
                request_id,
                operation = operation.as_str(),
                elapsed_ms,
                result = result_kind,
                "request execution completed"
            );
            result
        })
    }
}
