use std::{
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use serde::Deserialize;

const DEFAULT_APP_IDENTIFIER: &str = "ai.antiburn.desktop";
const DEFAULT_DATABASE_FILENAME: &str = "antiburn.sqlite3";
const DEFAULT_BUSY_TIMEOUT_MS: u64 = 5_000;
const DEFAULT_SEARCH_LIMIT: u16 = 20;
pub(crate) const MAX_SEARCH_LIMIT: u16 = 100;
const DEFAULT_LOCAL_SEARCH_TIMEOUT_MS: u64 = 2_000;
const MAX_LOCAL_SEARCH_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_LOCAL_SEARCH_SQLITE_LENGTH_LIMIT_BYTES: i32 = 64 * 1024;
const MIN_LOCAL_SEARCH_SQLITE_LENGTH_LIMIT_BYTES: i32 = 4 * 1024;
const MAX_LOCAL_SEARCH_SQLITE_LENGTH_LIMIT_BYTES: i32 = 1024 * 1024;
const DEFAULT_PRICE_OUTLIER_MAX_SESSIONS: usize = 16;
const DEFAULT_PRICE_OUTLIER_MAX_AGE_HOURS: u64 = 72;
const DEFAULT_PRICE_OUTLIER_MINIMUM_PRICED_SESSIONS: usize = 8;
const DEFAULT_PRICE_OUTLIER_FLOOR_USD: f64 = 2.0;
const DEFAULT_PRICE_OUTLIER_MEDIAN_MULTIPLE: f64 = 3.0;

#[derive(Debug, Clone, Copy)]
pub struct PriceOutlierConfig {
    pub max_sessions: usize,
    pub max_age_hours: u64,
    pub minimum_priced_sessions: usize,
    pub floor_usd: f64,
    pub median_multiple: f64,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub data_root: Option<PathBuf>,
    pub app_identifier: String,
    pub database_filename: String,
    pub busy_timeout: Duration,
    pub search_limit: u16,
    /// Time budget for SQLite work in local session search.
    pub local_search_timeout: Duration,
    /// Maximum size of a SQLite string, blob, or row in local session search.
    pub local_search_sqlite_length_limit_bytes: i32,
    pub state_file: Option<PathBuf>,
    pub log_file: Option<PathBuf>,
    pub pricing_snapshot_path: Option<PathBuf>,
    pub price_outlier: PriceOutlierConfig,
    #[cfg(feature = "cloud")]
    pub cloud: Option<CloudConfig>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ConfigOverrides {
    data_root: Option<PathBuf>,
    app_identifier: Option<String>,
    database_filename: Option<String>,
    busy_timeout_ms: Option<u64>,
    search_limit: Option<u16>,
    local_search_timeout_ms: Option<u64>,
    local_search_sqlite_length_limit_bytes: Option<i32>,
    state_file: Option<PathBuf>,
    log_file: Option<PathBuf>,
    pricing_snapshot_path: Option<PathBuf>,
    price_outlier: Option<PriceOutlierOverrides>,
    #[cfg(feature = "cloud")]
    cloud: Option<CloudConfig>,
}

/// Select a workspace and request limits. The active device supplies the service and access.
#[cfg(feature = "cloud")]
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct CloudConfig {
    pub workspace_id: Option<uuid::Uuid>,
    pub connect_timeout_secs: u64,
    pub request_timeout_secs: u64,
}

#[cfg(feature = "cloud")]
impl Default for CloudConfig {
    fn default() -> Self {
        Self {
            workspace_id: None,
            connect_timeout_secs: 5,
            request_timeout_secs: 15,
        }
    }
}

#[cfg(feature = "cloud")]
impl CloudConfig {
    fn validate(&self) -> Result<(), String> {
        if self.workspace_id.is_some_and(|id| id.is_nil()) {
            return Err("cloud.workspace_id must not be nil".into());
        }
        for (field, value) in [
            ("cloud.connect_timeout_secs", self.connect_timeout_secs),
            ("cloud.request_timeout_secs", self.request_timeout_secs),
        ] {
            if !(1..=300).contains(&value) {
                return Err(format!("{field} must be between 1 and 300"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PriceOutlierOverrides {
    max_sessions: Option<usize>,
    max_age_hours: Option<u64>,
    minimum_priced_sessions: Option<usize>,
    floor_usd: Option<f64>,
    median_multiple: Option<f64>,
}

impl Config {
    /// Find the debug profile that owns this installed version. The executable
    /// lives under Desktop's actual data directory, even with a directory override.
    /// An uninstalled or release executable cannot supply debug defaults.
    pub(crate) async fn installed_debug() -> Result<Self, String> {
        let unavailable =
            "could not locate the Desktop debug profile; use CLI Repair or pass --config PATH";
        if !cfg!(all(unix, debug_assertions)) {
            return Err(unavailable.into());
        }
        let executable = std::env::current_exe().map_err(|_| unavailable)?;
        let executable = tokio::fs::canonicalize(executable)
            .await
            .map_err(|_| unavailable)?;
        let data = installed_cli_data(&executable).ok_or(unavailable)?;
        let app_identifier = data
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(unavailable)?;
        let data_root = data.parent().ok_or(unavailable)?.to_path_buf();
        Ok(Self {
            data_root: Some(data_root),
            app_identifier: app_identifier.into(),
            database_filename: "antiburn-debug.sqlite3".into(),
            state_file: Some(data.join("cli/terminal-state.json")),
            log_file: Some(data.join("cli/terminal-calls.log")),
            ..Self::defaults()
        })
    }

    pub async fn load(config_path: Option<&Path>) -> Result<Self, String> {
        let explicit_path = config_path.is_some();
        let default_path = (!explicit_path).then(default_config_path).flatten();
        let Some(config_path) = config_path.or(default_path.as_deref()) else {
            return Ok(Self::defaults());
        };

        let contents = match tokio::fs::read_to_string(config_path).await {
            Ok(contents) => contents,
            Err(error) if !explicit_path && error.kind() == ErrorKind::NotFound => {
                return Ok(Self::defaults());
            }
            Err(error) => {
                return Err(format!(
                    "could not read CLI config file {}: {error}",
                    config_path.display()
                ));
            }
        };

        let overrides: ConfigOverrides = serde_json::from_str(&contents).map_err(|error| {
            format!(
                "invalid CLI config file {} at line {}, column {}",
                config_path.display(),
                error.line(),
                error.column()
            )
        })?;
        Self::from_overrides(overrides)
    }

    pub(crate) fn defaults() -> Self {
        Self {
            data_root: None,
            app_identifier: DEFAULT_APP_IDENTIFIER.to_owned(),
            database_filename: DEFAULT_DATABASE_FILENAME.to_owned(),
            busy_timeout: Duration::from_millis(DEFAULT_BUSY_TIMEOUT_MS),
            search_limit: DEFAULT_SEARCH_LIMIT,
            local_search_timeout: Duration::from_millis(DEFAULT_LOCAL_SEARCH_TIMEOUT_MS),
            local_search_sqlite_length_limit_bytes: DEFAULT_LOCAL_SEARCH_SQLITE_LENGTH_LIMIT_BYTES,
            state_file: None,
            log_file: None,
            pricing_snapshot_path: None,
            #[cfg(feature = "cloud")]
            cloud: None,
            price_outlier: PriceOutlierConfig {
                max_sessions: DEFAULT_PRICE_OUTLIER_MAX_SESSIONS,
                max_age_hours: DEFAULT_PRICE_OUTLIER_MAX_AGE_HOURS,
                minimum_priced_sessions: DEFAULT_PRICE_OUTLIER_MINIMUM_PRICED_SESSIONS,
                floor_usd: DEFAULT_PRICE_OUTLIER_FLOOR_USD,
                median_multiple: DEFAULT_PRICE_OUTLIER_MEDIAN_MULTIPLE,
            },
        }
    }

    fn from_overrides(overrides: ConfigOverrides) -> Result<Self, String> {
        let mut config = Self::defaults();
        #[cfg(feature = "cloud")]
        {
            if let Some(cloud) = &overrides.cloud {
                cloud.validate()?;
            }
            config.cloud = overrides.cloud;
        }
        config.data_root = overrides.data_root;
        if let Some(app_identifier) = overrides.app_identifier {
            validate_path_component("app_identifier", &app_identifier)?;
            config.app_identifier = app_identifier;
        }
        if let Some(database_filename) = overrides.database_filename {
            validate_path_component("database_filename", &database_filename)?;
            config.database_filename = database_filename;
        }
        if let Some(busy_timeout_ms) = overrides.busy_timeout_ms {
            config.busy_timeout = Duration::from_millis(busy_timeout_ms);
        }
        if let Some(search_limit) = overrides.search_limit {
            if !(1..=MAX_SEARCH_LIMIT).contains(&search_limit) {
                return Err(format!(
                    "search_limit must be between 1 and {MAX_SEARCH_LIMIT}"
                ));
            }
            config.search_limit = search_limit;
        }
        if let Some(value) = overrides.local_search_timeout_ms {
            if !(1..=MAX_LOCAL_SEARCH_TIMEOUT_MS).contains(&value) {
                return Err(format!(
                    "local_search_timeout_ms must be between 1 and {MAX_LOCAL_SEARCH_TIMEOUT_MS}"
                ));
            }
            config.local_search_timeout = Duration::from_millis(value);
        }
        if let Some(value) = overrides.local_search_sqlite_length_limit_bytes {
            if !(MIN_LOCAL_SEARCH_SQLITE_LENGTH_LIMIT_BYTES
                ..=MAX_LOCAL_SEARCH_SQLITE_LENGTH_LIMIT_BYTES)
                .contains(&value)
            {
                return Err(format!(
                    "local_search_sqlite_length_limit_bytes must be between \
                     {MIN_LOCAL_SEARCH_SQLITE_LENGTH_LIMIT_BYTES} and \
                     {MAX_LOCAL_SEARCH_SQLITE_LENGTH_LIMIT_BYTES}"
                ));
            }
            config.local_search_sqlite_length_limit_bytes = value;
        }
        config.state_file = overrides.state_file;
        config.log_file = overrides.log_file;
        config.pricing_snapshot_path = overrides.pricing_snapshot_path;
        if let Some(price_outlier) = overrides.price_outlier {
            if let Some(value) = price_outlier.max_sessions {
                config.price_outlier.max_sessions = value;
            }
            if let Some(value) = price_outlier.max_age_hours {
                config.price_outlier.max_age_hours = value;
            }
            if let Some(value) = price_outlier.minimum_priced_sessions {
                config.price_outlier.minimum_priced_sessions = value;
            }
            if let Some(value) = price_outlier.floor_usd {
                config.price_outlier.floor_usd = value;
            }
            if let Some(value) = price_outlier.median_multiple {
                config.price_outlier.median_multiple = value;
            }
        }
        validate_price_outlier_config(config.price_outlier)?;
        Ok(config)
    }

    pub(crate) fn log_path(&self) -> Result<PathBuf, String> {
        self.log_file
            .clone()
            .or_else(|| dirs::data_local_dir().map(|root| root.join("antiburn/cli/calls.log")))
            .ok_or_else(|| "could not locate the platform data directory for CLI logs".to_owned())
    }

    pub(crate) fn state_path(&self) -> Result<PathBuf, String> {
        self.state_file
            .clone()
            .or_else(default_state_path)
            .ok_or_else(|| {
                "could not locate the platform config directory for CLI state".to_owned()
            })
    }
}

fn installed_cli_data(executable: &Path) -> Option<&Path> {
    let mut paths = executable.ancestors();
    if paths.next()?.file_name()? != "antiburn-cli" {
        return None;
    }
    let digest = paths.next()?.file_name()?.to_str()?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    if paths.next()?.file_name()? != "versions" || paths.next()?.file_name()? != "cli" {
        return None;
    }
    paths.next()
}

fn validate_price_outlier_config(config: PriceOutlierConfig) -> Result<(), String> {
    if config.max_sessions == 0 || i64::try_from(config.max_sessions).is_err() {
        return Err("price_outlier.max_sessions must fit a positive SQLite limit".to_owned());
    }
    if config.max_age_hours == 0 || config.max_age_hours > (i64::MAX as u64) / 3_600 {
        return Err("price_outlier.max_age_hours must fit a positive SQLite time range".to_owned());
    }
    if config.minimum_priced_sessions == 0 {
        return Err("price_outlier.minimum_priced_sessions must be greater than zero".to_owned());
    }
    if config.minimum_priced_sessions > config.max_sessions {
        return Err("price_outlier.minimum_priced_sessions cannot exceed max_sessions".to_owned());
    }
    if !config.floor_usd.is_finite() || config.floor_usd < 0.0 {
        return Err("price_outlier.floor_usd must be finite and non-negative".to_owned());
    }
    if !config.median_multiple.is_finite() || config.median_multiple <= 0.0 {
        return Err(
            "price_outlier.median_multiple must be finite and greater than zero".to_owned(),
        );
    }
    Ok(())
}

fn default_config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|directory| directory.join("antiburn").join("cli.json"))
}

fn default_state_path() -> Option<PathBuf> {
    dirs::config_dir().map(|directory| directory.join("antiburn").join("cli-state.json"))
}

fn validate_path_component(field: &str, value: &str) -> Result<(), String> {
    let mut components = Path::new(value).components();
    let is_one_normal_component =
        matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none();
    if !is_one_normal_component || value.contains('/') || value.contains('\\') {
        return Err(format!("{field} must be one path component"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use tempfile::tempdir;

    use super::Config;

    #[test]
    fn release_database_values_are_defaults() {
        let config = Config::defaults();
        assert_eq!(config.app_identifier, "ai.antiburn.desktop");
        assert_eq!(config.database_filename, "antiburn.sqlite3");
        assert_eq!(config.busy_timeout.as_millis(), 5_000);
        assert!(config.data_root.is_none());
        assert!(config.state_file.is_none());
        assert!(config.pricing_snapshot_path.is_none());
        assert_eq!(config.price_outlier.max_sessions, 16);
        assert_eq!(config.price_outlier.max_age_hours, 72);
        assert_eq!(config.price_outlier.minimum_priced_sessions, 8);
        assert_eq!(config.price_outlier.floor_usd, 2.0);
        assert_eq!(config.price_outlier.median_multiple, 3.0);
    }

    #[tokio::test]
    async fn missing_explicit_config_is_an_error() {
        let temp = tempdir().unwrap();
        let config = Config::load(Some(&temp.path().join("missing.json"))).await;
        assert!(config.is_err());
    }

    #[test]
    fn log_path_defaults_to_stable_data_and_accepts_an_override() {
        let mut config = Config::defaults();
        assert_eq!(
            config.log_path().unwrap(),
            dirs::data_local_dir()
                .unwrap()
                .join("antiburn/cli/calls.log")
        );
        config.log_file = Some(PathBuf::from("custom/calls.log"));
        assert_eq!(
            config.log_path().unwrap(),
            PathBuf::from("custom/calls.log")
        );
    }

    #[tokio::test]
    async fn config_file_overrides_release_values() {
        let temp = tempdir().unwrap();
        let path = temp.path().join("cli.json");
        fs::write(
            &path,
            r#"{
                "data_root": "/tmp/antiburn-data",
                "app_identifier": "ai.antiburn.desktop.debug",
                "database_filename": "antiburn-debug.sqlite3",
                "busy_timeout_ms": 12000,
                "state_file": "/tmp/antiburn-state.json",
                "log_file": "/tmp/antiburn-calls.log",
                "pricing_snapshot_path": "/tmp/model-pricing.json",
                "price_outlier": {
                    "max_sessions": 20,
                    "max_age_hours": 96,
                    "minimum_priced_sessions": 9,
                    "floor_usd": 3.0,
                    "median_multiple": 4.0
                }
            }"#,
        )
        .unwrap();

        let config = Config::load(Some(&path)).await.unwrap();
        assert_eq!(
            config.log_path().unwrap(),
            PathBuf::from("/tmp/antiburn-calls.log")
        );
        assert_eq!(
            config.data_root.as_ref().unwrap().clone(),
            PathBuf::from("/tmp/antiburn-data")
        );
        assert_eq!(config.app_identifier, "ai.antiburn.desktop.debug");
        assert_eq!(config.database_filename, "antiburn-debug.sqlite3");
        assert_eq!(config.busy_timeout.as_millis(), 12_000);
        assert_eq!(
            config.state_path().unwrap(),
            PathBuf::from("/tmp/antiburn-state.json")
        );
        assert_eq!(
            config.pricing_snapshot_path.as_deref(),
            Some(std::path::Path::new("/tmp/model-pricing.json"))
        );
        assert_eq!(config.price_outlier.max_sessions, 20);
        assert_eq!(config.price_outlier.max_age_hours, 96);
        assert_eq!(config.price_outlier.minimum_priced_sessions, 9);
        assert_eq!(config.price_outlier.floor_usd, 3.0);
        assert_eq!(config.price_outlier.median_multiple, 4.0);
    }

    #[tokio::test]
    async fn config_rejects_path_traversal_and_unknown_fields() {
        for contents in [
            r#"{"app_identifier":"../other"}"#,
            r#"{"database_filename":"folder/file.sqlite3"}"#,
            r#"{"price_outlier":{"max_sessions":0}}"#,
            r#"{"price_outlier":{"max_age_hours":3000000000000000}}"#,
            r#"{"price_outlier":{"minimum_priced_sessions":17}}"#,
            r#"{"price_outlier":{"floor_usd":-1}}"#,
            r#"{"price_outlier":{"median_multiple":0}}"#,
            r#"{"unexpected":true}"#,
        ] {
            let temp = tempdir().unwrap();
            let path = temp.path().join("cli.json");
            fs::write(&path, contents).unwrap();
            assert!(Config::load(Some(&path)).await.is_err());
        }
    }

    #[test]
    fn local_search_settings_use_existing_defaults_and_accept_bounds() {
        let defaults = Config::defaults();
        assert_eq!(defaults.local_search_timeout.as_millis(), 2_000);
        assert_eq!(defaults.local_search_sqlite_length_limit_bytes, 65_536);

        for (timeout_ms, length_limit_bytes) in [(1, 4_096), (30_000, 1_048_576)] {
            let overrides = serde_json::from_value(serde_json::json!({
                "local_search_timeout_ms": timeout_ms,
                "local_search_sqlite_length_limit_bytes": length_limit_bytes
            }))
            .unwrap();
            let config = Config::from_overrides(overrides).unwrap();
            assert_eq!(config.local_search_timeout.as_millis(), timeout_ms);
            assert_eq!(
                config.local_search_sqlite_length_limit_bytes,
                length_limit_bytes
            );
        }
    }

    #[test]
    fn local_search_settings_reject_values_outside_bounds() {
        for (field, value) in [
            ("local_search_timeout_ms", 0),
            ("local_search_timeout_ms", 30_001),
            ("local_search_sqlite_length_limit_bytes", 4_095),
            ("local_search_sqlite_length_limit_bytes", 1_048_577),
        ] {
            let overrides = serde_json::from_value(serde_json::json!({ (field): value })).unwrap();
            let error = Config::from_overrides(overrides).unwrap_err();
            assert!(error.starts_with(field), "{error}");
        }
    }
}
