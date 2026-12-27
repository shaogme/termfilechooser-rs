use std::{
    env,
    error::Error,
    fmt, fs,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use termfilechooser_routing_protocol::{ExecutorId, RequestOperation, RouteEntry, RouteTable};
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
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SessionChannelConfig {
    ipc_timeout_ms: u64,
    max_frame_bytes: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum InitialDirectory {
    Home,
    Current,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ChooserConfig {
    initial_directory: InitialDirectory,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutorConfig {
    id: String,
    display_name: String,
    sort_order: u32,
    command: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteConfig {
    operation: RequestOperation,
    executors: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionLocationConfig {
    id: String,
    launcher: Vec<String>,
    title_format: String,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PlacementConfig {
    default_location: String,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LimitsConfig {
    max_uri_count: usize,
    max_path_bytes: usize,
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    schema_version: u32,
    general: GeneralConfig,
    session_channel: SessionChannelConfig,
    chooser: ChooserConfig,
    limits: LimitsConfig,
    executors: Vec<ExecutorConfig>,
    routes: Vec<RouteConfig>,
    placement: PlacementConfig,
    execution_locations: Vec<ExecutionLocationConfig>,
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
            ConfigError::new(path, format!("could not parse configuration: {error}"))
        })?;
        config.validate(path)?;
        config.executors.sort_by_key(|executor| executor.sort_order);
        Ok(config)
    }

    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    pub fn log_level(&self) -> &str {
        &self.general.log_level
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
        self.session_channel.ipc_timeout_ms
    }

    pub fn max_frame_bytes(&self) -> usize {
        self.session_channel.max_frame_bytes
    }

    pub fn max_uri_count(&self) -> usize {
        self.limits.max_uri_count
    }

    pub fn max_path_bytes(&self) -> usize {
        self.limits.max_path_bytes
    }

    pub fn initial_directory(&self) -> InitialDirectory {
        self.chooser.initial_directory
    }

    pub fn executors(&self) -> &[ExecutorConfig] {
        &self.executors
    }

    pub fn routes(&self) -> RouteTable {
        RouteTable::new(self.routes.iter().map(|route| {
            let mut executors = route.executors.clone();
            executors.sort_by_key(|id| {
                self.executor(id)
                    .map(|executor| executor.sort_order)
                    .unwrap_or(u32::MAX)
            });
            RouteEntry {
                operation: route.operation,
                executor_ids: executors.into_iter().map(ExecutorId::new).collect(),
            }
        }))
    }

    pub fn executor(&self, id: &str) -> Option<&ExecutorConfig> {
        self.executors.iter().find(|executor| executor.id == id)
    }

    pub fn placement_id(&self) -> &str {
        &self.placement.default_location
    }

    pub fn execution_location(&self, id: &str) -> Option<&ExecutionLocationConfig> {
        self.execution_locations
            .iter()
            .find(|location| location.id == id)
    }

    pub fn execution_locations(&self) -> &[ExecutionLocationConfig] {
        &self.execution_locations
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
        if !(100..=120_000).contains(&self.session_channel.ipc_timeout_ms) {
            return Err(ConfigError::new(
                path,
                "session_channel.ipc_timeout_ms must be between 100 and 120000",
            ));
        }
        if !(1024..=16 * 1024 * 1024).contains(&self.session_channel.max_frame_bytes) {
            return Err(ConfigError::new(
                path,
                "session_channel.max_frame_bytes must be between 1024 and 16777216",
            ));
        }
        if self.executors.is_empty() {
            return Err(ConfigError::new(
                path,
                "executors must contain at least one [[executors]] entry",
            ));
        }
        if self.execution_locations.is_empty() {
            return Err(ConfigError::new(
                path,
                "execution_locations must contain at least one [[execution_locations]] entry",
            ));
        }
        self.validate_executors(path)?;
        self.validate_routes(path)?;
        self.validate_locations(path)?;
        if !matches!(
            self.chooser.initial_directory,
            InitialDirectory::Home | InitialDirectory::Current
        ) {
            return Err(ConfigError::new(
                path,
                "chooser.initial_directory is invalid",
            ));
        }
        if !(1..=4096).contains(&self.limits.max_uri_count) {
            return Err(ConfigError::new(
                path,
                "limits.max_uri_count must be between 1 and 4096",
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

    fn validate_executors(&self, path: &Path) -> Result<(), ConfigError> {
        let mut ids = Vec::with_capacity(self.executors.len());
        let mut sort_orders = Vec::with_capacity(self.executors.len());
        for (index, executor) in self.executors.iter().enumerate() {
            let field = |name: &str| format!("executors[{index}].{name}");
            if executor.id.is_empty()
                || !executor.id.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || byte == b'-'
                        || byte == b'_'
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
            let display_length = executor.display_name.chars().count();
            if display_length == 0
                || display_length > 80
                || executor.display_name.trim().is_empty()
                || executor.display_name.chars().any(char::is_control)
            {
                return Err(ConfigError::new(
                    path,
                    format!(
                        "{} must contain 1 to 80 non-control characters",
                        field("display_name")
                    ),
                ));
            }
            if executor.command.is_empty()
                || executor.command[0].is_empty()
                || executor
                    .command
                    .iter()
                    .any(|argument| argument.contains('\0'))
                || !Self::valid_placeholders(
                    &executor.command,
                    &["operation", "start_directory", "result_file"],
                )
                || !executor
                    .command
                    .iter()
                    .any(|argument| argument.contains("{result_file}"))
            {
                return Err(ConfigError::new(
                    path,
                    format!(
                        "{} must be a valid manager argv with {{result_file}}",
                        field("command")
                    ),
                ));
            }
            ids.push(executor.id.as_str());
            sort_orders.push(executor.sort_order);
        }
        ids.sort_unstable();
        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(ConfigError::new(path, "executors.id values must be unique"));
        }
        sort_orders.sort_unstable();
        if sort_orders.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(ConfigError::new(
                path,
                "executors.sort_order values must be unique",
            ));
        }
        Ok(())
    }

    fn validate_routes(&self, path: &Path) -> Result<(), ConfigError> {
        let mut operations = Vec::with_capacity(self.routes.len());
        for (index, route) in self.routes.iter().enumerate() {
            if route.executors.is_empty() {
                return Err(ConfigError::new(
                    path,
                    format!("routes[{index}].executors must not be empty"),
                ));
            }
            let mut route_ids = Vec::with_capacity(route.executors.len());
            for id in &route.executors {
                if self.executor(id).is_none() {
                    return Err(ConfigError::new(
                        path,
                        format!("routes[{index}] references unknown executor '{id}'"),
                    ));
                }
                route_ids.push(id.as_str());
            }
            route_ids.sort_unstable();
            if route_ids.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(ConfigError::new(
                    path,
                    format!("routes[{index}].executors contains duplicate IDs"),
                ));
            }
            operations.push(route.operation);
        }
        operations.sort_unstable();
        if operations.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(ConfigError::new(
                path,
                "routes.operation values must be unique",
            ));
        }
        Ok(())
    }

    fn validate_locations(&self, path: &Path) -> Result<(), ConfigError> {
        let mut ids = Vec::with_capacity(self.execution_locations.len());
        for (index, location) in self.execution_locations.iter().enumerate() {
            if location.id != "host" {
                return Err(ConfigError::new(
                    path,
                    format!("execution_locations[{index}].id is unsupported; expected 'host'"),
                ));
            }
            if location.launcher.is_empty()
                || location.launcher[0].is_empty()
                || !Self::valid_placeholders(
                    &location.launcher,
                    &["ui", "session_bootstrap", "title"],
                )
                || location
                    .launcher
                    .iter()
                    .any(|argument| argument.contains('\0'))
            {
                return Err(ConfigError::new(
                    path,
                    format!("execution_locations[{index}].launcher is invalid"),
                ));
            }
            if location.title_format.is_empty()
                || location.title_format.len() > 160
                || location.title_format.chars().any(char::is_control)
            {
                return Err(ConfigError::new(
                    path,
                    format!("execution_locations[{index}].title_format is invalid"),
                ));
            }
            ids.push(location.id.as_str());
        }
        if ids.len() != 1 || ids[0] != "host" {
            return Err(ConfigError::new(
                path,
                "execution_locations must define exactly one 'host' location",
            ));
        }
        if self
            .execution_location(&self.placement.default_location)
            .is_none()
        {
            return Err(ConfigError::new(
                path,
                "placement.default_location must name a configured execution location",
            ));
        }
        Ok(())
    }

    fn valid_placeholders(arguments: &[String], allowed: &[&str]) -> bool {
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
                let placeholder = &after_start[1..end];
                if !allowed.contains(&placeholder) {
                    return false;
                }
                remainder = &after_start[end + 1..];
            }
            !remainder.contains('}')
        })
    }
}

impl ExecutorConfig {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    pub fn command(&self) -> &[String] {
        &self.command
    }
}

impl ExecutionLocationConfig {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn launcher(&self) -> &[String] {
        &self.launcher
    }

    pub fn title_format(&self) -> &str {
        &self.title_format
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            general: GeneralConfig::default(),
            session_channel: SessionChannelConfig::default(),
            chooser: ChooserConfig::default(),
            limits: LimitsConfig::default(),
            executors: Vec::new(),
            routes: Vec::new(),
            placement: PlacementConfig::default(),
            execution_locations: Vec::new(),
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
        }
    }
}

impl Default for SessionChannelConfig {
    fn default() -> Self {
        Self {
            ipc_timeout_ms: 5_000,
            max_frame_bytes: 1_048_576,
        }
    }
}

impl Default for ChooserConfig {
    fn default() -> Self {
        Self {
            initial_directory: InitialDirectory::Home,
        }
    }
}

impl Default for PlacementConfig {
    fn default() -> Self {
        Self {
            default_location: "host".to_owned(),
        }
    }
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_uri_count: 256,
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

    use super::{Config, from_str};
    use termfilechooser_domain::RequestId;
    use termfilechooser_routing_protocol::{
        ExactOperationRouter, RequestOperation, RequestRouter, RouteDecision, RouteQuery,
    };

    fn configuration_path() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock should be after unix epoch")
            .as_nanos();
        temp_dir().join(format!("termfilechooser-config-{stamp}.toml"))
    }

    fn base_config() -> &'static str {
        "schema_version = 1\n\n[chooser]\ninitial_directory = \"home\"\n\n[placement]\ndefault_location = \"host\"\n\n[[execution_locations]]\nid = \"host\"\nlauncher = [\"xterm\", \"-title\", \"{title}\", \"-e\", \"{ui}\", \"--session-bootstrap\", \"{session_bootstrap}\"]\ntitle_format = \"Select a file\"\n\n[[executors]]\nid = \"files\"\ndisplay_name = \"Files\"\nsort_order = 10\ncommand = [\"chooser\", \"{operation}\", \"{start_directory}\", \"{result_file}\"]\n\n[[routes]]\noperation = \"open-file\"\nexecutors = [\"files\"]\n"
    }

    fn parsed_config(source: &str) -> Config {
        let mut config = from_str::<Config>(source).expect("configuration should parse");
        config
            .validate(Path::new("test.toml"))
            .expect("configuration should validate");
        config.executors.sort_by_key(|executor| executor.sort_order);
        config
    }

    #[test]
    fn checked_in_example_parses_and_compiles_exact_routes() {
        let path = configuration_path();
        fs::write(&path, include_str!("../../../data/config.toml.example"))
            .expect("example should be written");
        let config = Config::load_from(&path).expect("example should validate");
        fs::remove_file(path).expect("example copy should be removed");
        assert_eq!(config.log_level(), "info");
        let table = config.routes();
        let query = RouteQuery {
            request_id: RequestId::from_bytes([1; 16]),
            app_id: "test.app".to_owned(),
            operation: RequestOperation::OpenFile,
            hints: Vec::new(),
        };
        let RouteDecision::Matched { candidates, .. } = ExactOperationRouter.route(&query, &table)
        else {
            panic!("example must route open-file");
        };
        assert_eq!(candidates[0].as_str(), "primary");
        assert_eq!(candidates[1].as_str(), "secondary");
    }

    #[test]
    fn log_level_defaults_to_info_and_accepts_all_configured_values() {
        assert_eq!(Config::default().log_level(), "info");
        for level in ["error", "warn", "info", "debug", "trace"] {
            let source = include_str!("../../../data/config.toml.example")
                .replace("log_level = \"info\"", &format!("log_level = \"{level}\""));
            let config: Config = from_str(&source).expect("log level should parse");
            config
                .validate(Path::new("config.toml"))
                .expect("log level should validate");
            assert_eq!(config.log_level(), level);
        }
        let invalid_source = include_str!("../../../data/config.toml.example")
            .replace("log_level = \"info\"", "log_level = \"verbose\"");
        let invalid_config: Config =
            from_str(&invalid_source).expect("invalid level should remain syntactically valid");
        let error = invalid_config
            .validate(Path::new("config.toml"))
            .expect_err("invalid level should remain a configuration error");
        assert!(error.to_string().contains("general.log_level is invalid"));
    }

    #[test]
    fn rejects_old_configuration_sections_and_fields() {
        let old = "schema_version = 1\n[general]\nruntime_subdir = \"termfilechooser-rs\"\n[terminal]\nlauncher = [\"xterm\"]\n";
        assert!(from_str::<Config>(old).is_err());
    }

    #[test]
    fn route_miss_does_not_fall_back_to_another_operation() {
        let source = base_config().replace(
            "operation = \"open-file\"",
            "operation = \"open-directory\"",
        );
        let config = parsed_config(&source);
        let query = RouteQuery {
            request_id: RequestId::from_bytes([2; 16]),
            app_id: "test.app".to_owned(),
            operation: RequestOperation::OpenMultipleDirectories,
            hints: Vec::new(),
        };
        assert_eq!(
            ExactOperationRouter.route(&query, &config.routes()),
            RouteDecision::NoRoute {
                operation: RequestOperation::OpenMultipleDirectories,
            }
        );
    }

    #[test]
    fn rejects_unknown_or_ambiguous_routes_and_locations() {
        let unknown = base_config().replace("executors = [\"files\"]", "executors = [\"missing\"]");
        assert!(
            from_str::<Config>(&unknown)
                .expect("configuration should parse")
                .validate(Path::new("test.toml"))
                .is_err()
        );
        let unknown_location =
            base_config().replace("id = \"host\"\nlauncher", "id = \"remote\"\nlauncher");
        assert!(
            from_str::<Config>(&unknown_location)
                .expect("configuration should parse")
                .validate(Path::new("test.toml"))
                .is_err()
        );
        let unsupported = base_config().replace("{session_bootstrap}", "{session}");
        assert!(
            from_str::<Config>(&unsupported)
                .expect("configuration should parse")
                .validate(Path::new("test.toml"))
                .is_err()
        );
    }
}
