use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use termfilechooser_config::Config;
use termfilechooser_domain::{
    ChoiceSelection, LocalPath, PortalRequest, RequestId, RequestMode, RequestValidator,
    ResultValidator, SelectedFiles,
};
use termfilechooser_manager::{
    ManagerDispatcher, ManagerError, ManagerOperation, ManagerOutcome, ManagerRequest,
};
use termfilechooser_ui_protocol::{
    CURRENT_PROTOCOL_VERSION, FrameCodec, HelloMessage, Message, RequestMessage, ResultMessage,
    UiErrorCode, UiResult,
};
use tokio::{net::UnixStream, runtime::Builder};

use crate::prompt::{Prompt, PromptError};

struct UiArguments {
    request_id: RequestId,
}

struct PromptSelections {
    selected_filter: Option<String>,
    choices: Vec<ChoiceSelection>,
}

struct HelloContext<'a> {
    arguments: &'a UiArguments,
    nonce: Vec<u8>,
    session_directory: &'a Path,
    config: Config,
}

struct AvailableManager {
    id: String,
    display_name: String,
    dispatcher: ManagerDispatcher,
}

pub(super) enum ManagerCandidateSelection {
    Unsupported,
    Cancelled,
    Selected(usize),
    Invalid,
}

pub(super) struct UiRunner;

impl UiRunner {
    pub(super) fn run() -> Result<(), String> {
        let arguments = Self::parse_arguments(env::args_os().skip(1))?;
        let config = Config::load().map_err(|error| error.to_string())?;
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        runtime.block_on(Self::run_session(arguments, config))
    }

    fn parse_arguments(
        mut arguments: impl Iterator<Item = OsString>,
    ) -> Result<UiArguments, String> {
        let mut request_id = None;
        while let Some(argument) = arguments.next() {
            if argument == "--session" {
                let value = arguments
                    .next()
                    .ok_or_else(|| "--session expects an ID".to_owned())?;
                let value = value
                    .into_string()
                    .map_err(|_| "session ID must be ASCII hexadecimal".to_owned())?;
                request_id = RequestId::from_hex(&value);
                if request_id.is_none() {
                    return Err("session ID must be 32 hexadecimal characters".to_owned());
                }
            } else if argument == "--title" {
                arguments
                    .next()
                    .ok_or_else(|| "--title expects text".to_owned())?;
            } else {
                return Err("unexpected command-line argument".to_owned());
            }
        }
        Ok(UiArguments {
            request_id: request_id.ok_or_else(|| "--session is required".to_owned())?,
        })
    }

    async fn run_session(arguments: UiArguments, config: Config) -> Result<(), String> {
        let runtime_directory = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .ok_or_else(|| "XDG_RUNTIME_DIR is unavailable".to_owned())?;
        let session_directory = runtime_directory
            .join(config.runtime_subdir())
            .join(arguments.request_id.as_str());
        let nonce = Self::read_nonce(&session_directory)?;
        let stream = UnixStream::connect(session_directory.join("helper.sock"))
            .await
            .map_err(|_| "the daemon IPC socket could not be reached".to_owned())?;
        let codec = FrameCodec::new(config.max_ipc_frame_bytes())
            .map_err(|_| "configured IPC frame limit is invalid".to_owned())?;
        Self::send_hello(
            &codec,
            stream,
            HelloContext {
                arguments: &arguments,
                nonce,
                session_directory: &session_directory,
                config,
            },
        )
        .await
    }

    fn read_nonce(session_directory: &Path) -> Result<Vec<u8>, String> {
        let nonce = fs::read(session_directory.join("nonce"))
            .map_err(|_| "the daemon IPC handshake token could not be read".to_owned())?;
        if nonce.len() != 32 {
            return Err("the daemon IPC handshake token has an invalid size".to_owned());
        }
        Ok(nonce)
    }

    async fn send_hello(
        codec: &FrameCodec,
        mut stream: UnixStream,
        context: HelloContext<'_>,
    ) -> Result<(), String> {
        let hello = Message::Hello(HelloMessage {
            version: CURRENT_PROTOCOL_VERSION,
            request_id: context.arguments.request_id.clone(),
            nonce: context.nonce,
        });
        codec
            .write_message(&mut stream, &hello)
            .await
            .map_err(|_| "the daemon IPC handshake could not be sent".to_owned())?;
        let message = codec
            .read_message(&mut stream)
            .await
            .map_err(|_| "the request could not be received from the daemon".to_owned())?
            .ok_or_else(|| "the daemon closed the IPC session".to_owned())?;
        let request = Self::decode_request(message, &context.arguments.request_id)?;
        let result = Self::execute_request(&request, &context.config, context.session_directory);
        let response = Message::Result(ResultMessage {
            request_id: context.arguments.request_id.clone(),
            result,
        });
        codec
            .write_message(&mut stream, &response)
            .await
            .map_err(|_| "the request result could not be sent to the daemon".to_owned())
    }

    fn decode_request(message: Message, request_id: &RequestId) -> Result<PortalRequest, String> {
        let Message::Request(RequestMessage {
            request_id: message_id,
            request,
        }) = message
        else {
            return Err("the daemon sent an unexpected IPC message".to_owned());
        };
        if message_id != *request_id || request.request_id != *request_id {
            return Err("the IPC request ID does not match this terminal session".to_owned());
        }
        RequestValidator::validate(&request)
            .map_err(|_| "the portal request failed domain validation".to_owned())?;
        Ok(request)
    }

    fn execute_request(
        request: &PortalRequest,
        config: &Config,
        session_directory: &Path,
    ) -> UiResult {
        println!("{}", Self::safe_display(&request.title));
        println!("Application: {}", Self::safe_display(&request.app_id));
        let start_directory = Self::start_directory(request, config);
        let manager_request = ManagerRequest {
            start_directory,
            result_path: session_directory.join("manager-result"),
            operation: Self::manager_operation(request),
        };
        let managers = match Self::compatible_managers(config, &manager_request) {
            Ok(managers) => managers,
            Err(error) => return Self::manager_failure(None, error),
        };
        let prompt_selection = if managers.len() > 1 {
            let labels = managers
                .iter()
                .map(|manager| (manager.display_name.as_str(), manager.id.as_str()))
                .collect::<Vec<_>>();
            match Prompt::choose_manager(&labels) {
                Ok(selection) => selection,
                Err(PromptError::InputClosed) => return UiResult::Cancelled,
                Err(_) => return UiResult::Failed(UiErrorCode::InvalidRequest),
            }
        } else {
            None
        };
        let manager_index =
            match Self::manager_candidate_selection(managers.len(), prompt_selection) {
                ManagerCandidateSelection::Unsupported => {
                    return UiResult::Failed(UiErrorCode::UnsupportedCapability);
                }
                ManagerCandidateSelection::Cancelled => return UiResult::Cancelled,
                ManagerCandidateSelection::Invalid => {
                    return UiResult::Failed(UiErrorCode::InvalidRequest);
                }
                ManagerCandidateSelection::Selected(index) => index,
            };
        let manager = &managers[manager_index];
        let outcome = match Self::run_manager(manager, &manager_request) {
            Ok(outcome) => outcome,
            Err(error) => return Self::manager_failure(Some(&manager.id), error),
        };
        if outcome == ManagerOutcome::Cancelled {
            return UiResult::Cancelled;
        }
        let selections = match Self::prompt_selections(request) {
            Ok(selections) => selections,
            Err(PromptError::InputClosed) => return UiResult::Cancelled,
            Err(_) => return UiResult::Failed(UiErrorCode::InvalidRequest),
        };
        let paths = match Self::selected_paths(request, outcome) {
            Ok(Some(paths)) => paths,
            Ok(None) => return UiResult::Cancelled,
            Err(code) => return UiResult::Failed(code),
        };
        let selected = SelectedFiles {
            paths,
            selected_filter: selections.selected_filter,
            choices: selections.choices,
            writable: match request.mode {
                RequestMode::OpenFile => Some(request.options.writable),
                RequestMode::SaveFile => None,
            },
        };
        if ResultValidator::validate(request, selected.clone()).is_err() {
            return UiResult::Failed(UiErrorCode::ManagerFailed);
        }
        UiResult::Selected(selected)
    }

    fn manager_operation(request: &PortalRequest) -> ManagerOperation {
        match request.mode {
            RequestMode::SaveFile => ManagerOperation::SaveDirectory,
            RequestMode::OpenFile => match (request.options.directory, request.options.multiple) {
                (false, false) => ManagerOperation::OpenFile,
                (false, true) => ManagerOperation::OpenMultipleFiles,
                (true, false) => ManagerOperation::OpenDirectory,
                (true, true) => ManagerOperation::OpenMultipleDirectories,
            },
        }
    }

    fn compatible_managers(
        config: &Config,
        request: &ManagerRequest,
    ) -> Result<Vec<AvailableManager>, ManagerError> {
        let mut compatible = Vec::new();
        for manager in config.managers() {
            let dispatcher = ManagerDispatcher::new(manager, config)?;
            match dispatcher.validate_request(request) {
                Ok(()) => compatible.push(AvailableManager {
                    id: manager.id().to_owned(),
                    display_name: manager.display_name().to_owned(),
                    dispatcher,
                }),
                Err(ManagerError::UnsupportedCapability(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(compatible)
    }

    fn run_manager(
        manager: &AvailableManager,
        request: &ManagerRequest,
    ) -> Result<ManagerOutcome, ManagerError> {
        manager.dispatcher.run(request)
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
    ) -> Result<Option<Vec<LocalPath>>, UiErrorCode> {
        let ManagerOutcome::Selected(mut paths) = outcome else {
            return Ok(None);
        };
        if request.mode == RequestMode::OpenFile {
            return Ok(Some(paths));
        }
        if paths.len() != 1 || !paths[0].as_path().is_dir() {
            return Err(UiErrorCode::ManagerFailed);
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
            Err(PromptError::InputClosed) => return Ok(None),
            Err(_) => return Err(UiErrorCode::InvalidRequest),
        };
        let target = Self::save_target(&directory, &name)?;
        match fs::symlink_metadata(&target) {
            Ok(metadata) if !metadata.file_type().is_file() => {
                return Err(UiErrorCode::ManagerFailed);
            }
            Ok(_) => {
                let display = target.to_string_lossy();
                match Prompt::confirm_overwrite(&display) {
                    Ok(true) => {}
                    Ok(false) | Err(PromptError::InputClosed) => return Ok(None),
                    Err(_) => return Err(UiErrorCode::InvalidRequest),
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(UiErrorCode::ManagerFailed),
        }
        Ok(Some(vec![LocalPath::new(target)]))
    }

    fn save_target(directory: &Path, name: &str) -> Result<PathBuf, UiErrorCode> {
        let name_path = Path::new(name);
        let Some(file_name) = name_path.file_name() else {
            return Err(UiErrorCode::InvalidRequest);
        };
        if name.is_empty()
            || name == "."
            || name == ".."
            || name_path.is_absolute()
            || file_name != OsStr::new(name)
        {
            return Err(UiErrorCode::InvalidRequest);
        }
        Ok(directory.join(OsString::from(name)))
    }

    fn start_directory(request: &PortalRequest, config: &Config) -> PathBuf {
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
            });
        if let Some(path) = requested.filter(|path| path.is_dir()) {
            return path.to_path_buf();
        }
        if config.initial_directory() == "home"
            && let Some(home) = env::var_os("HOME").map(PathBuf::from)
            && home.is_dir()
        {
            return home;
        }
        env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
    }

    fn manager_failure(manager_id: Option<&str>, error: ManagerError) -> UiResult {
        if matches!(error, ManagerError::UnsupportedCapability(_)) {
            UiResult::Failed(UiErrorCode::UnsupportedCapability)
        } else {
            if let Some(manager_id) = manager_id {
                eprintln!("termfilechooser-ui: manager '{manager_id}': {error}");
            } else {
                eprintln!("termfilechooser-ui: {error}");
            }
            UiResult::Failed(UiErrorCode::ManagerFailed)
        }
    }

    fn safe_display(text: &str) -> String {
        text.chars()
            .filter(|character| !character.is_control())
            .take(256)
            .collect()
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
    use termfilechooser_config::Config;
    use termfilechooser_domain::{
        LocalPath, PortalRequest, RequestId, RequestMode, RequestOptions,
    };
    use termfilechooser_manager::{ManagerOperation, ManagerOutcome, ManagerRequest};
    use termfilechooser_ui_protocol::{UiErrorCode, UiResult};

    fn temporary_directory() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        let path = temp_dir().join(format!("termfilechooser-ui-managers-{stamp}"));
        fs::create_dir(&path).expect("temporary manager directory should be created");
        path
    }

    fn executable(path: &Path, source: &str) {
        fs::write(path, source).expect("manager script should be written");
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .expect("manager script should be executable");
    }

    fn manager_entry(id: &str, order: u32, executable: &Path, capabilities: &str) -> String {
        format!(
            "[[managers]]\nid = {id:?}\ndisplay_name = {id:?}\nsort_order = {order}\ncommand = [{:?}, \"{{result_file}}\"]\ncapabilities = [{capabilities}]\n",
            executable.to_string_lossy()
        )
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

    #[test]
    fn maps_open_file_option_pairs_to_distinct_manager_operations() {
        let mut request = open_request();
        assert_eq!(
            UiRunner::manager_operation(&request),
            ManagerOperation::OpenFile
        );
        request.options.writable = true;
        assert_eq!(
            UiRunner::manager_operation(&request),
            ManagerOperation::OpenFile
        );
        request.options.writable = false;
        request.options.multiple = true;
        assert_eq!(
            UiRunner::manager_operation(&request),
            ManagerOperation::OpenMultipleFiles
        );
        request.options.directory = true;
        assert_eq!(
            UiRunner::manager_operation(&request),
            ManagerOperation::OpenMultipleDirectories
        );
        request.options.multiple = false;
        assert_eq!(
            UiRunner::manager_operation(&request),
            ManagerOperation::OpenDirectory
        );
        request.mode = RequestMode::SaveFile;
        assert_eq!(
            UiRunner::manager_operation(&request),
            ManagerOperation::SaveDirectory
        );
    }

    #[test]
    fn save_target_rejects_parent_traversal_and_absolute_names() {
        assert_eq!(
            UiRunner::save_target(Path::new("/tmp"), "../escape"),
            Err(UiErrorCode::InvalidRequest)
        );
        assert_eq!(
            UiRunner::save_target(Path::new("/tmp"), "/tmp/escape"),
            Err(UiErrorCode::InvalidRequest)
        );
        assert_eq!(
            UiRunner::save_target(Path::new("/tmp"), "good name #$.txt")
                .expect("regular file name should be accepted"),
            Path::new("/tmp/good name #$.txt")
        );
    }

    #[test]
    fn filters_incompatible_managers_and_runs_only_the_second_selected_command() {
        let directory = temporary_directory();
        let first_executable = directory.join("first-manager");
        let second_executable = directory.join("second-manager");
        let first_marker = directory.join("first-started");
        let second_marker = directory.join("second-started");
        executable(
            &first_executable,
            &format!(
                "#!/bin/sh\ntouch {:?}\nprintf '/tmp/first\\0' > \"$1\"\n",
                first_marker.to_string_lossy()
            ),
        );
        executable(
            &second_executable,
            &format!(
                "#!/bin/sh\ntouch {:?}\nprintf '/tmp/second\\0' > \"$1\"\n",
                second_marker.to_string_lossy()
            ),
        );
        let config_path = directory.join("config.toml");
        let source = format!(
            "schema_version = 1\n{}{}{}",
            manager_entry("directory-only", 0, &first_executable, "\"open-directory\""),
            manager_entry("first-file", 10, &first_executable, "\"open-file\""),
            manager_entry("second-file", 20, &second_executable, "\"open-file\"")
        );
        fs::write(&config_path, source).expect("config should be written");
        let config = Config::load_from(&config_path).expect("config should validate");
        let request = ManagerRequest {
            start_directory: directory.clone(),
            result_path: directory.join("result"),
            operation: ManagerOperation::OpenFile,
        };
        let managers = UiRunner::compatible_managers(&config, &request)
            .expect("compatible managers should be prepared");
        assert_eq!(managers.len(), 2);
        assert_eq!(managers[0].id, "first-file");
        assert_eq!(managers[1].id, "second-file");

        let ManagerCandidateSelection::Selected(index) =
            UiRunner::manager_candidate_selection(managers.len(), Some(1))
        else {
            panic!("the second menu item should select the second manager");
        };
        let outcome = UiRunner::run_manager(&managers[index], &request)
            .expect("selected manager should run successfully");

        assert_eq!(
            outcome,
            ManagerOutcome::Selected(vec![LocalPath::new("/tmp/second")])
        );
        assert!(!first_marker.exists());
        assert!(second_marker.exists());
        fs::remove_dir_all(directory).expect("temporary manager directory should be removed");
    }

    #[test]
    fn multiple_directory_request_filters_out_single_directory_managers() {
        let directory = temporary_directory();
        let executable_path = directory.join("manager");
        executable(&executable_path, "#!/bin/sh\nexit 1\n");
        let config_path = directory.join("config.toml");
        let source = format!(
            "schema_version = 1\n{}{}",
            manager_entry("directory-only", 10, &executable_path, "\"open-directory\""),
            manager_entry(
                "multiple-directories",
                20,
                &executable_path,
                "\"open-directory\", \"open-multiple-directories\""
            )
        );
        fs::write(&config_path, source).expect("config should be written");
        let config = Config::load_from(&config_path).expect("config should validate");
        let mut portal_request = open_request();
        portal_request.options.directory = true;
        portal_request.options.multiple = true;
        let request = ManagerRequest {
            start_directory: directory.clone(),
            result_path: directory.join("result"),
            operation: UiRunner::manager_operation(&portal_request),
        };

        let managers = UiRunner::compatible_managers(&config, &request)
            .expect("compatible managers should be prepared");

        assert_eq!(request.operation, ManagerOperation::OpenMultipleDirectories);
        assert_eq!(managers.len(), 1);
        assert_eq!(managers[0].id, "multiple-directories");
        fs::remove_dir_all(directory).expect("temporary manager directory should be removed");
    }

    #[test]
    fn automatic_and_cancelled_manager_choices_are_explicit() {
        assert!(matches!(
            UiRunner::manager_candidate_selection(1, None),
            ManagerCandidateSelection::Selected(0)
        ));
        assert!(matches!(
            UiRunner::manager_candidate_selection(3, None),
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
    fn writable_and_ordinary_open_requests_use_the_same_manager_and_report_the_flag() {
        let directory = temporary_directory();
        let manager_executable = directory.join("single-manager");
        let selected_path = directory.join("selected.txt");
        fs::write(&selected_path, b"selected").expect("selected file should exist");
        executable(
            &manager_executable,
            &format!(
                "#!/bin/sh\nprintf '%s\\0' {:?} > \"$1\"\n",
                selected_path.to_string_lossy()
            ),
        );
        let config_path = directory.join("config.toml");
        let source = format!(
            "schema_version = 1\n{}",
            manager_entry("single", 10, &manager_executable, "\"open-file\"")
        );
        fs::write(&config_path, source).expect("config should be written");
        let config = Config::load_from(&config_path).expect("config should validate");

        for writable in [false, true] {
            let mut request = open_request();
            request.options.writable = writable;
            assert_eq!(
                UiRunner::manager_operation(&request),
                ManagerOperation::OpenFile
            );

            let result = UiRunner::execute_request(&request, &config, &directory);
            let UiResult::Selected(selection) = result else {
                panic!("the manager should return a selection for writable={writable}");
            };
            assert_eq!(selection.paths, vec![LocalPath::new(&selected_path)]);
            assert_eq!(selection.writable, Some(writable));
        }
        fs::remove_dir_all(directory).expect("temporary manager directory should be removed");
    }
}
