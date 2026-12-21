use std::fmt;
use std::path::{Path, PathBuf};

use ggclient_updater::{validate_repo, validate_update_url, UpdateSource};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::CoreError;
use crate::heartbeat::HeartbeatConfig;

pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\ggclient-agent";
pub const ENV_API_BASE_URL: &str = "GGDESK_API_BASE_URL";
pub const ENV_STATE_DIR: &str = "GGDESK_STATE_DIR";
pub const ENV_CONFIG_PATH: &str = "GGDESK_CONFIG";
pub const ENV_AUTO_UPDATE: &str = "GGCLIENT_AUTO_UPDATE";
pub const ENV_UPDATE_INTERVAL_S: &str = "GGCLIENT_UPDATE_INTERVAL_S";
pub const ENV_UPDATE_URL: &str = "GGCLIENT_UPDATE_URL";
pub const ENV_UPDATE_REPO: &str = "GGCLIENT_UPDATE_REPO";
pub const ENV_GITHUB_TOKEN: &str = "GGCLIENT_GITHUB_TOKEN";
pub const DEFAULT_UPDATE_INTERVAL_S: u64 = 86_400;
pub const MIN_UPDATE_INTERVAL_S: u64 = 3_600;
pub const INITIAL_UPDATE_DELAY_S: u64 = 60;

/// Non-secret agent configuration loaded from `agent.toml` plus environment
/// overrides (`GGDESK_API_BASE_URL`, `GGDESK_STATE_DIR`, and `GGCLIENT_*`
/// update settings). Secrets are never part of this structure; the GitHub
/// update token is supplied only through `GGCLIENT_GITHUB_TOKEN` and is
/// redacted from `Debug` output along with update URL/repository values.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub api_base_url: String,
    pub state_dir: Option<PathBuf>,
    pub heartbeat_interval_s: u64,
    pub sync_interval_s: u64,
    pub min_backoff_s: u64,
    pub max_backoff_s: u64,
    pub credential_invalid_backoff_s: u64,
    pub jitter_fraction: f64,
    pub log_max_files: usize,
    pub pipe_name: Option<String>,
    pub kiosk_sid: Option<String>,
    pub kiosk_exe: Option<String>,
    pub auto_update: bool,
    pub update_interval_s: u64,
    pub update_url: Option<String>,
    pub update_repo: Option<String>,
    #[serde(skip)]
    pub github_token: Option<String>,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("api_base_url", &self.api_base_url)
            .field("state_dir", &self.state_dir)
            .field("heartbeat_interval_s", &self.heartbeat_interval_s)
            .field("sync_interval_s", &self.sync_interval_s)
            .field("min_backoff_s", &self.min_backoff_s)
            .field("max_backoff_s", &self.max_backoff_s)
            .field(
                "credential_invalid_backoff_s",
                &self.credential_invalid_backoff_s,
            )
            .field("jitter_fraction", &self.jitter_fraction)
            .field("log_max_files", &self.log_max_files)
            .field("pipe_name", &self.pipe_name)
            .field("kiosk_sid", &self.kiosk_sid)
            .field("kiosk_exe", &self.kiosk_exe)
            .field("auto_update", &self.auto_update)
            .field("update_interval_s", &self.update_interval_s)
            .field(
                "update_url",
                &self.update_url.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "update_repo",
                &self.update_repo.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "github_token",
                &self.github_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api_base_url: String::new(),
            state_dir: None,
            heartbeat_interval_s: 30,
            sync_interval_s: 30,
            min_backoff_s: 1,
            max_backoff_s: 60,
            credential_invalid_backoff_s: 300,
            jitter_fraction: 0.2,
            log_max_files: 7,
            pipe_name: None,
            kiosk_sid: None,
            kiosk_exe: None,
            auto_update: true,
            update_interval_s: DEFAULT_UPDATE_INTERVAL_S,
            update_url: None,
            update_repo: None,
            github_token: None,
        }
    }
}

impl Config {
    /// Default state directory: `%ProgramData%\GGClient` on Windows, `./state`
    /// on development hosts.
    pub fn default_state_dir() -> PathBuf {
        #[cfg(windows)]
        {
            match std::env::var_os("ProgramData") {
                Some(program_data) => PathBuf::from(program_data).join("GGClient"),
                None => PathBuf::from(r"C:\ProgramData\GGClient"),
            }
        }
        #[cfg(not(windows))]
        {
            PathBuf::from("./state")
        }
    }

    /// Default config path: `GGDESK_CONFIG` if set, else `./agent.toml` if it
    /// exists, else on Windows `%ProgramData%\GGClient\agent.toml`, else
    /// `./agent.toml`.
    pub fn default_config_path() -> PathBuf {
        if let Some(path) = std::env::var_os(ENV_CONFIG_PATH) {
            if !path.is_empty() {
                return PathBuf::from(path);
            }
        }
        let cwd = PathBuf::from("agent.toml");
        if cwd.exists() {
            return cwd;
        }
        #[cfg(windows)]
        {
            Self::default_state_dir().join("agent.toml")
        }
        #[cfg(not(windows))]
        {
            cwd
        }
    }

    /// Loads config from `path` (missing file = defaults) with process
    /// environment overrides, then validates and normalizes it.
    pub fn load(path: &Path) -> Result<Self, CoreError> {
        Self::load_with_env(path, |key| std::env::var(key).ok())
    }

    /// Testable loader: `env` supplies overrides. Missing config file is
    /// treated as an empty TOML document.
    pub fn load_with_env<F>(path: &Path, env: F) -> Result<Self, CoreError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => {
                return Err(CoreError::Config(format!(
                    "cannot read config {}: {err}",
                    path.display()
                )))
            }
        };
        let mut config = Self::from_toml_str(&text)?;
        if let Some(value) = env(ENV_API_BASE_URL) {
            config.api_base_url = value;
        }
        if let Some(value) = env(ENV_STATE_DIR) {
            if !value.trim().is_empty() {
                config.state_dir = Some(PathBuf::from(value));
            }
        }
        if let Some(value) = env(ENV_AUTO_UPDATE) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                config.auto_update = parse_bool_env(ENV_AUTO_UPDATE, trimmed)?;
            }
        }
        if let Some(value) = env(ENV_UPDATE_INTERVAL_S) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                config.update_interval_s = trimmed.parse::<u64>().map_err(|_| {
                    CoreError::Config(format!(
                        "{ENV_UPDATE_INTERVAL_S} must be an integer number of seconds"
                    ))
                })?;
            }
        }
        if let Some(value) = env(ENV_UPDATE_URL) {
            let trimmed = value.trim();
            config.update_url = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(value) = env(ENV_UPDATE_REPO) {
            let trimmed = value.trim();
            config.update_repo = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Some(value) = env(ENV_GITHUB_TOKEN) {
            let trimmed = value.trim();
            config.github_token = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        config.normalize_and_validate()?;
        Ok(config)
    }

    pub fn from_toml_str(text: &str) -> Result<Self, CoreError> {
        if text.trim().is_empty() {
            return Ok(Self::default());
        }
        toml::from_str::<Config>(text)
            .map_err(|err| CoreError::Config(format!("invalid agent.toml: {err}")))
    }

    /// Normalizes the API base URL and update settings, clamps the update
    /// interval to at least 3600 seconds, and validates every field.
    pub fn normalize_and_validate(&mut self) -> Result<(), CoreError> {
        self.api_base_url = self.api_base_url.trim().trim_end_matches('/').to_string();
        if self.update_interval_s < MIN_UPDATE_INTERVAL_S {
            self.update_interval_s = MIN_UPDATE_INTERVAL_S;
        }
        if let Some(url) = &self.update_url {
            self.update_url = Some(url.trim().to_string());
        }
        if let Some(repo) = &self.update_repo {
            self.update_repo = Some(repo.trim().to_string());
        }
        if let Some(token) = &self.github_token {
            self.github_token = Some(token.trim().to_string());
        }
        self.validate()
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        let trimmed = self.api_base_url.trim().trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(CoreError::Config(
                "api_base_url (or GGDESK_API_BASE_URL) is required".into(),
            ));
        }
        let url = Url::parse(trimmed)
            .map_err(|err| CoreError::Config(format!("api_base_url is not a valid URL: {err}")))?;
        if url.scheme() != "http" && url.scheme() != "https" {
            return Err(CoreError::Config(
                "api_base_url must use http or https".into(),
            ));
        }
        if url.host_str().is_none() {
            return Err(CoreError::Config("api_base_url must include a host".into()));
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(CoreError::Config(
                "api_base_url must not contain credentials".into(),
            ));
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(CoreError::Config(
                "api_base_url must not contain a query string or fragment".into(),
            ));
        }
        if url.path() != "/" && url.path() != "/api/v1" {
            return Err(CoreError::Config(
                "api_base_url path must be empty or /api/v1".into(),
            ));
        }

        for (name, value) in [
            ("heartbeat_interval_s", self.heartbeat_interval_s),
            ("sync_interval_s", self.sync_interval_s),
        ] {
            if !(1..=3600).contains(&value) {
                return Err(CoreError::Config(format!(
                    "{name} must be between 1 and 3600 seconds"
                )));
            }
        }
        if !(1..=3600).contains(&self.min_backoff_s) {
            return Err(CoreError::Config(
                "min_backoff_s must be between 1 and 3600 seconds".into(),
            ));
        }
        if self.max_backoff_s < self.min_backoff_s || self.max_backoff_s > 3600 {
            return Err(CoreError::Config(
                "max_backoff_s must be >= min_backoff_s and <= 3600 seconds".into(),
            ));
        }
        if !(1..=86_400).contains(&self.credential_invalid_backoff_s) {
            return Err(CoreError::Config(
                "credential_invalid_backoff_s must be between 1 and 86400 seconds".into(),
            ));
        }
        if !self.jitter_fraction.is_finite() || !(0.0..=0.5).contains(&self.jitter_fraction) {
            return Err(CoreError::Config(
                "jitter_fraction must be between 0.0 and 0.5".into(),
            ));
        }
        if self.log_max_files == 0 || self.log_max_files > 365 {
            return Err(CoreError::Config(
                "log_max_files must be between 1 and 365".into(),
            ));
        }
        if let Some(pipe) = &self.pipe_name {
            if !pipe.starts_with(r"\\.\pipe\") || pipe.len() <= r"\\.\pipe\".len() {
                return Err(CoreError::Config(
                    "pipe_name must look like \\\\.\\pipe\\<name>".into(),
                ));
            }
            if pipe.chars().any(|c| c.is_control()) {
                return Err(CoreError::Config(
                    "pipe_name must not contain control characters".into(),
                ));
            }
        }
        if let Some(sid) = &self.kiosk_sid {
            if sid.trim().is_empty() {
                return Err(CoreError::Config(
                    "kiosk_sid must not be empty when set".into(),
                ));
            }
        }
        if let Some(exe) = &self.kiosk_exe {
            if exe.trim().is_empty() {
                return Err(CoreError::Config(
                    "kiosk_exe must not be empty when set".into(),
                ));
            }
        }
        if let Some(state_dir) = &self.state_dir {
            if state_dir.as_os_str().is_empty() {
                return Err(CoreError::Config("state_dir must not be empty".into()));
            }
        }
        if let Some(url) = &self.update_url {
            if url.trim().is_empty() {
                return Err(CoreError::Config(
                    "update_url must not be empty when set".into(),
                ));
            }
            validate_update_url(url)
                .map_err(|err| CoreError::Config(format!("update_url is invalid: {err}")))?;
        }
        if let Some(repo) = &self.update_repo {
            if repo.trim().is_empty() {
                return Err(CoreError::Config(
                    "update_repo must not be empty when set".into(),
                ));
            }
            validate_repo(repo)
                .map_err(|err| CoreError::Config(format!("update_repo is invalid: {err}")))?;
        }
        if let Some(token) = &self.github_token {
            if token.trim().is_empty() {
                return Err(CoreError::Config(
                    "github_token must not be empty when set".into(),
                ));
            }
            if token
                .chars()
                .any(|c| c.is_control() || c.is_ascii_whitespace())
            {
                return Err(CoreError::Config(
                    "github_token must not contain whitespace or control characters".into(),
                ));
            }
        }
        Ok(())
    }

    pub fn state_dir(&self) -> PathBuf {
        self.state_dir
            .clone()
            .unwrap_or_else(Self::default_state_dir)
    }

    pub fn pipe_name(&self) -> String {
        self.pipe_name
            .clone()
            .unwrap_or_else(|| DEFAULT_PIPE_NAME.to_string())
    }

    pub fn heartbeat_config(&self) -> HeartbeatConfig {
        HeartbeatConfig {
            interval: std::time::Duration::from_secs(self.heartbeat_interval_s),
            min_backoff: std::time::Duration::from_secs(self.min_backoff_s),
            max_backoff: std::time::Duration::from_secs(self.max_backoff_s),
            credential_invalid_backoff: std::time::Duration::from_secs(
                self.credential_invalid_backoff_s,
            ),
            jitter_fraction: self.jitter_fraction,
        }
    }

    pub fn sync_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.sync_interval_s)
    }

    pub fn credential_invalid_backoff(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.credential_invalid_backoff_s)
    }

    pub fn update_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.update_interval_s)
    }

    /// Builds the update source selected by configuration: custom manifest URL
    /// when set, otherwise GitHub Releases (stable channel) with optional repo
    /// override and bearer token.
    pub fn update_source(&self) -> Result<UpdateSource, CoreError> {
        if let Some(url) = &self.update_url {
            UpdateSource::custom(url)
                .map_err(|err| CoreError::Config(format!("update_url is invalid: {err}")))
        } else {
            UpdateSource::github(self.update_repo.as_deref(), self.github_token.as_deref())
                .map_err(|err| CoreError::Config(format!("update_repo is invalid: {err}")))
        }
    }

    /// Convenience constructor for tests and dev consoles.
    pub fn minimal(api_base_url: &str, state_dir: PathBuf) -> Result<Self, CoreError> {
        let mut config = Self {
            api_base_url: api_base_url.to_string(),
            state_dir: Some(state_dir),
            ..Default::default()
        };
        config.normalize_and_validate()?;
        Ok(config)
    }
}

fn parse_bool_env(name: &str, value: &str) -> Result<bool, CoreError> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(CoreError::Config(format!("{name} must be true or false"))),
    }
}
