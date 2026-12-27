use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, DirBuilder},
    io::{ErrorKind, Result as IoResult},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

use termfilechooser_domain::{
    ChoiceSelection, LocalPath, PortalRequest, RequestMode, RequestValidator, ResultValidator,
    SelectedFiles,
};
use termfilechooser_logging::LoggingHandle;
use termfilechooser_manager::{
    ManagerDispatcher, ManagerOperation, ManagerOutcome, ManagerRequest,
};
use termfilechooser_routing_protocol::RequestOperation;
use termfilechooser_session_channel::{
    ExecuteTask, ExecutionErrorCode, ExecutionResult, ExecutorCandidate, SessionClient,
};
use tokio::runtime::Builder;
use tracing::{Instrument, debug, error, info_span, trace, warn};

use crate::prompt::{Prompt, PromptError};

struct UiArguments {
    bootstrap_path: PathBuf,
}

struct PromptSelections {
    selected_filter: Option<String>,
    choices: Vec<ChoiceSelection>,
}

struct ResultWorkspace {
    directory: PathBuf,
}

pub(super) enum ManagerCandidateSelection {
    Unsupported,
    Cancelled,
    Selected(usize),
    Invalid,
}

pub(super) struct UiRunner;

impl UiRunner {
    pub(super) fn run(logger: LoggingHandle) -> Result<(), String> {
        let arguments = Self::parse_arguments(env::args_os().skip(1)).map_err(|_| {
            error!(
                error_code = "invalid_arguments",
                "terminal helper arguments are invalid"
            );
            "invalid_arguments".to_owned()
        })?;
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| {
                error!(
                    error_code = "runtime_initialization_failed",
                    "terminal helper runtime could not start"
                );
                "runtime_initialization_failed".to_owned()
            })?;
        runtime.block_on(Self::run_session(arguments, logger))
    }

    fn parse_arguments(
        mut arguments: impl Iterator<Item = OsString>,
    ) -> Result<UiArguments, String> {
        let mut bootstrap_path = None;
        while let Some(argument) = arguments.next() {
            if argument == "--session-bootstrap" {
                if bootstrap_path.is_some() {
                    return Err("--session-bootstrap may only be supplied once".to_owned());
                }
                bootstrap_path =
                    Some(PathBuf::from(arguments.next().ok_or_else(|| {
                        "--session-bootstrap expects a file path".to_owned()
                    })?));
            } else {
                return Err("unexpected command-line argument".to_owned());
            }
        }
        Ok(UiArguments {
            bootstrap_path: bootstrap_path
                .ok_or_else(|| "--session-bootstrap is required".to_owned())?,
        })
    }

    async fn run_session(arguments: UiArguments, logger: LoggingHandle) -> Result<(), String> {
        let mut channel = SessionClient::connect(&arguments.bootstrap_path)
            .await
            .map_err(|error| {
                error!(
                    error_code = error.code(),
                    "terminal helper session attach failed"
                );
                "session_attach_failed".to_owned()
            })?;
        logger.set_level(channel.log_level()).map_err(|_| {
            error!(
                error_code = "invalid_log_level",
                "terminal helper log level was rejected"
            );
            "invalid_log_level".to_owned()
        })?;
        debug!(request_id = %channel.request_id().as_str(), "terminal helper attached");
        let task = channel.receive_task().await.map_err(|error| {
            error!(
                error_code = error.code(),
                "terminal helper could not receive the request"
            );
            "request_receive_failed".to_owned()
        })?;
        let operation = RequestOperation::from_request(&task.request);
        let span = info_span!(
            "portal_request",
            request_id = %task.request.request_id.as_str(),
            operation = operation.as_str()
        );
        async {
            let result = match RequestValidator::validate(&task.request) {
                Ok(()) => Self::execute_task(task),
                Err(_) => {
                    warn!(
                        error_code = "request_validation_failed",
                        "helper request rejected"
                    );
                    ExecutionResult::Failed(ExecutionErrorCode::InvalidTask)
                }
            };
            let result_kind = match &result {
                ExecutionResult::Selected(_) => "selected",
                ExecutionResult::Cancelled => "cancelled",
                ExecutionResult::Failed(_) => "failed",
            };
            debug!(result = result_kind, "terminal helper request completed");
            channel.send_result(result).await.map_err(|error| {
                error!(
                    error_code = error.code(),
                    "terminal helper could not send the result"
                );
                "result_send_failed".to_owned()
            })?;
            trace!("terminal helper result sent");
            Ok(())
        }
        .instrument(span)
        .await
    }

    fn execute_task(task: ExecuteTask) -> ExecutionResult {
        println!("{}", Self::safe_display(&task.request.title));
        println!("Application: {}", Self::safe_display(&task.request.app_id));
        if task.candidates.is_empty() {
            return ExecutionResult::Failed(ExecutionErrorCode::InvalidTask);
        }
        let workspace = match ResultWorkspace::create(task.request.request_id.as_str()) {
            Ok(workspace) => workspace,
            Err(_) => return ExecutionResult::Failed(ExecutionErrorCode::Internal),
        };
        let manager_request = ManagerRequest {
            start_directory: task.chooser.default_directory.as_path().to_path_buf(),
            result_path: workspace.directory.join("manager-result"),
            operation: Self::manager_operation(&task.request),
        };
        let selected_index = match Self::select_candidate(&task.candidates) {
            ManagerCandidateSelection::Unsupported => {
                return ExecutionResult::Failed(ExecutionErrorCode::InvalidTask);
            }
            ManagerCandidateSelection::Cancelled => return ExecutionResult::Cancelled,
            ManagerCandidateSelection::Invalid => {
                return ExecutionResult::Failed(ExecutionErrorCode::InvalidTask);
            }
            ManagerCandidateSelection::Selected(index) => index,
        };
        let candidate = &task.candidates[selected_index];
        debug!(executor_id = %candidate.id, "manager selected");
        let manager = match ManagerDispatcher::new(
            candidate,
            task.limits.max_uri_count,
            task.limits.max_path_bytes,
        ) {
            Ok(manager) => manager,
            Err(error) => {
                error!(
                    executor_id = %candidate.id,
                    error_code = error.code(),
                    "manager configuration was rejected"
                );
                return ExecutionResult::Failed(ExecutionErrorCode::ManagerFailed);
            }
        };
        let outcome = match manager.run(&manager_request) {
            Ok(outcome) => outcome,
            Err(_) => return ExecutionResult::Failed(ExecutionErrorCode::ManagerFailed),
        };
        if outcome == ManagerOutcome::Cancelled {
            return ExecutionResult::Cancelled;
        }
        let selections = match Self::prompt_selections(&task.request) {
            Ok(selections) => selections,
            Err(PromptError::InputClosed) => {
                debug!("terminal prompt cancelled");
                return ExecutionResult::Cancelled;
            }
            Err(_) => {
                warn!(error_code = "prompt_failed", "terminal prompt failed");
                return ExecutionResult::Failed(ExecutionErrorCode::InvalidTask);
            }
        };
        let paths = match Self::selected_paths(&task.request, outcome) {
            Ok(Some(paths)) => paths,
            Ok(None) => return ExecutionResult::Cancelled,
            Err(code) => return ExecutionResult::Failed(code),
        };
        let selected = SelectedFiles {
            paths,
            selected_filter: selections.selected_filter,
            choices: selections.choices,
            writable: match task.request.mode {
                RequestMode::OpenFile => Some(task.request.options.writable),
                RequestMode::SaveFile => None,
            },
        };
        if ResultValidator::validate(&task.request, selected.clone()).is_err() {
            return ExecutionResult::Failed(ExecutionErrorCode::ManagerFailed);
        }
        ExecutionResult::Selected(selected)
    }

    fn manager_operation(request: &PortalRequest) -> ManagerOperation {
        match RequestOperation::from_request(request) {
            RequestOperation::OpenFile => ManagerOperation::OpenFile,
            RequestOperation::OpenMultipleFiles => ManagerOperation::OpenMultipleFiles,
            RequestOperation::OpenDirectory => ManagerOperation::OpenDirectory,
            RequestOperation::OpenMultipleDirectories => ManagerOperation::OpenMultipleDirectories,
            RequestOperation::SaveDirectory => ManagerOperation::SaveDirectory,
        }
    }

    fn select_candidate(candidates: &[ExecutorCandidate]) -> ManagerCandidateSelection {
        let selection = if candidates.len() > 1 {
            let labels = candidates
                .iter()
                .map(|candidate| (candidate.display_name.as_str(), candidate.id.as_str()))
                .collect::<Vec<_>>();
            match Prompt::choose_manager(&labels) {
                Ok(selection) => selection,
                Err(PromptError::InputClosed) => {
                    debug!("manager selection cancelled");
                    return ManagerCandidateSelection::Cancelled;
                }
                Err(_) => {
                    warn!(
                        error_code = "manager_selection_invalid",
                        "manager selection failed"
                    );
                    return ManagerCandidateSelection::Invalid;
                }
            }
        } else {
            None
        };
        Self::manager_candidate_selection(candidates.len(), selection)
    }

    fn manager_candidate_selection(
        candidate_count: usize,
        prompt_selection: Option<usize>,
    ) -> ManagerCandidateSelection {
        match candidate_count {
            0 => ManagerCandidateSelection::Unsupported,
            1 => ManagerCandidateSelection::Selected(0),
            count => match prompt_selection {
                None => ManagerCandidateSelection::Cancelled,
                Some(index) if index < count => ManagerCandidateSelection::Selected(index),
                Some(_) => ManagerCandidateSelection::Invalid,
            },
        }
    }

    fn prompt_selections(request: &PortalRequest) -> Result<PromptSelections, PromptError> {
        Ok(PromptSelections {
            selected_filter: Prompt::choose_filter(request)?,
            choices: Prompt::choose_choices(request)?,
        })
    }

    fn selected_paths(
        request: &PortalRequest,
        outcome: ManagerOutcome,
    ) -> Result<Option<Vec<LocalPath>>, ExecutionErrorCode> {
        let ManagerOutcome::Selected(mut paths) = outcome else {
            return Ok(None);
        };
        if request.mode == RequestMode::OpenFile {
            return Ok(Some(paths));
        }
        if paths.len() != 1 || !paths[0].as_path().is_dir() {
            return Err(ExecutionErrorCode::ManagerFailed);
        }
        let directory = paths.remove(0).into_path_buf();
        let default_name = request.options.current_name.as_deref().or_else(|| {
            request
                .options
                .current_file
                .as_ref()?
                .as_path()
                .file_name()?
                .to_str()
        });
        let name = match Prompt::save_name(default_name) {
            Ok(name) => name,
            Err(PromptError::InputClosed) => {
                debug!("save name prompt cancelled");
                return Ok(None);
            }
            Err(_) => {
                warn!(
                    error_code = "save_name_prompt_failed",
                    "save name prompt failed"
                );
                return Err(ExecutionErrorCode::InvalidTask);
            }
        };
        let target = Self::save_target(&directory, &name)?;
        match fs::symlink_metadata(&target) {
            Ok(metadata) if !metadata.file_type().is_file() => {
                return Err(ExecutionErrorCode::ManagerFailed);
            }
            Ok(_) => {
                let display = target.to_string_lossy();
                match Prompt::confirm_overwrite(&display) {
                    Ok(true) => {}
                    Ok(false) | Err(PromptError::InputClosed) => {
                        debug!("overwrite confirmation cancelled");
                        return Ok(None);
                    }
                    Err(_) => {
                        warn!(
                            error_code = "overwrite_prompt_failed",
                            "overwrite confirmation failed"
                        );
                        return Err(ExecutionErrorCode::InvalidTask);
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(ExecutionErrorCode::ManagerFailed),
        }
        Ok(Some(vec![LocalPath::new(target)]))
    }

    fn save_target(directory: &Path, name: &str) -> Result<PathBuf, ExecutionErrorCode> {
        let name_path = Path::new(name);
        let Some(file_name) = name_path.file_name() else {
            return Err(ExecutionErrorCode::InvalidTask);
        };
        if name.is_empty()
            || name == "."
            || name == ".."
            || name_path.is_absolute()
            || file_name != OsStr::new(name)
        {
            return Err(ExecutionErrorCode::InvalidTask);
        }
        Ok(directory.join(OsString::from(name)))
    }

    fn safe_display(text: &str) -> String {
        text.chars()
            .filter(|character| !character.is_control())
            .take(256)
            .collect()
    }
}

impl ResultWorkspace {
    fn create(request_id: &str) -> IoResult<Self> {
        let directory = env::temp_dir().join(format!("termfilechooser-ui-{request_id}"));
        let mut builder = DirBuilder::new();
        builder.mode(0o700);
        builder.create(&directory)?;
        Ok(Self { directory })
    }
}

impl Drop for ResultWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env::temp_dir,
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::{ManagerCandidateSelection, UiRunner};
    use termfilechooser_domain::{
        LocalPath, PortalRequest, RequestId, RequestMode, RequestOptions,
    };
    use termfilechooser_routing_protocol::RequestOperation;
    use termfilechooser_session_channel::{
        ChooserSettings, ExecuteTask, ExecutionErrorCode, ExecutionResult, ExecutorCandidate,
        TaskLimits,
    };

    fn temporary_directory() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        let path = temp_dir().join(format!("termfilechooser-ui-task-{stamp}"));
        fs::create_dir(&path).expect("temporary directory should be created");
        path
    }

    fn open_request() -> PortalRequest {
        PortalRequest {
            request_id: RequestId::from_bytes([19; 16]),
            app_id: "test.desktop".to_owned(),
            parent_window: String::new(),
            title: "Select a file".to_owned(),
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
        }
    }

    fn candidate(id: &str, path: &Path) -> ExecutorCandidate {
        ExecutorCandidate {
            id: id.to_owned(),
            display_name: id.to_owned(),
            command: vec![
                path.to_string_lossy().into_owned(),
                "{result_file}".to_owned(),
            ],
        }
    }

    #[test]
    fn manager_operation_uses_the_exact_normalized_request_operation() {
        let mut request = open_request();
        assert_eq!(UiRunner::manager_operation(&request).as_str(), "open-file");
        request.options.directory = true;
        request.options.multiple = true;
        assert_eq!(
            UiRunner::manager_operation(&request).as_str(),
            RequestOperation::OpenMultipleDirectories.as_str()
        );
    }

    #[test]
    fn save_target_rejects_parent_traversal_and_absolute_names() {
        assert_eq!(
            UiRunner::save_target(Path::new("/tmp"), "../escape"),
            Err(ExecutionErrorCode::InvalidTask)
        );
        assert_eq!(
            UiRunner::save_target(Path::new("/tmp"), "/tmp/escape"),
            Err(ExecutionErrorCode::InvalidTask)
        );
        assert_eq!(
            UiRunner::save_target(Path::new("/tmp"), "good name #$.txt")
                .expect("regular file name should be accepted"),
            Path::new("/tmp/good name #$.txt")
        );
    }

    #[test]
    fn candidate_selection_runs_one_candidate_directly_and_cancels_multiple_candidates() {
        assert!(matches!(
            UiRunner::manager_candidate_selection(1, None),
            ManagerCandidateSelection::Selected(0)
        ));
        assert!(matches!(
            UiRunner::manager_candidate_selection(2, None),
            ManagerCandidateSelection::Cancelled
        ));
        assert!(matches!(
            UiRunner::manager_candidate_selection(0, None),
            ManagerCandidateSelection::Unsupported
        ));
        assert!(matches!(
            UiRunner::manager_candidate_selection(2, Some(2)),
            ManagerCandidateSelection::Invalid
        ));
    }

    #[test]
    fn helper_uses_the_executor_candidates_and_task_limits_without_loading_config() {
        let directory = temporary_directory();
        let executable_path = directory.join("manager");
        let selected_path = directory.join("selected.txt");
        fs::write(&selected_path, b"selected").expect("selected file should exist");
        fs::write(
            &executable_path,
            format!("#!/bin/sh\nprintf '%s\\0' {:?} > \"$1\"\n", selected_path),
        )
        .expect("manager script should be written");
        fs::set_permissions(&executable_path, fs::Permissions::from_mode(0o700))
            .expect("manager script should be executable");
        let request = open_request();
        let result = UiRunner::execute_task(ExecuteTask {
            request,
            candidates: vec![candidate("files", &executable_path)],
            chooser: ChooserSettings {
                default_directory: LocalPath::new(&directory),
                interaction_timeout_ms: 0,
            },
            limits: TaskLimits {
                max_uri_count: 1,
                max_path_bytes: 4096,
            },
        });
        assert!(matches!(result, ExecutionResult::Selected(_)));
        fs::remove_dir_all(directory).expect("temporary directory should be removed");
    }
}
