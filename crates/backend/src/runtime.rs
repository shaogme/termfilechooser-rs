use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use termfilechooser_domain::{LocalPath, PortalRequest};
use termfilechooser_execution_location::{
    ExecutionHandle, ExecutionLocationRegistry, ExecutionPlacement, LaunchRequest,
};
use termfilechooser_routing_protocol::{
    RequestOperation, RequestRouter, RouteDecision, RouteQuery, RouteTable,
};
use termfilechooser_session_channel::{
    ChooserSettings, ExecuteTask, ExecutionResult, ExecutorCandidate, SessionChannel,
    SessionChannelFactory, TaskLimits,
};
use tokio::{pin, select, time::timeout};

use crate::service::{RequestExecutionError, RequestFuture, RequestPipeline};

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
            RouteDecision::Matched { candidates, .. } => candidates,
            RouteDecision::NoRoute { operation } => {
                return Err(RequestExecutionError::NoRoute(*operation));
            }
        };
        let candidates = executor_ids
            .iter()
            .map(|id| {
                self.executors.get(id.as_str()).cloned().ok_or_else(|| {
                    RequestExecutionError::ExecutorCatalogMismatch(id.as_str().to_owned())
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let opened = self
            .channels
            .open(request.request_id.clone())
            .map_err(RequestExecutionError::SessionChannel)?;
        let location_id = self
            .placement
            .resolve(&decision)
            .ok_or(RequestExecutionError::NoRoute(query.operation))?;
        let location = self.locations.get(location_id).ok_or_else(|| {
            RequestExecutionError::LocationNotFound(location_id.as_str().to_owned())
        })?;
        let title = Self::display_title(&format!("{}: {}", self.title_format, request.title));
        let task = ExecuteTask {
            chooser: Self::resolve_chooser(&request, &self.chooser),
            request,
            candidates,
            limits: self.limits.clone(),
        };
        let channel = opened.channel;
        let handle = location
            .launch(LaunchRequest {
                helper_binary: self.helper_binary.clone(),
                title,
                bootstrap: opened.bootstrap,
            })
            .map_err(RequestExecutionError::ExecutionLocation)?;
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
                let result = result.map_err(RequestExecutionError::SessionChannel)?;
                drop(handle);
                Ok(result)
            }
            status = handle.wait() => {
                status.map_err(RequestExecutionError::ExecutionLocation)?;
                match timeout(Duration::from_millis(250), &mut exchange).await {
                    Ok(result) => result.map_err(RequestExecutionError::SessionChannel),
                    Err(_) => Err(RequestExecutionError::HelperExited),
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
        Box::pin(async move { self.execute_request(request).await })
    }
}
