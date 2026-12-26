use std::{
    env,
    error::Error,
    fmt, fs,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use toml::from_str;

const CONFIG_DIRECTORY: &str = "termfilechooser-rs";
const CONFIG_FILE: &str = "config.toml";
const CONFIG_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct GeneralConfig {
    log_level: String,
    max_parallel_requests: usize,
    request_start_timeout_ms: u64,
    interaction_timeout_ms: u64,
    ipc_timeout_ms: u64,
    runtime_subdir: String,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TerminalConfig {
    launcher: Vec<String>,
    title_format: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "kebab-case")]
pub enum ManagerCapability {
    OpenFile,
    OpenMultipleFiles,
    OpenDirectory,
    OpenMultipleDirectories,
    SaveDirectory,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ChooserConfig {
    initial_directory: String,
    empty_selection: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerConfig {
    id: String,
    display_name: String,
    sort_order: u32,
    command: Vec<String>,
    capabilities: Vec<ManagerCapability>,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LimitsConfig {
    max_uri_count: usize,
    max_ipc_frame_bytes: usize,
    max_path_bytes: usize,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    schema_version: u32,
    general: GeneralConfig,
    terminal: TerminalConfig,
    chooser: ChooserConfig,
    managers: Vec<ManagerConfig>,
    limits: LimitsConfig,
}

#[derive(Debug)]
pub struct ConfigError {
    path: PathBuf,
    detail: String,
}

impl Config {
    pub fn load() -> Result<Self, ConfigError> {
        let path = Self::config_path()?;
        if !path.exists() {
            let config = Self::default();
            config.validate(&path)?;
            return Ok(config);
        }

        Self::load_from(path)
    }

    pub fn load_from(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let source = fs::read_to_string(path).map_err(|error| {
            ConfigError::new(path, format!("could not read configuration: {error}"))
        })?;
        let mut config: Self = from_str(&source).map_err(|error| {
            let detail = format!("could not parse configuration: {error}");
            ConfigError::new(path, detail)
        })?;
        config.validate(path)?;
        config.managers.sort_by_key(|manager| manager.sort_order);
        Ok(config)
    }

    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    pub fn max_parallel_requests(&self) -> usize {
        self.general.max_parallel_requests
    }

    pub fn request_start_timeout_ms(&self) -> u64 {
        self.general.request_start_timeout_ms
    }

    pub fn interaction_timeout_ms(&self) -> u64 {
        self.general.interaction_timeout_ms
    }

    pub fn ipc_timeout_ms(&self) -> u64 {
        self.general.ipc_timeout_ms
    }

    pub fn runtime_subdir(&self) -> &str {
        &self.general.runtime_subdir
    }

    pub fn max_ipc_frame_bytes(&self) -> usize {
        self.limits.max_ipc_frame_bytes
    }

    pub fn max_uri_count(&self) -> usize {
        self.limits.max_uri_count
    }

    pub fn max_path_bytes(&self) -> usize {
        self.limits.max_path_bytes
    }

    pub fn terminal_launcher(&self) -> &[String] {
        &self.terminal.launcher
    }

    pub fn terminal_title_format(&self) -> &str {
        &self.terminal.title_format
    }

    pub fn managers(&self) -> &[ManagerConfig] {
        &self.managers
    }

    pub fn initial_directory(&self) -> &str {
        &self.chooser.initial_directory
    }

    fn config_path() -> Result<PathBuf, ConfigError> {
        if let Some(directory) = env::var_os("XDG_CONFIG_HOME") {
            return Ok(PathBuf::from(directory)
                .join(CONFIG_DIRECTORY)
                .join(CONFIG_FILE));
        }

        let home = env::var_os("HOME").ok_or_else(|| {
            ConfigError::new(
                PathBuf::new(),
                "HOME is not set and XDG_CONFIG_HOME is unset",
            )
        })?;
        Ok(PathBuf::from(home)
            .join(".config")
            .join(CONFIG_DIRECTORY)
            .join(CONFIG_FILE))
    }

    fn validate(&self, path: &Path) -> Result<(), ConfigError> {
        if self.schema_version != CONFIG_SCHEMA_VERSION {
            return Err(ConfigError::new(
                path,
                format!(
                    "schema_version {} is unsupported; expected {}",
                    self.schema_version, CONFIG_SCHEMA_VERSION
                ),
            ));
        }
        if !matches!(
            self.general.log_level.as_str(),
            "error" | "warn" | "info" | "debug" | "trace"
        ) {
            return Err(ConfigError::new(path, "general.log_level is invalid"));
        }
        if !(1..=64).contains(&self.general.max_parallel_requests) {
            return Err(ConfigError::new(
                path,
                "general.max_parallel_requests must be between 1 and 64",
            ));
        }
        if !(100..=120_000).contains(&self.general.request_start_timeout_ms) {
            return Err(ConfigError::new(
                path,
                "general.request_start_timeout_ms must be between 100 and 120000",
            ));
        }
        if self.general.interaction_timeout_ms != 0
            && !(1_000..=86_400_000).contains(&self.general.interaction_timeout_ms)
        {
            return Err(ConfigError::new(
                path,
                "general.interaction_timeout_ms must be 0 or between 1000 and 86400000",
            ));
        }
        if !(100..=120_000).contains(&self.general.ipc_timeout_ms) {
            return Err(ConfigError::new(
                path,
                "general.ipc_timeout_ms must be between 100 and 120000",
            ));
        }
        if self.general.runtime_subdir.is_empty()
            || self.general.runtime_subdir.contains('\0')
            || self.general.runtime_subdir.contains('/')
            || self.general.runtime_subdir == "."
            || self.general.runtime_subdir == ".."
        {
            return Err(ConfigError::new(
                path,
                "general.runtime_subdir must be one non-empty path component",
            ));
        }
        if self.terminal.launcher.is_empty() || self.terminal.launcher[0].is_empty() {
            return Err(ConfigError::new(
                path,
                "terminal.launcher must contain an executable",
            ));
        }
        if !Self::valid_placeholders(&self.terminal.launcher) {
            return Err(ConfigError::new(
                path,
                "terminal.launcher contains an unsupported or incomplete placeholder",
            ));
        }
        if self.managers.is_empty() {
            return Err(ConfigError::new(
                path,
                "managers must contain at least one backend; configure one or more [[managers]] entries (see data/config.toml.example)",
            ));
        }
        let mut ids = Vec::with_capacity(self.managers.len());
        let mut sort_orders = Vec::with_capacity(self.managers.len());
        for (index, manager) in self.managers.iter().enumerate() {
            manager.validate(path, index)?;
            ids.push(manager.id.as_str());
            sort_orders.push(manager.sort_order);
        }
        ids.sort_unstable();
        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(ConfigError::new(path, "managers.id values must be unique"));
        }
        sort_orders.sort_unstable();
        if sort_orders.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(ConfigError::new(
                path,
                "managers.sort_order values must be unique",
            ));
        }
        if !matches!(self.chooser.initial_directory.as_str(), "home" | "current") {
            return Err(ConfigError::new(
                path,
                "chooser.initial_directory must be home or current",
            ));
        }
        if self.chooser.empty_selection != "cancel" {
            return Err(ConfigError::new(
                path,
                "chooser.empty_selection must be cancel",
            ));
        }
        if !(1..=4096).contains(&self.limits.max_uri_count) {
            return Err(ConfigError::new(
                path,
                "limits.max_uri_count must be between 1 and 4096",
            ));
        }
        if !(1024..=16 * 1024 * 1024).contains(&self.limits.max_ipc_frame_bytes) {
            return Err(ConfigError::new(
                path,
                "limits.max_ipc_frame_bytes must be between 1024 and 16777216",
            ));
        }
        if !(1..=1024 * 1024).contains(&self.limits.max_path_bytes) {
            return Err(ConfigError::new(
                path,
                "limits.max_path_bytes must be between 1 and 1048576",
            ));
        }
        Ok(())
    }

    fn valid_placeholders(arguments: &[String]) -> bool {
        arguments.iter().all(|argument| {
            let mut remainder = argument.as_str();
            while let Some(start) = remainder.find('{') {
                if remainder[..start].contains('}') {
                    return false;
                }
                let after_start = &remainder[start..];
                let Some(end) = after_start.find('}') else {
                    return false;
                };
                let placeholder = &after_start[..=end];
                if !matches!(placeholder, "{ui}" | "{session}" | "{title}") {
                    return false;
                }
                remainder = &after_start[end + 1..];
            }
            !remainder.contains('}')
        })
    }

    fn valid_manager_placeholders(arguments: &[String]) -> bool {
        let mut has_result_file = false;
        for argument in arguments {
            let mut remainder = argument.as_str();
            while let Some(start) = remainder.find('{') {
                if remainder[..start].contains('}') {
                    return false;
                }
                let after_start = &remainder[start..];
                let Some(end) = after_start.find('}') else {
                    return false;
                };
                let placeholder = &after_start[..=end];
                if !matches!(
                    placeholder,
                    "{operation}" | "{start_directory}" | "{result_file}"
                ) {
                    return false;
                }
                has_result_file |= placeholder == "{result_file}";
                remainder = &after_start[end + 1..];
            }
            if remainder.contains('}') {
                return false;
            }
        }
        has_result_file
    }
}

impl ManagerConfig {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn sort_order(&self) -> u32 {
        self.sort_order
    }

    pub fn command(&self) -> &[String] {
        &self.command
    }

    pub fn capabilities(&self) -> &[ManagerCapability] {
        &self.capabilities
    }

    fn validate(&self, path: &Path, index: usize) -> Result<(), ConfigError> {
        let field = |name: &str| format!("managers[{index}].{name}");
        if self.id.is_empty()
            || !self.id.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' || byte == b'_'
            })
        {
            return Err(ConfigError::new(
                path,
                format!(
                    "{} must use lowercase ASCII letters, digits, '-' or '_'",
                    field("id")
                ),
            ));
        }
        let display_length = self.display_name.chars().count();
        if display_length == 0
            || display_length > 80
            || self.display_name.trim().is_empty()
            || self.display_name.chars().any(char::is_control)
        {
            return Err(ConfigError::new(
                path,
                format!(
                    "{} must contain 1 to 80 non-control characters and not be blank",
                    field("display_name")
                ),
            ));
        }
        if self.command.is_empty()
            || self.command[0].is_empty()
            || self.command.iter().any(|argument| argument.contains('\0'))
        {
            return Err(ConfigError::new(
                path,
                format!(
                    "{} must be a non-empty argv array with a non-empty executable and no NUL bytes",
                    field("command")
                ),
            ));
        }
        if !Config::valid_manager_placeholders(&self.command) {
            return Err(ConfigError::new(
                path,
                format!(
                    "{} contains an unsupported or incomplete placeholder, or is missing {{result_file}}",
                    field("command")
                ),
            ));
        }
        if self.capabilities.is_empty() {
            return Err(ConfigError::new(
                path,
                format!(
                    "{} must contain at least one known capability",
                    field("capabilities")
                ),
            ));
        }
        let mut capabilities = self.capabilities.clone();
        capabilities.sort();
        capabilities.dedup();
        if capabilities.len() != self.capabilities.len() {
            return Err(ConfigError::new(
                path,
                format!(
                    "{} must not contain duplicate values",
                    field("capabilities")
                ),
            ));
        }
        if self
            .capabilities
            .contains(&ManagerCapability::OpenMultipleFiles)
            && !self.capabilities.contains(&ManagerCapability::OpenFile)
        {
            return Err(ConfigError::new(
                path,
                format!(
                    "{} open-multiple-files requires open-file",
                    field("capabilities")
                ),
            ));
        }
        if self
            .capabilities
            .contains(&ManagerCapability::OpenMultipleDirectories)
            && !self
                .capabilities
                .contains(&ManagerCapability::OpenDirectory)
        {
            return Err(ConfigError::new(
                path,
                format!(
                    "{} open-multiple-directories requires open-directory",
                    field("capabilities")
                ),
            ));
        }
        Ok(())
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            general: GeneralConfig::default(),
            terminal: TerminalConfig::default(),
            chooser: ChooserConfig::default(),
            managers: Vec::new(),
            limits: LimitsConfig::default(),
        }
    }
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            log_level: "info".to_owned(),
            max_parallel_requests: 4,
            request_start_timeout_ms: 10_000,
            interaction_timeout_ms: 0,
            ipc_timeout_ms: 5_000,
            runtime_subdir: "termfilechooser-rs".to_owned(),
        }
    }
}

impl Default for TerminalConfig {
    fn default() -> Self {
        Self {
            launcher: vec![
                "xterm".to_owned(),
                "-e".to_owned(),
                "{ui}".to_owned(),
                "--session".to_owned(),
                "{session}".to_owned(),
            ],
            title_format: "Select a file".to_owned(),
        }
    }
}

impl Default for ChooserConfig {
    fn default() -> Self {
        Self {
            initial_directory: "home".to_owned(),
            empty_selection: "cancel".to_owned(),
        }
    }
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_uri_count: 256,
            max_ipc_frame_bytes: 1_048_576,
            max_path_bytes: 4096,
        }
    }
}

impl ConfigError {
    fn new(path: impl AsRef<Path>, detail: impl Into<String>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
            detail: detail.into(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.as_os_str().is_empty() {
            return formatter.write_str(&self.detail);
        }
        write!(formatter, "{}: {}", self.path.display(), self.detail)
    }
}

impl Error for ConfigError {}

#[cfg(test)]
mod tests {
    use std::{
        env::temp_dir,
        fs,
        path::{Path, PathBuf},
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::{Config, ManagerCapability, from_str};

    fn configuration_path() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        temp_dir().join(format!("termfilechooser-config-{stamp}.toml"))
    }

    fn manager_block(id: &str, name: &str, order: u32, capabilities: &str) -> String {
        format!(
            "[[managers]]\nid = {id:?}\ndisplay_name = {name:?}\nsort_order = {order}\ncommand = [\"chooser\", \"{{result_file}}\"]\ncapabilities = [{capabilities}]\n"
        )
    }

    fn config_with_managers(managers: &str) -> String {
        format!("schema_version = 1\n{managers}")
    }

    fn validation_error(source: &str) -> String {
        from_str::<Config>(source)
            .expect("TOML should parse")
            .validate(Path::new("test.toml"))
            .expect_err("configuration should be rejected")
            .to_string()
    }

    #[test]
    fn parses_the_checked_in_configuration_example_in_sort_order() {
        let path = configuration_path();
        fs::write(&path, include_str!("../../../data/config.toml.example"))
            .expect("example should be written");
        let parsed = Config::load_from(&path).expect("example should validate");
        fs::remove_file(path).expect("example copy should be removed");
        assert_eq!(parsed.schema_version(), 1);
        assert_eq!(parsed.managers().len(), 2);
        assert_eq!(parsed.managers()[0].id(), "primary");
        assert_eq!(parsed.managers()[1].id(), "secondary");
        assert!(
            parsed.managers()[0]
                .capabilities()
                .contains(&ManagerCapability::OpenFile)
        );
        assert!(
            parsed.managers()[0]
                .capabilities()
                .contains(&ManagerCapability::SaveDirectory)
        );
    }

    #[test]
    fn orders_manager_entries_by_sort_order_instead_of_toml_position() {
        let entries = format!(
            "{}{}",
            manager_block("later", "Later", 20, "\"open-file\""),
            manager_block("earlier", "Earlier", 10, "\"open-file\"")
        );
        let path = configuration_path();
        fs::write(&path, config_with_managers(&entries)).expect("config should be written");
        let config = Config::load_from(&path).expect("config should validate");
        fs::remove_file(path).expect("config copy should be removed");
        assert_eq!(config.managers()[0].id(), "earlier");
        assert_eq!(config.managers()[1].id(), "later");
    }

    #[test]
    fn rejects_unknown_schema_versions() {
        let source = "schema_version = 2";
        let error = from_str::<Config>(source)
            .expect("TOML should parse")
            .validate(Path::new("test.toml"))
            .expect_err("schema v2 must be rejected");
        assert!(error.to_string().contains("expected 1"));
    }

    #[test]
    fn rejects_unknown_terminal_placeholders() {
        let source = "[terminal]\nlauncher = [\"xterm\", \"{unknown}\"]";
        let error = from_str::<Config>(source)
            .expect("TOML should parse")
            .validate(Path::new("test.toml"))
            .expect_err("unknown launcher placeholder must be rejected");
        assert!(
            error
                .to_string()
                .contains("unsupported or incomplete placeholder")
        );
    }

    #[test]
    fn defaults_represent_no_configured_manager_and_are_invalid() {
        let config = Config::default();
        let error = config
            .validate(Path::new("defaults"))
            .expect_err("an implicit manager must not be selected");
        assert!(error.to_string().contains("managers"));
    }

    #[test]
    fn rejects_missing_managers_and_reports_the_required_table() {
        let error = validation_error("schema_version = 1");
        assert!(error.contains("at least one backend"));
        assert!(error.contains("[[managers]]"));
    }

    #[test]
    fn rejects_unknown_and_incomplete_manager_placeholders() {
        for placeholder in [
            "{unknown}",
            "{intent}",
            "{multiple}",
            "{result_file",
            "result_file}",
        ] {
            let source = config_with_managers(&format!(
                "[[managers]]\nid = \"test\"\ndisplay_name = \"Test\"\nsort_order = 0\ncommand = [\"chooser\", \"{placeholder}\"]\ncapabilities = [\"open-file\"]"
            ));
            let error = from_str::<Config>(&source)
                .expect("TOML should parse")
                .validate(Path::new("test.toml"))
                .expect_err("invalid placeholder must be rejected");
            assert!(error.to_string().contains("managers[0].command"));
        }
    }

    #[test]
    fn rejects_unknown_capabilities_during_configuration_parse() {
        let source = config_with_managers(&manager_block(
            "test",
            "Test",
            0,
            "\"open-file\", \"open-anything\"",
        ));
        let error = from_str::<Config>(&source).expect_err("unknown capability must fail");
        assert!(error.to_string().contains("open-anything"));

        let legacy = config_with_managers(&manager_block(
            "test",
            "Test",
            0,
            "\"open-file\", \"open-multiple\"",
        ));
        let error = from_str::<Config>(&legacy).expect_err("legacy capability must fail");
        assert!(error.to_string().contains("open-multiple"));
    }

    #[test]
    fn parses_multiple_file_and_directory_capabilities_with_their_dependencies() {
        let entries = manager_block(
            "test",
            "Test",
            0,
            "\"open-file\", \"open-multiple-files\", \"open-directory\", \"open-multiple-directories\"",
        );
        let config = from_str::<Config>(&config_with_managers(&entries))
            .expect("new operation capabilities should parse");
        config
            .validate(Path::new("test.toml"))
            .expect("new operation capabilities should validate");
        assert!(
            config.managers()[0]
                .capabilities()
                .contains(&ManagerCapability::OpenMultipleFiles)
        );
        assert!(
            config.managers()[0]
                .capabilities()
                .contains(&ManagerCapability::OpenMultipleDirectories)
        );
    }

    #[test]
    fn missing_manager_error_includes_the_config_path_and_table_guidance() {
        let path = configuration_path();
        fs::write(&path, "schema_version = 1\n").expect("config should be written");
        let error = Config::load_from(&path).expect_err("missing manager must fail");
        fs::remove_file(&path).expect("config should be removed");
        let message = error.to_string();
        assert!(message.contains(&path.display().to_string()));
        assert!(message.contains("[[managers]]"));
    }

    #[test]
    fn rejects_duplicate_ids_sort_orders_and_capabilities() {
        let duplicate_id = format!(
            "{}{}",
            manager_block("same", "First", 10, "\"open-file\""),
            manager_block("same", "Second", 20, "\"open-file\"")
        );
        assert!(
            validation_error(&config_with_managers(&duplicate_id))
                .contains("id values must be unique")
        );

        let duplicate_sort = format!(
            "{}{}",
            manager_block("first", "First", 10, "\"open-file\""),
            manager_block("second", "Second", 10, "\"open-file\"")
        );
        assert!(
            validation_error(&config_with_managers(&duplicate_sort))
                .contains("sort_order values must be unique")
        );

        let duplicate_capability = manager_block("test", "Test", 0, "\"open-file\", \"open-file\"");
        assert!(
            validation_error(&config_with_managers(&duplicate_capability))
                .contains("duplicate values")
        );

        let missing_file = manager_block("test", "Test", 0, "\"open-multiple-files\"");
        assert!(
            validation_error(&config_with_managers(&missing_file)).contains("requires open-file")
        );

        let missing_directory = manager_block("test", "Test", 0, "\"open-multiple-directories\"");
        assert!(
            validation_error(&config_with_managers(&missing_directory))
                .contains("requires open-directory")
        );
    }

    #[test]
    fn rejects_blank_or_controlled_display_names_and_invalid_ids() {
        let blank_name = manager_block("test", "   ", 0, "\"open-file\"");
        assert!(validation_error(&config_with_managers(&blank_name)).contains("display_name"));

        let controlled_name = manager_block("test", "Bad\nName", 0, "\"open-file\"");
        assert!(validation_error(&config_with_managers(&controlled_name)).contains("display_name"));

        let invalid_id = manager_block("UPPER", "Test", 0, "\"open-file\"");
        assert!(validation_error(&config_with_managers(&invalid_id)).contains("lowercase ASCII"));
    }
}
