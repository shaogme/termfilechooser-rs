use std::{
    error::Error as StdError,
    ffi::OsString,
    fmt::{self, Display, Formatter},
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use termfilechooser_domain::LocalPath;
use termfilechooser_session_channel::ExecutorCandidate;
use tracing::{debug, error, warn};

const MAX_RESULT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManagerOperation {
    OpenFile,
    OpenMultipleFiles,
    OpenDirectory,
    OpenMultipleDirectories,
    SaveDirectory,
}

impl ManagerOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenFile => "open-file",
            Self::OpenMultipleFiles => "open-multiple-files",
            Self::OpenDirectory => "open-directory",
            Self::OpenMultipleDirectories => "open-multiple-directories",
            Self::SaveDirectory => "save-directory",
        }
    }

    fn allows_multiple(self) -> bool {
        matches!(
            self,
            Self::OpenMultipleFiles | Self::OpenMultipleDirectories
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManagerRequest {
    pub start_directory: PathBuf,
    pub result_path: PathBuf,
    pub operation: ManagerOperation,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManagerOutcome {
    Selected(Vec<LocalPath>),
    Cancelled,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ManagerError {
    InvalidCommand,
    CommandSpawnFailed {
        executable: String,
        kind: ErrorKind,
    },
    CommandFailed {
        executable: String,
        status: Option<i32>,
    },
    InvalidOutput,
    Io(ErrorKind),
}

impl ManagerError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidCommand => "invalid_command",
            Self::CommandSpawnFailed { .. } => "command_spawn_failed",
            Self::CommandFailed { .. } => "command_failed",
            Self::InvalidOutput => "invalid_output",
            Self::Io(_) => "io",
        }
    }
}

pub struct ManagerDispatcher {
    id: String,
    command: Vec<String>,
    max_uri_count: usize,
    max_path_bytes: usize,
}

impl ManagerDispatcher {
    pub fn new(
        manager: &ExecutorCandidate,
        max_uri_count: usize,
        max_path_bytes: usize,
    ) -> Result<Self, ManagerError> {
        if manager.command.is_empty() || manager.command[0].is_empty() {
            error!(
                manager_id = %manager.id,
                error_code = "invalid_command",
                "manager configuration is invalid"
            );
            return Err(ManagerError::InvalidCommand);
        }
        Ok(Self {
            id: manager.id.clone(),
            command: manager.command.clone(),
            max_uri_count,
            max_path_bytes,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn run(&self, request: &ManagerRequest) -> Result<ManagerOutcome, ManagerError> {
        debug!(
            manager_id = %self.id,
            operation = request.operation.as_str(),
            "manager process starting"
        );
        let outcome = self.run_process(request);
        match &outcome {
            Ok(ManagerOutcome::Selected(paths)) => debug!(
                manager_id = %self.id,
                selected_count = paths.len(),
                "manager process returned a selection"
            ),
            Ok(ManagerOutcome::Cancelled) => {
                debug!(manager_id = %self.id, "manager process cancelled")
            }
            Err(error) => warn!(
                manager_id = %self.id,
                error_code = error.code(),
                "manager result was rejected"
            ),
        }
        outcome
    }

    fn run_process(&self, request: &ManagerRequest) -> Result<ManagerOutcome, ManagerError> {
        match fs::remove_file(&request.result_path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(ManagerError::Io(error.kind())),
        }

        let arguments = Self::expand_arguments(&self.command, request);
        let executable = self.command[0].clone();
        let status = Command::new(&arguments[0])
            .args(&arguments[1..])
            .current_dir(&request.start_directory)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .map_err(|error| ManagerError::CommandSpawnFailed {
                executable: executable.clone(),
                kind: error.kind(),
            })?;

        match status.code() {
            Some(0) => {
                let Some(bytes) = Self::read_result_file(&request.result_path)? else {
                    return Err(ManagerError::InvalidOutput);
                };
                let count_limit = if request.operation.allows_multiple() {
                    self.max_uri_count
                } else {
                    1
                };
                Self::parse_nul_paths(&bytes, count_limit, self.max_path_bytes)
            }
            Some(1) => match Self::read_result_file(&request.result_path)? {
                None => Ok(ManagerOutcome::Cancelled),
                Some(bytes) if bytes.is_empty() => Ok(ManagerOutcome::Cancelled),
                Some(_) => Err(ManagerError::InvalidOutput),
            },
            status => Err(ManagerError::CommandFailed { executable, status }),
        }
    }

    fn expand_arguments(command: &[String], request: &ManagerRequest) -> Vec<OsString> {
        command
            .iter()
            .map(|argument| Self::expand_argument(argument, request))
            .collect()
    }

    fn expand_argument(template: &str, request: &ManagerRequest) -> OsString {
        let mut expanded = OsString::new();
        let mut remainder = template;
        while let Some(start) = remainder.find('{') {
            expanded.push(&remainder[..start]);
            let after_start = &remainder[start..];
            let end = after_start
                .find('}')
                .expect("configuration validation rejects incomplete placeholders");
            let after_placeholder = &after_start[end + 1..];
            match &after_start[..=end] {
                "{operation}" => expanded.push(request.operation.as_str()),
                "{start_directory}" => expanded.push(request.start_directory.as_os_str()),
                "{result_file}" => expanded.push(request.result_path.as_os_str()),
                _ => unreachable!("configuration validation rejects unknown placeholders"),
            }
            remainder = after_placeholder;
        }
        expanded.push(remainder);
        expanded
    }

    fn read_result_file(path: &Path) -> Result<Option<Vec<u8>>, ManagerError> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_file() => {}
            Ok(_) => return Err(ManagerError::InvalidOutput),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(ManagerError::Io(error.kind())),
        }
        let file = File::open(path).map_err(|error| ManagerError::Io(error.kind()))?;
        let mut bytes = Vec::new();
        file.take((MAX_RESULT_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| ManagerError::Io(error.kind()))?;
        if bytes.len() > MAX_RESULT_BYTES {
            return Err(ManagerError::InvalidOutput);
        }
        Ok(Some(bytes))
    }

    fn parse_nul_paths(
        bytes: &[u8],
        max_uri_count: usize,
        max_path_bytes: usize,
    ) -> Result<ManagerOutcome, ManagerError> {
        if bytes.is_empty() || bytes.last() != Some(&0) {
            return Err(ManagerError::InvalidOutput);
        }
        let mut paths = Vec::new();
        for value in bytes[..bytes.len() - 1].split(|byte| *byte == 0) {
            if value.is_empty() || value.len() > max_path_bytes || paths.len() >= max_uri_count {
                return Err(ManagerError::InvalidOutput);
            }
            let path = LocalPath::from_bytes(value.to_vec());
            if !path.as_path().is_absolute() {
                return Err(ManagerError::InvalidOutput);
            }
            paths.push(path);
        }
        if paths.is_empty() {
            return Err(ManagerError::InvalidOutput);
        }
        Ok(ManagerOutcome::Selected(paths))
    }
}

impl Display for ManagerError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCommand => {
                formatter.write_str("manager command must contain a configured executable")
            }
            Self::CommandSpawnFailed { executable, kind } => write!(
                formatter,
                "could not start configured manager command '{executable}': {kind}; check that argv[0] exists and is executable"
            ),
            Self::CommandFailed { executable, status } => match status {
                Some(code) => write!(
                    formatter,
                    "configured manager command '{executable}' exited with status {code}"
                ),
                None => write!(
                    formatter,
                    "configured manager command '{executable}' terminated without an exit status"
                ),
            },
            Self::InvalidOutput => {
                formatter.write_str("configured manager returned invalid nul-paths-v1 output")
            }
            Self::Io(kind) => write!(formatter, "manager result file I/O failed: {kind}"),
        }
    }
}

impl StdError for ManagerError {}

#[cfg(test)]
mod tests {
    use std::{
        env::temp_dir,
        ffi::OsString,
        fs,
        iter::once,
        os::unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{PermissionsExt, symlink},
        },
        path::{Path, PathBuf},
        process::id,
        sync::atomic::{AtomicUsize, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    use termfilechooser_domain::LocalPath;
    use termfilechooser_session_channel::ExecutorCandidate;

    use super::{
        ManagerDispatcher, ManagerError, ManagerOperation, ManagerOutcome, ManagerRequest,
    };

    static TEMP_DIRECTORY_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

    fn temporary_directory() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        let sequence = TEMP_DIRECTORY_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = temp_dir().join(format!(
            "termfilechooser-command-{}-{sequence}-{stamp}",
            id()
        ));
        fs::create_dir(&path).expect("temporary command directory should be created");
        path
    }

    fn script(path: &Path, source: &str) {
        let temporary_path = path.with_extension("script-tmp");
        fs::write(&temporary_path, source).expect("fake chooser should be written");
        fs::set_permissions(&temporary_path, fs::Permissions::from_mode(0o700))
            .expect("fake chooser should be executable");
        fs::rename(temporary_path, path).expect("fake chooser should be installed");
    }

    fn dispatcher(
        _directory: &Path,
        executable: &Path,
        arguments: &[&str],
        _capabilities: &[&str],
    ) -> ManagerDispatcher {
        let manager = ExecutorCandidate {
            id: "test".to_owned(),
            display_name: "Test manager".to_owned(),
            command: once("/bin/sh".to_owned())
                .chain(once(executable.to_string_lossy().into_owned()))
                .chain(arguments.iter().map(|argument| (*argument).to_owned()))
                .collect(),
        };
        ManagerDispatcher::new(&manager, 256, 4096).expect("dispatcher should use validated config")
    }

    fn request(directory: &Path, result: &Path, operation: ManagerOperation) -> ManagerRequest {
        ManagerRequest {
            start_directory: directory.to_path_buf(),
            result_path: result.to_path_buf(),
            operation,
        }
    }

    #[test]
    fn configured_argv_keeps_boundaries_and_preserves_native_path_bytes() {
        let directory = temporary_directory();
        let start_directory = directory.join(OsString::from_vec(b"start-\xff\n".to_vec()));
        fs::create_dir(&start_directory).expect("non-UTF-8 start directory should be created");
        let executable = directory.join("fake-chooser");
        let result_path = directory.join("private-result");
        let captured_argv = directory.join("argv-capture");
        script(
            &executable,
            "#!/bin/sh\nprintf '%s\\0%s\\0%s\\0%s\\0' \"$1\" \"$2\" \"$3\" \"$4\" > \"$5\"\nprintf '%s\\0' \"$3\" > \"$4\"\n",
        );
        let dispatcher = dispatcher(
            &directory,
            &executable,
            &[
                "literal $ # with spaces",
                "{operation}",
                "{start_directory}",
                "{result_file}",
                captured_argv.to_str().expect("capture path is UTF-8"),
            ],
            &["open-directory"],
        );
        let manager_request = request(
            &start_directory,
            &result_path,
            ManagerOperation::OpenDirectory,
        );

        let outcome = dispatcher
            .run(&manager_request)
            .expect("generic chooser should write one directory selection");
        assert_eq!(
            outcome,
            ManagerOutcome::Selected(vec![LocalPath::new(&start_directory)])
        );
        let mut expected_argv = b"literal $ # with spaces\0open-directory\0".to_vec();
        expected_argv.extend_from_slice(start_directory.as_os_str().as_bytes());
        expected_argv.push(0);
        expected_argv.extend_from_slice(result_path.as_os_str().as_bytes());
        expected_argv.push(0);
        assert_eq!(
            fs::read(captured_argv).expect("argv capture should exist"),
            expected_argv
        );
        fs::remove_dir_all(directory).expect("temporary command directory should be removed");
    }

    #[test]
    fn generic_command_reads_multiple_nul_paths_with_special_and_non_utf8_bytes() {
        let directory = temporary_directory();
        let executable = directory.join("fake-chooser");
        script(
            &executable,
            "#!/bin/sh\nprintf '/tmp/first #$.txt\\0/tmp/line\\nname\\0/tmp/\\377\\0' > \"$1\"\n",
        );
        let dispatcher = dispatcher(
            &directory,
            &executable,
            &["{result_file}"],
            &["open-file", "open-multiple-files"],
        );
        let manager_request = request(
            &directory,
            &directory.join("result"),
            ManagerOperation::OpenMultipleFiles,
        );
        let ManagerOutcome::Selected(paths) = dispatcher
            .run(&manager_request)
            .expect("multiple NUL paths should parse")
        else {
            panic!("successful output should select paths");
        };
        assert_eq!(paths[0].as_bytes(), b"/tmp/first #$.txt");
        assert_eq!(paths[1].as_bytes(), b"/tmp/line\nname");
        assert_eq!(paths[2].as_bytes(), b"/tmp/\xff");
        fs::remove_dir_all(directory).expect("temporary command directory should be removed");
    }

    #[test]
    fn cancellation_requires_exit_one_and_empty_or_missing_result_file() {
        let directory = temporary_directory();
        let executable = directory.join("cancel-chooser");
        script(&executable, "#!/bin/sh\nexit 1\n");
        let cancel_dispatcher =
            dispatcher(&directory, &executable, &["{result_file}"], &["open-file"]);
        let manager_request = request(
            &directory,
            &directory.join("result"),
            ManagerOperation::OpenFile,
        );
        assert_eq!(
            cancel_dispatcher.run(&manager_request),
            Ok(ManagerOutcome::Cancelled)
        );

        let invalid_executable = directory.join("invalid-cancel-chooser");
        script(
            &invalid_executable,
            "#!/bin/sh\nprintf '/tmp/unexpected\\0' > \"$1\"\nexit 1\n",
        );
        let invalid_dispatcher = dispatcher(
            &directory,
            &invalid_executable,
            &["{result_file}"],
            &["open-file"],
        );
        assert_eq!(
            invalid_dispatcher.run(&manager_request),
            Err(ManagerError::InvalidOutput)
        );
        fs::remove_dir_all(directory).expect("temporary command directory should be removed");
    }

    #[test]
    fn rejects_success_without_results_malformed_results_and_other_exit_codes() {
        let directory = temporary_directory();
        let executable = directory.join("fake-chooser");
        let manager_request = request(
            &directory,
            &directory.join("result"),
            ManagerOperation::OpenFile,
        );

        script(&executable, "#!/bin/sh\nexit 0\n");
        let empty_dispatcher =
            dispatcher(&directory, &executable, &["{result_file}"], &["open-file"]);
        assert_eq!(
            empty_dispatcher.run(&manager_request),
            Err(ManagerError::InvalidOutput)
        );

        let malformed_executable = directory.join("malformed-chooser");
        script(
            &malformed_executable,
            "#!/bin/sh\nprintf 'relative\\0' > \"$1\"\n",
        );
        let malformed_dispatcher = dispatcher(
            &directory,
            &malformed_executable,
            &["{result_file}"],
            &["open-file"],
        );
        assert_eq!(
            malformed_dispatcher.run(&manager_request),
            Err(ManagerError::InvalidOutput)
        );

        let failed_executable = directory.join("failed-chooser");
        script(&failed_executable, "#!/bin/sh\nexit 7\n");
        let failed_dispatcher = dispatcher(
            &directory,
            &failed_executable,
            &["{result_file}"],
            &["open-file"],
        );
        assert_eq!(
            failed_dispatcher.run(&manager_request),
            Err(ManagerError::CommandFailed {
                executable: "/bin/sh".to_owned(),
                status: Some(7),
            })
        );
        fs::remove_dir_all(directory).expect("temporary command directory should be removed");
    }

    #[test]
    fn rejects_path_count_and_length_limits_and_missing_nul_terminator() {
        assert_eq!(
            ManagerDispatcher::parse_nul_paths(b"/tmp/a\0/tmp/b\0", 1, 64),
            Err(ManagerError::InvalidOutput)
        );
        assert_eq!(
            ManagerDispatcher::parse_nul_paths(b"/tmp/long\0", 2, 8),
            Err(ManagerError::InvalidOutput)
        );
        assert_eq!(
            ManagerDispatcher::parse_nul_paths(b"/tmp/a", 1, 64),
            Err(ManagerError::InvalidOutput)
        );
    }

    #[test]
    fn result_file_must_be_regular_and_stay_within_the_read_limit() {
        let directory = temporary_directory();
        let result_path = directory.join("result");
        let linked_path = directory.join("linked-result");
        symlink("/etc/passwd", &linked_path).expect("result symlink should be created");
        assert_eq!(
            ManagerDispatcher::read_result_file(&linked_path),
            Err(ManagerError::InvalidOutput)
        );

        fs::write(&result_path, vec![b'x'; 16 * 1024 * 1024 + 1])
            .expect("oversized result should be written");
        assert_eq!(
            ManagerDispatcher::read_result_file(&result_path),
            Err(ManagerError::InvalidOutput)
        );
        fs::remove_dir_all(directory).expect("temporary command directory should be removed");
    }

    #[test]
    fn removes_stale_result_before_launching_the_command() {
        let directory = temporary_directory();
        let executable = directory.join("fake-chooser");
        let result_path = directory.join("result");
        fs::write(&result_path, b"/tmp/stale\0").expect("stale result should be written");
        script(&executable, "#!/bin/sh\nexit 0\n");
        let dispatcher = dispatcher(&directory, &executable, &["{result_file}"], &["open-file"]);
        assert_eq!(
            dispatcher.run(&request(
                &directory,
                &result_path,
                ManagerOperation::OpenFile,
            )),
            Err(ManagerError::InvalidOutput)
        );
        fs::remove_dir_all(directory).expect("temporary command directory should be removed");
    }

    #[test]
    fn command_start_failure_names_the_configured_executable() {
        let directory = temporary_directory();
        let executable = directory.join("missing-command");
        let manager = ExecutorCandidate {
            id: "test".to_owned(),
            display_name: "Test manager".to_owned(),
            command: vec![
                executable.to_string_lossy().into_owned(),
                "{result_file}".to_owned(),
            ],
        };
        let dispatcher =
            ManagerDispatcher::new(&manager, 256, 4096).expect("dispatcher should be created");
        let error = dispatcher
            .run(&request(
                &directory,
                &directory.join("result"),
                ManagerOperation::OpenFile,
            ))
            .expect_err("missing command should fail to start");
        assert!(error.to_string().contains("missing-command"));
        assert!(error.to_string().contains("argv[0]"));
        fs::remove_dir_all(directory).expect("temporary command directory should be removed");
    }
}
