use std::{
    env,
    ffi::OsString,
    fs::{self, DirBuilder},
    io::Result as IoResult,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    sync::Arc,
};

use termfilechooser_domain::{LocalPath, PortalRequest, RequestValidator, SelectionLimits};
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

use crate::{
    chooser::{ChooserApi, ChooserDriver, ChooserError, ChooserOutcome},
    prompt::{Prompt, PromptError, TerminalChooserInteraction},
};

struct UiArguments {
    bootstrap_path: PathBuf,
}

struct ResultWorkspace {
    directory: PathBuf,
}

struct HostManagerDriver {
    candidates: Vec<ExecutorCandidate>,
    default_directory: PathBuf,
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
        let chooser = ChooserApi::new(
            Arc::new(HostManagerDriver {
                candidates: task.candidates,
                default_directory: task.chooser.default_directory.into_path_buf(),
            }),
            Arc::new(TerminalChooserInteraction),
            task.limits,
        );
        match chooser.choose(&task.request) {
            Ok(ChooserOutcome::Selected(selection)) => ExecutionResult::Selected(selection),
            Ok(ChooserOutcome::Cancelled) | Err(ChooserError::Cancelled) => {
                ExecutionResult::Cancelled
            }
            Err(ChooserError::InteractionFailed | ChooserError::InvalidSelection) => {
                ExecutionResult::Failed(ExecutionErrorCode::InvalidTask)
            }
            Err(ChooserError::DriverFailed) => {
                ExecutionResult::Failed(ExecutionErrorCode::ManagerFailed)
            }
        }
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

    fn safe_display(text: &str) -> String {
        text.chars()
            .filter(|character| !character.is_control())
            .take(256)
            .collect()
    }
}

impl ChooserDriver for HostManagerDriver {
    fn choose_paths(
        &self,
        request: &PortalRequest,
        limits: SelectionLimits,
    ) -> Result<Option<Vec<LocalPath>>, ChooserError> {
        let workspace = ResultWorkspace::create(request.request_id.as_str())
            .map_err(|_| ChooserError::DriverFailed)?;
        let manager_request = ManagerRequest {
            start_directory: self.default_directory.clone(),
            result_path: workspace.directory.join("manager-result"),
            operation: UiRunner::manager_operation(request),
        };
        let selected_index = match UiRunner::select_candidate(&self.candidates) {
            ManagerCandidateSelection::Unsupported => return Err(ChooserError::InvalidSelection),
            ManagerCandidateSelection::Cancelled => return Err(ChooserError::Cancelled),
            ManagerCandidateSelection::Invalid => return Err(ChooserError::InteractionFailed),
            ManagerCandidateSelection::Selected(index) => index,
        };
        let candidate = self
            .candidates
            .get(selected_index)
            .ok_or(ChooserError::InvalidSelection)?;
        debug!(executor_id = %candidate.id, "manager selected");
        let manager =
            ManagerDispatcher::new(candidate, limits.max_uri_count(), limits.max_path_bytes())
                .map_err(|error| {
                    error!(
                        executor_id = %candidate.id,
                        error_code = error.code(),
                        "manager configuration was rejected"
                    );
                    ChooserError::DriverFailed
                })?;
        match manager
            .run(&manager_request)
            .map_err(|_| ChooserError::DriverFailed)?
        {
            ManagerOutcome::Selected(paths) => Ok(Some(paths)),
            ManagerOutcome::Cancelled => Err(ChooserError::Cancelled),
        }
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
        sync::Arc,
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::{ManagerCandidateSelection, UiRunner};
    use crate::{
        ChooserApi, ChooserDriver, ChooserError, ChooserInteraction, ChooserOutcome,
        ManagedAppSession,
    };
    use termfilechooser_domain::{
        Choice, ChoiceOption, ChoiceSelection, FileFilter, FilterKind, FilterRule,
        GrantVerificationError, GrantVerifier, LocalPath, PortalRequest, RequestId, RequestMode,
        RequestOptions, SelectedFiles, SelectionLimits,
    };
    use termfilechooser_routing_protocol::RequestOperation;
    use termfilechooser_session_channel::{
        ChooserSettings, ExecuteTask, ExecutionResult, ExecutorCandidate, TaskLimits,
    };

    struct IdentityGrantVerifier;

    impl GrantVerifier for IdentityGrantVerifier {
        fn verify_and_map(
            &self,
            _request: &PortalRequest,
            candidates: &[LocalPath],
        ) -> Result<Vec<LocalPath>, GrantVerificationError> {
            Ok(candidates.to_vec())
        }
    }

    struct FixedChooserDriver {
        paths: Vec<LocalPath>,
    }

    struct FixedChooserInteraction {
        save_name: String,
    }

    impl ChooserDriver for FixedChooserDriver {
        fn choose_paths(
            &self,
            _request: &PortalRequest,
            _limits: SelectionLimits,
        ) -> Result<Option<Vec<LocalPath>>, ChooserError> {
            Ok(Some(self.paths.clone()))
        }
    }

    impl ChooserInteraction for FixedChooserInteraction {
        fn select_filter(&self, request: &PortalRequest) -> Result<Option<String>, ChooserError> {
            Ok(request.options.current_filter.clone())
        }

        fn select_choices(
            &self,
            request: &PortalRequest,
        ) -> Result<Vec<ChoiceSelection>, ChooserError> {
            Ok(request
                .options
                .choices
                .iter()
                .filter_map(|choice| {
                    choice
                        .initial_selection
                        .as_ref()
                        .map(|value| ChoiceSelection {
                            id: choice.id.clone(),
                            value: value.clone(),
                        })
                })
                .collect())
        }

        fn save_name(
            &self,
            _request: &PortalRequest,
            _directory: &LocalPath,
        ) -> Result<Option<String>, ChooserError> {
            Ok(Some(self.save_name.clone()))
        }

        fn confirm_overwrite(&self, _target: &LocalPath) -> Result<bool, ChooserError> {
            Ok(true)
        }
    }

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
    fn public_chooser_api_validates_save_names_and_leaves_new_targets_uncreated() {
        let directory = temporary_directory();
        let mut request = open_request();
        request.mode = RequestMode::SaveFile;
        let chooser = ChooserApi::new(
            Arc::new(FixedChooserDriver {
                paths: vec![LocalPath::new(&directory)],
            }),
            Arc::new(FixedChooserInteraction {
                save_name: "good name #$.txt".to_owned(),
            }),
            TaskLimits::new(4, 4096),
        );
        let ChooserOutcome::Selected(selection) = chooser
            .choose(&request)
            .expect("valid save selection should pass")
        else {
            panic!("save selection should not be cancelled");
        };
        let target = directory.join("good name #$.txt");
        assert_eq!(selection.paths, vec![LocalPath::new(&target)]);
        assert!(!target.exists());
        fs::remove_dir_all(directory).expect("temporary directory should be removed");

        let invalid = ChooserApi::new(
            Arc::new(FixedChooserDriver {
                paths: vec![LocalPath::new("/tmp")],
            }),
            Arc::new(FixedChooserInteraction {
                save_name: "../escape".to_owned(),
            }),
            TaskLimits::default(),
        );
        assert_eq!(
            invalid.choose(&request),
            Err(ChooserError::InvalidSelection)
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
    fn public_chooser_api_preserves_filter_choices_writable_and_caller_paths() {
        let mut request = open_request();
        request.options.writable = true;
        request.options.filters.push(FileFilter {
            id: "text".to_owned(),
            name: "Text files".to_owned(),
            rules: vec![FilterRule {
                kind: FilterKind::Glob,
                value: "*.txt".to_owned(),
            }],
        });
        request.options.current_filter = Some("text".to_owned());
        request.options.choices.push(Choice {
            id: "encoding".to_owned(),
            label: "Encoding".to_owned(),
            options: vec![ChoiceOption {
                id: "utf8".to_owned(),
                label: "UTF-8".to_owned(),
            }],
            initial_selection: Some("utf8".to_owned()),
        });
        let chooser = ChooserApi::new(
            Arc::new(FixedChooserDriver {
                paths: vec![LocalPath::new("/app-sandbox/invisible-to-host.txt")],
            }),
            Arc::new(FixedChooserInteraction {
                save_name: "unused".to_owned(),
            }),
            TaskLimits::default(),
        );
        let ChooserOutcome::Selected(selection) = chooser
            .choose(&request)
            .expect("app-visible path should pass path-independent validation")
        else {
            panic!("chooser should return a selection");
        };
        assert_eq!(selection.selected_filter.as_deref(), Some("text"));
        assert_eq!(selection.choices[0].value, "utf8");
        assert_eq!(selection.writable, Some(true));
    }

    #[test]
    fn managed_app_session_checks_mapped_types_in_the_application_namespace() {
        let directory = temporary_directory();
        let file = directory.join("visible.txt");
        fs::write(&file, b"visible").expect("app-visible file should be created");
        let chooser = ChooserApi::new(
            Arc::new(FixedChooserDriver { paths: Vec::new() }),
            Arc::new(FixedChooserInteraction {
                save_name: String::new(),
            }),
            SelectionLimits::default(),
        );
        let session = ManagedAppSession::new(
            chooser,
            Arc::new(IdentityGrantVerifier),
            SelectionLimits::default(),
        );
        let request = open_request();
        let selected = SelectedFiles {
            paths: vec![LocalPath::new(&file)],
            selected_filter: None,
            choices: Vec::new(),
            writable: Some(false),
        };
        assert!(session.validate_grant(&request, selected.clone()).is_ok());

        let mut directory_request = request;
        directory_request.options.directory = true;
        assert_eq!(
            session.validate_grant(&directory_request, selected),
            Err(GrantVerificationError::InvalidSelection)
        );
        fs::remove_dir_all(directory).expect("temporary directory should be removed");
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
            limits: TaskLimits::new(1, 4096),
        });
        assert!(matches!(result, ExecutionResult::Selected(_)));
        fs::remove_dir_all(directory).expect("temporary directory should be removed");
    }
}
