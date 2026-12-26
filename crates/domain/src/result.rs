use std::{
    collections::{HashMap, HashSet},
    fs,
    io::ErrorKind,
};

use serde::{Deserialize, Serialize};

use crate::{ChoiceSelection, FileFilter, LocalPath, PortalRequest, RequestError, RequestMode};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedFiles {
    pub paths: Vec<LocalPath>,
    pub selected_filter: Option<String>,
    pub choices: Vec<ChoiceSelection>,
    pub writable: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortalResults {
    pub uris: Vec<String>,
    pub current_filter: Option<FileFilter>,
    pub choices: Vec<ChoiceSelection>,
    pub writable: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RequestOutcome {
    Success(PortalResults),
    Cancelled,
    Failed(RequestError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum PortalResponseCode {
    Success = 0,
    Cancelled = 1,
    Error = 2,
}

impl RequestOutcome {
    pub fn response_code(&self) -> PortalResponseCode {
        match self {
            Self::Success(_) => PortalResponseCode::Success,
            Self::Cancelled => PortalResponseCode::Cancelled,
            Self::Failed(_) => PortalResponseCode::Error,
        }
    }

    pub fn results(&self) -> Option<&PortalResults> {
        match self {
            Self::Success(results) => Some(results),
            Self::Cancelled | Self::Failed(_) => None,
        }
    }
}

pub struct ResultValidator;

impl ResultValidator {
    pub fn validate(
        request: &PortalRequest,
        selected: SelectedFiles,
    ) -> Result<PortalResults, RequestError> {
        let paths = Self::unique_paths(selected.paths)?;
        Self::validate_count(request, paths.len())?;
        Self::validate_paths(request, &paths)?;
        let expected_writable = match request.mode {
            RequestMode::OpenFile => Some(request.options.writable),
            RequestMode::SaveFile => None,
        };
        if selected.writable != expected_writable {
            return Err(RequestError::InvalidSelection);
        }
        let current_filter = Self::validate_filter(request, selected.selected_filter.as_deref())?;
        let choices = Self::validate_choices(request, selected.choices)?;
        let uris = paths
            .iter()
            .map(|path| path.file_uri().ok_or(RequestError::UnrepresentableUri))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(PortalResults {
            uris,
            current_filter,
            choices,
            writable: selected.writable,
        })
    }

    fn unique_paths(paths: Vec<LocalPath>) -> Result<Vec<LocalPath>, RequestError> {
        let mut seen = HashSet::new();
        let mut unique = Vec::with_capacity(paths.len());
        for path in paths {
            if path.contains_nul() || path.as_bytes().len() > 1_048_576 {
                return Err(RequestError::InvalidSelection);
            }
            if seen.insert(path.as_bytes().to_vec()) {
                unique.push(path);
            }
        }
        Ok(unique)
    }

    fn validate_count(request: &PortalRequest, count: usize) -> Result<(), RequestError> {
        if count == 0 {
            return Err(RequestError::InvalidSelection);
        }
        if request.mode == RequestMode::SaveFile && count != 1 {
            return Err(RequestError::InvalidSelection);
        }
        if request.mode == RequestMode::OpenFile && !request.options.multiple && count != 1 {
            return Err(RequestError::InvalidSelection);
        }
        if request.mode == RequestMode::OpenFile && request.options.multiple && count > 4096 {
            return Err(RequestError::InvalidSelection);
        }
        Ok(())
    }

    fn validate_paths(request: &PortalRequest, paths: &[LocalPath]) -> Result<(), RequestError> {
        for path in paths {
            if !path.as_path().is_absolute() {
                return Err(RequestError::InvalidSelection);
            }
            match request.mode {
                RequestMode::OpenFile => Self::validate_open_path(request, path)?,
                RequestMode::SaveFile => Self::validate_save_path(path)?,
            }
        }
        Ok(())
    }

    fn validate_open_path(request: &PortalRequest, path: &LocalPath) -> Result<(), RequestError> {
        let metadata = fs::metadata(path.as_path()).map_err(|_| RequestError::InvalidSelection)?;
        let valid_kind = if request.options.directory {
            metadata.is_dir()
        } else {
            metadata.is_file()
        };
        if valid_kind {
            Ok(())
        } else {
            Err(RequestError::InvalidSelection)
        }
    }

    fn validate_save_path(path: &LocalPath) -> Result<(), RequestError> {
        let parent = path
            .as_path()
            .parent()
            .ok_or(RequestError::InvalidSelection)?;
        let parent_metadata = fs::metadata(parent).map_err(|_| RequestError::InvalidSelection)?;
        if !parent_metadata.is_dir() || path.as_path().file_name().is_none() {
            return Err(RequestError::InvalidSelection);
        }
        match fs::metadata(path.as_path()) {
            Ok(metadata) if metadata.is_file() => Ok(()),
            Ok(_) => Err(RequestError::InvalidSelection),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if fs::symlink_metadata(path.as_path()).is_ok() {
                    Err(RequestError::InvalidSelection)
                } else {
                    Ok(())
                }
            }
            Err(_) => Err(RequestError::InvalidSelection),
        }
    }

    fn validate_filter(
        request: &PortalRequest,
        selected_id: Option<&str>,
    ) -> Result<Option<FileFilter>, RequestError> {
        match (request.options.filters.as_slice(), selected_id) {
            ([], None) => Ok(None),
            ([], Some(_)) => Err(RequestError::InvalidSelection),
            (_, Some(id)) => request
                .options
                .filters
                .iter()
                .find(|filter| filter.id == id)
                .cloned()
                .map(Some)
                .ok_or(RequestError::InvalidSelection),
            (_, None) => Err(RequestError::InvalidSelection),
        }
    }

    fn validate_choices(
        request: &PortalRequest,
        selected: Vec<ChoiceSelection>,
    ) -> Result<Vec<ChoiceSelection>, RequestError> {
        let mut values = HashMap::new();
        for choice in selected {
            if values.insert(choice.id.clone(), choice.value).is_some() {
                return Err(RequestError::InvalidSelection);
            }
        }
        if values.len() != request.options.choices.len() {
            return Err(RequestError::InvalidSelection);
        }
        request
            .options
            .choices
            .iter()
            .map(|choice| {
                let value = values
                    .remove(&choice.id)
                    .ok_or(RequestError::InvalidSelection)?;
                if !choice.options.iter().any(|option| option.id == value) {
                    return Err(RequestError::InvalidSelection);
                }
                Ok(ChoiceSelection {
                    id: choice.id.clone(),
                    value,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        env::temp_dir,
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::{PortalResults, RequestOutcome, ResultValidator, SelectedFiles};
    use crate::{
        Choice, ChoiceOption, ChoiceSelection, FileFilter, FilterKind, FilterRule, LocalPath,
        PortalRequest, PortalResponseCode, RequestError, RequestId, RequestMode, RequestOptions,
    };

    fn request(mode: RequestMode) -> PortalRequest {
        PortalRequest {
            request_id: RequestId::from_bytes([5; 16]),
            app_id: "test.app".to_owned(),
            parent_window: String::new(),
            title: "Select".to_owned(),
            mode,
            options: RequestOptions {
                accept_label: None,
                modal: false,
                multiple: true,
                directory: false,
                writable: false,
                filters: vec![FileFilter {
                    id: "all".to_owned(),
                    name: "All files".to_owned(),
                    rules: vec![FilterRule {
                        kind: FilterKind::Glob,
                        value: "*".to_owned(),
                    }],
                }],
                current_filter: Some("all".to_owned()),
                choices: vec![Choice {
                    id: "mode".to_owned(),
                    label: "Mode".to_owned(),
                    options: vec![ChoiceOption {
                        id: "safe".to_owned(),
                        label: "Safe".to_owned(),
                    }],
                    initial_selection: Some("safe".to_owned()),
                }],
                current_folder: None,
                current_name: None,
                current_file: None,
            },
        }
    }

    fn unique_directory(label: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        temp_dir().join(format!("termfilechooser-domain-{label}-{stamp}"))
    }

    fn selected(paths: Vec<LocalPath>) -> SelectedFiles {
        SelectedFiles {
            paths,
            selected_filter: Some("all".to_owned()),
            choices: vec![ChoiceSelection {
                id: "mode".to_owned(),
                value: "safe".to_owned(),
            }],
            writable: Some(false),
        }
    }

    #[test]
    fn open_results_preserve_order_and_remove_duplicates() {
        let directory = unique_directory("multiple");
        fs::create_dir(&directory).expect("test directory should be created");
        let first = directory.join("first.txt");
        let second = directory.join("second.txt");
        fs::write(&first, b"first").expect("first file should be created");
        fs::write(&second, b"second").expect("second file should be created");
        let result = ResultValidator::validate(
            &request(RequestMode::OpenFile),
            selected(vec![
                LocalPath::new(&second),
                LocalPath::new(&first),
                LocalPath::new(&second),
            ]),
        )
        .expect("valid multiple selection should pass");
        assert_eq!(result.uris.len(), 2);
        assert!(result.uris[0].ends_with("second.txt"));
        assert!(result.uris[1].ends_with("first.txt"));
        fs::remove_dir_all(directory).expect("test directory should be removed");
    }

    #[test]
    fn empty_open_result_is_not_converted_to_an_empty_path() {
        let error =
            ResultValidator::validate(&request(RequestMode::OpenFile), selected(Vec::new()));
        assert_eq!(error, Err(RequestError::InvalidSelection));
    }

    #[test]
    fn save_result_accepts_a_new_target_without_creating_it() {
        let directory = unique_directory("save");
        fs::create_dir(&directory).expect("test directory should be created");
        let mut save_request = request(RequestMode::SaveFile);
        save_request.options.multiple = false;
        save_request.options.filters.clear();
        save_request.options.current_filter = None;
        save_request.options.choices.clear();
        let target = directory.join("new report #1%.txt");
        let mut proposed = selected(vec![LocalPath::new(&target)]);
        proposed.selected_filter = None;
        proposed.choices.clear();
        proposed.writable = None;
        let mut writable_save = proposed.clone();
        writable_save.writable = Some(false);
        assert_eq!(
            ResultValidator::validate(&save_request, writable_save),
            Err(RequestError::InvalidSelection)
        );
        let result = ResultValidator::validate(&save_request, proposed)
            .expect("new save target should be valid");
        assert!(!target.exists());
        assert!(result.uris[0].contains("new%20report%20%231%25.txt"));
        fs::remove_dir_all(directory).expect("test directory should be removed");
    }

    #[test]
    fn open_result_checks_file_and_directory_modes() {
        let directory = unique_directory("mode");
        fs::create_dir(&directory).expect("test directory should be created");
        let mut file_request = request(RequestMode::OpenFile);
        file_request.options.multiple = false;
        assert_eq!(
            ResultValidator::validate(&file_request, selected(vec![LocalPath::new(&directory)])),
            Err(RequestError::InvalidSelection)
        );
        file_request.options.directory = true;
        let mut directory_selection = selected(vec![LocalPath::new(&directory)]);
        assert!(ResultValidator::validate(&file_request, directory_selection.clone()).is_ok());
        directory_selection.paths = vec![LocalPath::new("relative")];
        assert_eq!(
            ResultValidator::validate(&file_request, directory_selection),
            Err(RequestError::InvalidSelection)
        );
        fs::remove_dir_all(directory).expect("test directory should be removed");
    }

    #[test]
    fn multiple_directory_results_validate_each_path_and_return_each_uri() {
        let root = unique_directory("multiple-directories");
        let first = root.join("first directory");
        let second = root.join("second directory");
        let file = root.join("ordinary file.txt");
        fs::create_dir_all(&first).expect("first directory should be created");
        fs::create_dir(&second).expect("second directory should be created");
        fs::write(&file, b"file").expect("ordinary file should be created");
        let mut directory_request = request(RequestMode::OpenFile);
        directory_request.options.directory = true;

        let result = ResultValidator::validate(
            &directory_request,
            selected(vec![LocalPath::new(&first), LocalPath::new(&second)]),
        )
        .expect("two existing directories should be accepted");
        assert_eq!(result.uris.len(), 2);
        assert!(result.uris[0].ends_with("first%20directory"));
        assert!(result.uris[1].ends_with("second%20directory"));

        for paths in [
            vec![LocalPath::new(&file)],
            vec![LocalPath::new(root.join("missing directory"))],
            vec![LocalPath::new("relative directory")],
            Vec::new(),
        ] {
            assert_eq!(
                ResultValidator::validate(&directory_request, selected(paths)),
                Err(RequestError::InvalidSelection)
            );
        }

        let excessive = (0..=4096)
            .map(|index| LocalPath::new(format!("/tmp/directory-{index}")))
            .collect();
        assert_eq!(
            ResultValidator::validate(&directory_request, selected(excessive)),
            Err(RequestError::InvalidSelection)
        );
        fs::remove_dir_all(root).expect("test directory should be removed");
    }

    #[test]
    fn returned_filter_and_choices_are_checked_against_request() {
        let directory = unique_directory("choices");
        fs::create_dir(&directory).expect("test directory should be created");
        let file = directory.join("file.txt");
        fs::write(&file, b"content").expect("test file should be created");
        let mut result = selected(vec![LocalPath::new(&file)]);
        result.choices[0].value = "unknown".to_owned();
        assert_eq!(
            ResultValidator::validate(&request(RequestMode::OpenFile), result),
            Err(RequestError::InvalidSelection)
        );
        fs::remove_dir_all(directory).expect("test directory should be removed");
    }

    #[test]
    fn open_results_require_writable_value_to_match_request() {
        let directory = unique_directory("writable");
        fs::create_dir(&directory).expect("test directory should be created");
        let file = directory.join("selected.txt");
        fs::write(&file, b"content").expect("test file should be created");
        for writable in [false, true] {
            let mut open_request = request(RequestMode::OpenFile);
            open_request.options.multiple = false;
            open_request.options.writable = writable;

            let mut matching = selected(vec![LocalPath::new(&file)]);
            matching.writable = Some(writable);
            assert!(ResultValidator::validate(&open_request, matching).is_ok());

            for mismatched in [None, Some(!writable)] {
                let mut selection = selected(vec![LocalPath::new(&file)]);
                selection.writable = mismatched;
                assert_eq!(
                    ResultValidator::validate(&open_request, selection),
                    Err(RequestError::InvalidSelection)
                );
            }
        }
        fs::remove_dir_all(directory).expect("test directory should be removed");
    }

    #[test]
    fn portal_response_codes_only_expose_results_on_success() {
        let results = PortalResults {
            uris: vec!["file:///tmp/a".to_owned()],
            current_filter: None,
            choices: Vec::new(),
            writable: None,
        };
        let success = RequestOutcome::Success(results);
        let cancelled = RequestOutcome::Cancelled;
        let failed = RequestOutcome::Failed(RequestError::InvalidSelection);
        assert_eq!(success.response_code(), PortalResponseCode::Success);
        assert!(success.results().is_some());
        assert_eq!(cancelled.response_code(), PortalResponseCode::Cancelled);
        assert!(cancelled.results().is_none());
        assert_eq!(failed.response_code(), PortalResponseCode::Error);
        assert!(failed.results().is_none());
    }
}
