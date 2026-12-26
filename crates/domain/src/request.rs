use std::{
    collections::HashSet,
    error::Error as StdError,
    fmt::{self, Display, Formatter},
};

use getrandom::{Error as RandomError, fill};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{Error as SerdeError, Visitor},
};

use crate::LocalPath;

const MAX_REQUEST_TEXT_BYTES: usize = 65_536;
const MAX_FILTER_COUNT: usize = 1024;
const MAX_CHOICE_COUNT: usize = 1024;
const MAX_PATH_BYTES: usize = 1_048_576;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChoiceOption {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub options: Vec<ChoiceOption>,
    pub initial_selection: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChoiceSelection {
    pub id: String,
    pub value: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterKind {
    Glob,
    MimeType,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FilterRule {
    pub kind: FilterKind,
    pub value: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FileFilter {
    pub id: String,
    pub name: String,
    pub rules: Vec<FilterRule>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestError {
    InvalidOptions,
    InvalidSelection,
    UnsupportedSelection,
    UnrepresentableUri,
}

impl Display for RequestError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidOptions => "the portal request contains invalid options",
            Self::InvalidSelection => "the selected result does not satisfy the request",
            Self::UnsupportedSelection => "the selected result is unsupported",
            Self::UnrepresentableUri => "a selected path cannot be represented as a file URI",
        };
        formatter.write_str(message)
    }
}

impl StdError for RequestError {}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestMode {
    OpenFile,
    SaveFile,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct RequestId(String);

impl RequestId {
    pub fn random() -> Result<Self, RandomError> {
        let mut bytes = [0_u8; 16];
        fill(&mut bytes)?;
        Ok(Self(
            bytes.iter().map(|byte| format!("{byte:02x}")).collect(),
        ))
    }

    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
    }

    pub fn from_hex(value: &str) -> Option<Self> {
        if value.len() != 32 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        Some(Self(value.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Serialize for RequestId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RequestId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct RequestIdVisitor;

        impl<'de> Visitor<'de> for RequestIdVisitor {
            type Value = RequestId;

            fn expecting(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
                formatter.write_str("a 32-character hexadecimal request ID")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: SerdeError,
            {
                if value.len() != 32 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(E::custom("request ID must be 32 hexadecimal characters"));
                }
                Ok(RequestId(value.to_ascii_lowercase()))
            }
        }

        deserializer.deserialize_str(RequestIdVisitor)
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestOptions {
    pub accept_label: Option<String>,
    pub modal: bool,
    pub multiple: bool,
    pub directory: bool,
    pub writable: bool,
    pub filters: Vec<FileFilter>,
    pub current_filter: Option<String>,
    pub choices: Vec<Choice>,
    pub current_folder: Option<LocalPath>,
    pub current_name: Option<String>,
    pub current_file: Option<LocalPath>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortalRequest {
    pub request_id: RequestId,
    pub app_id: String,
    pub parent_window: String,
    pub title: String,
    pub mode: RequestMode,
    pub options: RequestOptions,
}

pub struct RequestValidator;

impl RequestValidator {
    pub fn validate(request: &PortalRequest) -> Result<(), RequestError> {
        Self::validate_text(&request.app_id)?;
        Self::validate_text(&request.parent_window)?;
        Self::validate_text(&request.title)?;
        if let Some(label) = request.options.accept_label.as_deref() {
            Self::validate_text(label)?;
        }
        if request.options.filters.len() > MAX_FILTER_COUNT
            || request.options.choices.len() > MAX_CHOICE_COUNT
        {
            return Err(RequestError::InvalidOptions);
        }
        if request.mode == RequestMode::SaveFile
            && (request.options.multiple || request.options.directory || request.options.writable)
        {
            return Err(RequestError::UnsupportedSelection);
        }
        if request.mode == RequestMode::OpenFile
            && (request.options.current_name.is_some() || request.options.current_file.is_some())
        {
            return Err(RequestError::InvalidOptions);
        }
        if let Some(name) = request.options.current_name.as_deref() {
            if name.is_empty() {
                return Err(RequestError::InvalidOptions);
            }
            Self::validate_text(name)?;
        }
        Self::validate_path_option(request.options.current_folder.as_ref())?;
        Self::validate_path_option(request.options.current_file.as_ref())?;
        Self::validate_filters(
            &request.options.filters,
            request.options.current_filter.as_deref(),
        )?;
        Self::validate_choices(&request.options.choices)?;
        Ok(())
    }

    fn validate_text(value: &str) -> Result<(), RequestError> {
        if value.len() > MAX_REQUEST_TEXT_BYTES || value.contains('\0') {
            return Err(RequestError::InvalidOptions);
        }
        Ok(())
    }

    fn validate_path_option(path: Option<&LocalPath>) -> Result<(), RequestError> {
        if let Some(path) = path {
            if path.contains_nul() || path.as_bytes().len() > MAX_PATH_BYTES {
                return Err(RequestError::InvalidOptions);
            }
            if !path.as_path().is_absolute() {
                return Err(RequestError::InvalidOptions);
            }
        }
        Ok(())
    }

    fn validate_filters(
        filters: &[FileFilter],
        current_filter: Option<&str>,
    ) -> Result<(), RequestError> {
        let mut ids = HashSet::new();
        for filter in filters {
            Self::validate_text(&filter.id)?;
            Self::validate_text(&filter.name)?;
            if filter.id.is_empty() || !ids.insert(filter.id.as_str()) {
                return Err(RequestError::InvalidOptions);
            }
            for rule in &filter.rules {
                Self::validate_text(&rule.value)?;
                if rule.value.is_empty() {
                    return Err(RequestError::InvalidOptions);
                }
            }
        }
        if current_filter.is_some_and(|id| !ids.contains(id)) {
            return Err(RequestError::InvalidOptions);
        }
        Ok(())
    }

    fn validate_choices(choices: &[Choice]) -> Result<(), RequestError> {
        let mut ids = HashSet::new();
        for choice in choices {
            Self::validate_text(&choice.id)?;
            Self::validate_text(&choice.label)?;
            if choice.id.is_empty() || choice.options.is_empty() || !ids.insert(choice.id.as_str())
            {
                return Err(RequestError::InvalidOptions);
            }
            let mut option_ids = HashSet::new();
            for option in &choice.options {
                Self::validate_text(&option.id)?;
                Self::validate_text(&option.label)?;
                if option.id.is_empty() || !option_ids.insert(option.id.as_str()) {
                    return Err(RequestError::InvalidOptions);
                }
            }
            if choice
                .initial_selection
                .as_deref()
                .is_some_and(|id| !option_ids.contains(id))
            {
                return Err(RequestError::InvalidOptions);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{PortalRequest, RequestId, RequestMode, RequestOptions, RequestValidator};
    use crate::{
        Choice, ChoiceOption, FileFilter, FilterKind, FilterRule, LocalPath, RequestError,
    };

    fn request(mode: RequestMode) -> PortalRequest {
        PortalRequest {
            request_id: RequestId::from_bytes([3; 16]),
            app_id: "example.app".to_owned(),
            parent_window: String::new(),
            title: "Choose a file".to_owned(),
            mode,
            options: RequestOptions {
                accept_label: Some("Open".to_owned()),
                modal: false,
                multiple: false,
                directory: false,
                writable: false,
                filters: vec![FileFilter {
                    id: "text".to_owned(),
                    name: "Text files".to_owned(),
                    rules: vec![FilterRule {
                        kind: FilterKind::Glob,
                        value: "*.txt".to_owned(),
                    }],
                }],
                current_filter: Some("text".to_owned()),
                choices: vec![Choice {
                    id: "encoding".to_owned(),
                    label: "Encoding".to_owned(),
                    options: vec![ChoiceOption {
                        id: "utf8".to_owned(),
                        label: "UTF-8".to_owned(),
                    }],
                    initial_selection: Some("utf8".to_owned()),
                }],
                current_folder: Some(LocalPath::new("/tmp")),
                current_name: None,
                current_file: None,
            },
        }
    }

    #[test]
    fn valid_open_and_save_request_models_are_accepted() {
        assert!(RequestValidator::validate(&request(RequestMode::OpenFile)).is_ok());
        let mut save_request = request(RequestMode::SaveFile);
        save_request.options.current_name = Some("draft.txt".to_owned());
        assert!(RequestValidator::validate(&save_request).is_ok());
    }

    #[test]
    fn open_file_request_accepts_multiple_directory_options() {
        let mut directory_request = request(RequestMode::OpenFile);
        directory_request.options.directory = true;
        directory_request.options.multiple = true;

        assert_eq!(RequestValidator::validate(&directory_request), Ok(()));
    }

    #[test]
    fn save_requests_cannot_request_multiple_or_directory_selection() {
        let mut save_request = request(RequestMode::SaveFile);
        save_request.options.multiple = true;
        assert_eq!(
            RequestValidator::validate(&save_request),
            Err(RequestError::UnsupportedSelection)
        );
        save_request.options.multiple = false;
        save_request.options.directory = true;
        assert_eq!(
            RequestValidator::validate(&save_request),
            Err(RequestError::UnsupportedSelection)
        );
    }

    #[test]
    fn request_paths_must_be_absolute_and_nul_free() {
        let mut relative = request(RequestMode::OpenFile);
        relative.options.current_folder = Some(LocalPath::new("relative"));
        assert_eq!(
            RequestValidator::validate(&relative),
            Err(RequestError::InvalidOptions)
        );
        let mut nul_path = request(RequestMode::OpenFile);
        nul_path.options.current_folder = Some(LocalPath::from_bytes(vec![b'/', 0]));
        assert_eq!(
            RequestValidator::validate(&nul_path),
            Err(RequestError::InvalidOptions)
        );
    }

    #[test]
    fn filters_and_choices_are_checked_for_unique_ids_and_references() {
        let mut duplicated = request(RequestMode::OpenFile);
        duplicated
            .options
            .filters
            .push(duplicated.options.filters[0].clone());
        assert_eq!(
            RequestValidator::validate(&duplicated),
            Err(RequestError::InvalidOptions)
        );
        let mut bad_choice = request(RequestMode::OpenFile);
        bad_choice.options.choices[0].initial_selection = Some("missing".to_owned());
        assert_eq!(
            RequestValidator::validate(&bad_choice),
            Err(RequestError::InvalidOptions)
        );
    }
}
