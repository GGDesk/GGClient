//! Authenticated local IPC protocol for GGClient Agent.
//!
//! Framing is a 4-byte little-endian length prefix followed by UTF-8 JSON,
//! capped at 64 KiB per frame. Exposes `ping`, `get_status`, cached `list_games`,
//! `launch_game`, the kiosk first-run setup methods, the kiosk prompt
//! update-check trigger, the audited staff lockdown methods and the super
//! admin maintenance unlock; every other method is rejected with
//! `unsupported_method`.
//! New setup requests are validated here before any handler or OS call runs.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::watch;
use uuid::Uuid;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_FRAME_BYTES: usize = 64 * 1024;
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
pub const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_ADMIN_PIPE_NAME: &str = r"\\.\pipe\ggclient-agent-admin";
pub const CLIENT_KIND_KIOSK: &str = "kiosk";
pub const CLIENT_KIND_ADMIN: &str = "admin";

pub mod dispatch;
pub mod framing;
#[cfg(unix)]
pub mod unix;
#[cfg(windows)]
pub mod windows_pipe;

pub use dispatch::{
    dispatch_request, dispatch_request_async, handle_request_value, IpcHandler, JournalSink,
    MemoryJournal, MethodKind, NoopJournal,
};
pub use framing::{decode_frame, encode_frame, read_frame, write_frame, FrameError};

/// Cooperative cancellation signal shared by loops and servers.
#[derive(Clone)]
pub struct ShutdownSignal {
    rx: watch::Receiver<bool>,
}

pub struct ShutdownController {
    tx: watch::Sender<bool>,
}

impl ShutdownController {
    pub fn new() -> (Self, ShutdownSignal) {
        let (tx, rx) = watch::channel(false);
        (Self { tx }, ShutdownSignal { rx })
    }

    pub fn shutdown(&self) {
        let _ = self.tx.send(true);
    }
}

impl Default for ShutdownController {
    fn default() -> Self {
        Self::new().0
    }
}

impl ShutdownSignal {
    pub fn is_shutdown(&self) -> bool {
        *self.rx.borrow()
    }

    /// Resolves when shutdown is requested or the controller is dropped.
    pub async fn cancelled(&mut self) {
        if *self.rx.borrow() {
            return;
        }
        while self.rx.changed().await.is_ok() {
            if *self.rx.borrow() {
                return;
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Request {
    pub id: String,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Response {
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<IpcError>,
}

impl Response {
    pub fn success(id: impl Into<String>, result: Value) -> Self {
        Self {
            id: id.into(),
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    pub fn error(id: impl Into<String>, error: IpcError) -> Self {
        Self {
            id: id.into(),
            ok: false,
            result: None,
            error: Some(error),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IpcError {
    pub code: String,
    pub message: String,
}

impl IpcError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new("invalid_request", message)
    }

    pub fn unauthorized_client(message: impl Into<String>) -> Self {
        Self::new("unauthorized_client", message)
    }

    pub fn unsupported_method(method: &str) -> Self {
        Self::new(
            "unsupported_method",
            format!("Method '{method}' is not supported in Phase 1"),
        )
    }

    pub fn agent_not_ready(message: impl Into<String>) -> Self {
        Self::new("agent_not_ready", message)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub protocol: u32,
    pub client_kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Welcome {
    pub protocol: u32,
    pub session_id: String,
    pub agent_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct EmptyParams {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PingResult {
    pub agent_version: String,
    pub pc_id: Option<String>,
    pub enrolment: String,
    pub api_reachable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GetStatusResult {
    pub pc_id: String,
    pub tenant_id: String,
    pub branch_id: String,
    pub pc_name: String,
    pub pc_status: Option<String>,
    pub last_heartbeat_server_time: Option<String>,
    pub next_heartbeat_in_s: u64,
    pub api_reachable: bool,
    pub games_cached: i64,
    pub pending_commands: i64,
    /// Café/workspace display name (tenant name; `GGDesk Station` when unknown).
    pub workspace_name: String,
    /// True while first-run setup has not been completed yet.
    pub needs_setup: bool,
    /// Persisted setup-completed flag (idempotent once true).
    pub setup_completed: bool,
}

/// Health of a cached game installation as exposed over IPC. The kiosk never
/// sees filesystem paths or validation details.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum GameHealth {
    #[default]
    Unknown,
    Valid,
    Missing,
    InvalidPath,
}

/// Safe subset of a cached game assignment. Never includes executable paths,
/// launch arguments or working directories.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameSummary {
    pub game_id: String,
    pub installation_id: String,
    pub name: String,
    pub artwork_url: Option<String>,
    pub description: Option<String>,
    pub enabled: bool,
    pub health: GameHealth,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct ListGamesResult {
    pub games: Vec<GameSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LaunchGameParams {
    pub game_id: String,
    pub installation_id: String,
}

impl LaunchGameParams {
    /// Rejects blank, overly long or path-like identifiers before any handler
    /// runs. Error messages never echo the supplied value.
    pub fn validate(&self) -> Result<(), IpcError> {
        validate_launch_identifier(&self.game_id, "game_id")?;
        validate_launch_identifier(&self.installation_id, "installation_id")
    }
}

fn validate_launch_identifier(value: &str, field: &str) -> Result<(), IpcError> {
    if value.is_empty() {
        return Err(IpcError::invalid_request(format!(
            "invalid {field}: must not be empty"
        )));
    }
    if value.chars().count() > 128 {
        return Err(IpcError::invalid_request(format!(
            "invalid {field}: must be at most 128 characters"
        )));
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(IpcError::invalid_request(format!(
            "invalid {field}: must not contain whitespace or control characters"
        )));
    }
    if value.contains('/') || value.contains('\\') || value.contains("..") {
        return Err(IpcError::invalid_request(format!(
            "invalid {field}: must not contain path separators or '..'"
        )));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaunchGameResult {
    pub launched: bool,
    pub game_id: String,
}

// ---- First-run setup DTOs (kiosk-safe) ----

/// Maximum executable path length accepted by first-run setup.
pub const MAX_SETUP_PATH_LEN: usize = 512;
/// Maximum launch args length accepted by first-run setup.
pub const MAX_SETUP_ARGS_LEN: usize = 1024;
/// Maximum workspace slug length accepted by setup connect.
pub const MAX_WORKSPACE_SLUG_LEN: usize = 100;

/// Cached workspace identity exposed to the kiosk during setup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SetupWorkspaceInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// Safe game card shown by the setup wizard and the kiosk library. Never
/// carries executable paths, working directories or launch arguments; only
/// whether a path has been added and where it came from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SetupGame {
    pub game_id: String,
    pub installation_id: String,
    pub name: String,
    pub artwork_url: Option<String>,
    pub description: Option<String>,
    pub enabled: bool,
    pub path_added: bool,
    pub path_source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SetupStateResult {
    pub needs_setup: bool,
    pub workspace: Option<SetupWorkspaceInfo>,
    pub games: Vec<SetupGame>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SetupGamesResult {
    pub games: Vec<SetupGame>,
}

/// Credentials submitted by the kiosk to connect a workspace. Supply exactly
/// one of `device_token` (legacy fallback) or `pairing_code`. `Debug` never
/// prints either secret.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SetupConnectParams {
    pub workspace_slug: String,
    #[serde(default)]
    pub device_token: Option<String>,
    #[serde(default)]
    pub pairing_code: Option<String>,
}

impl std::fmt::Debug for SetupConnectParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupConnectParams")
            .field("workspace_slug", &self.workspace_slug)
            .field(
                "device_token",
                &self.device_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "pairing_code",
                &self.pairing_code.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl SetupConnectParams {
    pub fn validate(&self) -> Result<(), IpcError> {
        let slug = self.workspace_slug.trim();
        if slug.is_empty() || slug.chars().count() > MAX_WORKSPACE_SLUG_LEN {
            return Err(IpcError::invalid_request(
                "invalid workspace_slug: must be 1..=100 characters",
            ));
        }
        let bytes = slug.as_bytes();
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            || !bytes.first().is_some_and(|b| b.is_ascii_alphanumeric())
        {
            return Err(IpcError::invalid_request(
                "invalid workspace_slug: use letters, numbers, hyphens, underscores or dots",
            ));
        }
        match (&self.device_token, &self.pairing_code) {
            (Some(token), None) => {
                let token = token.trim();
                if token.is_empty() || token.len() > 4096 {
                    return Err(IpcError::invalid_request(
                        "invalid device_token: must be 1..=4096 characters",
                    ));
                }
                if token.chars().any(|c| c.is_control()) {
                    return Err(IpcError::invalid_request(
                        "invalid device_token: must not contain control characters",
                    ));
                }
                Ok(())
            }
            (None, Some(code)) => {
                if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(IpcError::invalid_request(
                        "invalid pairing_code: must be exactly 6 ASCII digits",
                    ));
                }
                Ok(())
            }
            (Some(_), Some(_)) => Err(IpcError::invalid_request(
                "supply exactly one of device_token or pairing_code",
            )),
            (None, None) => Err(IpcError::invalid_request(
                "supply exactly one of device_token or pairing_code",
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SetupConnectedWorkspace {
    pub name: String,
    pub slug: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SetupConnectResult {
    pub connected: bool,
    pub workspace: SetupConnectedWorkspace,
    pub station_name: String,
}

/// Validates an absolute executable or directory path for first-run setup.
/// Accepts Windows drive paths, UNC paths and POSIX absolute paths (for dev).
/// Error messages never echo the supplied path.
pub fn validate_setup_path(value: &str, field: &str, require_file: bool) -> Result<(), String> {
    let v = value.trim();
    if v.is_empty() || v.len() > MAX_SETUP_PATH_LEN {
        return Err(format!(
            "invalid {field}: must be 1..={MAX_SETUP_PATH_LEN} characters"
        ));
    }
    if v.chars().any(|c| c.is_control() || c == '\0') {
        return Err(format!(
            "invalid {field}: must not contain control characters"
        ));
    }
    let bytes = v.as_bytes();
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let unc_absolute = v.starts_with(r"\\") && v.len() > 2;
    let posix_absolute = v.starts_with('/');
    if !(drive_absolute || unc_absolute || posix_absolute) {
        return Err(format!("invalid {field}: must be an absolute path"));
    }
    let components: Vec<&str> = v
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    let prefix_only = components.is_empty()
        || (drive_absolute && components.len() <= 1)
        || (unc_absolute && components.len() <= 1);
    if prefix_only {
        return Err(format!("invalid {field}: must name a path"));
    }
    if components.iter().any(|part| *part == ".." || *part == ".") {
        return Err(format!(
            "invalid {field}: must not contain '.' or '..' segments"
        ));
    }
    if require_file && (v.ends_with('/') || v.ends_with('\\')) {
        return Err(format!("invalid {field}: must name a file"));
    }
    Ok(())
}

/// Validates a game executable path (portable portion; Windows existence is
/// checked by the agent core before saving).
pub fn validate_setup_exe_path(value: &str) -> Result<(), IpcError> {
    validate_setup_path(value, "exe_path", true).map_err(IpcError::invalid_request)
}

fn validate_optional_directory(value: Option<&str>, field: &str) -> Result<(), IpcError> {
    if let Some(dir) = value {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            validate_setup_path(trimmed, field, false).map_err(IpcError::invalid_request)?;
        }
    }
    Ok(())
}

fn validate_optional_launch_args(value: Option<&str>) -> Result<(), IpcError> {
    if let Some(args) = value {
        if args.chars().count() > MAX_SETUP_ARGS_LEN {
            return Err(IpcError::invalid_request(
                "invalid launch_args: must be at most 1024 characters",
            ));
        }
        if args.chars().any(|c| c.is_control()) {
            return Err(IpcError::invalid_request(
                "invalid launch_args: must not contain control characters",
            ));
        }
    }
    Ok(())
}

/// Request body for `setup_set_game_path`. `Debug` never prints the executable
/// path, working directory or launch arguments.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SetupSetGamePathParams {
    pub game_id: String,
    pub exe_path: String,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub launch_args: Option<String>,
}

impl std::fmt::Debug for SetupSetGamePathParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupSetGamePathParams")
            .field("game_id", &self.game_id)
            .field("exe_path", &"<redacted>")
            .field("working_dir", &"<redacted>")
            .field("launch_args", &"<redacted>")
            .finish()
    }
}

impl SetupSetGamePathParams {
    pub fn validate(&self) -> Result<(), IpcError> {
        validate_launch_identifier(&self.game_id, "game_id")?;
        validate_setup_exe_path(&self.exe_path)?;
        validate_optional_directory(self.working_dir.as_deref(), "working_dir")?;
        validate_optional_launch_args(self.launch_args.as_deref())?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SetupSetGamePathResult {
    pub game_id: String,
    pub saved: bool,
    pub path_source: String,
}

/// Request body for `setup_complete`; optional subset of game IDs the staff
/// member configured. Unknown fields are rejected.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct SetupCompleteParams {
    #[serde(default)]
    pub game_ids: Option<Vec<String>>,
}

impl SetupCompleteParams {
    pub fn validate(&self) -> Result<(), IpcError> {
        if let Some(ids) = &self.game_ids {
            if ids.len() > 200 {
                return Err(IpcError::invalid_request(
                    "invalid game_ids: at most 200 entries are allowed",
                ));
            }
            for id in ids {
                validate_launch_identifier(id, "game_ids")?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SetupCompleteResult {
    pub completed: bool,
}

// ---- Kiosk update trigger DTOs ----

/// Result of a kiosk request to run an automatic update check promptly.
/// `triggered: false` means automatic updates are disabled or no update loop
/// is configured; the request is a non-blocking wake-up, never the check
/// result itself.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CheckForUpdatesResult {
    pub triggered: bool,
}

// ---- Kiosk lockdown / maintenance DTOs ----

/// Staff credentials submitted from the kiosk over local IPC. `Debug` never
/// prints the password.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StaffUnlockParams {
    pub email: String,
    pub password: String,
    #[serde(default)]
    pub reason: Option<String>,
}

impl std::fmt::Debug for StaffUnlockParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaffUnlockParams")
            .field("email", &"<redacted>")
            .field("password", &"<redacted>")
            .field("reason", &self.reason)
            .finish()
    }
}

impl StaffUnlockParams {
    pub fn validate(&self) -> Result<(), IpcError> {
        let email = self.email.trim();
        if email.is_empty() || email.chars().count() > 255 {
            return Err(IpcError::invalid_request(
                "invalid email: must be 1..=255 characters",
            ));
        }
        if email.chars().any(|c| c.is_control()) {
            return Err(IpcError::invalid_request(
                "invalid email: must not contain control characters",
            ));
        }
        if self.password.is_empty() || self.password.chars().count() > 256 {
            return Err(IpcError::invalid_request(
                "invalid password: must be 1..=256 characters",
            ));
        }
        if let Some(reason) = &self.reason {
            if reason.chars().count() > 200 {
                return Err(IpcError::invalid_request(
                    "invalid reason: must be at most 200 characters",
                ));
            }
        }
        Ok(())
    }
}

/// Super admin password submitted from the kiosk over local IPC. `Debug`
/// never prints the password.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SuperadminUnlockParams {
    pub password: String,
}

impl std::fmt::Debug for SuperadminUnlockParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SuperadminUnlockParams")
            .field("password", &"<redacted>")
            .finish()
    }
}

impl SuperadminUnlockParams {
    pub fn validate(&self) -> Result<(), IpcError> {
        if self.password.is_empty() || self.password.chars().count() > 256 {
            return Err(IpcError::invalid_request(
                "invalid password: must be 1..=256 characters",
            ));
        }
        if self.password.chars().any(|c| c.is_control()) {
            return Err(IpcError::invalid_request(
                "invalid password: must not contain control characters",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StaffUnlockResult {
    pub authorization_id: String,
    pub staff_name: String,
    pub expires_at: String,
    pub duration_s: u32,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StaffLockResult {
    pub state: String,
}

/// Kiosk-visible lockdown/maintenance summary. Never includes paths, SIDs or
/// policy details.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GetLockdownStatusResult {
    pub lockdown_state: String,
    pub maintenance_state: String,
    pub maintenance_expires_at: Option<String>,
    pub kiosk_user: Option<String>,
}

// ---- Admin lockdown DTOs ----

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct LockdownApplyParams {
    pub kiosk_exe: String,
    #[serde(default = "default_maintenance_duration_s")]
    pub maintenance_duration_s: u32,
}

pub fn default_maintenance_duration_s() -> u32 {
    900
}

pub const MIN_MAINTENANCE_DURATION_S: u32 = 300;
pub const MAX_MAINTENANCE_DURATION_S: u32 = 3600;
pub const MAX_KIOSK_EXE_LEN: usize = 512;

/// Portable validation for the kiosk executable path. Kept in the IPC crate so
/// admin requests are rejected before any handler or OS call runs.
pub fn validate_kiosk_exe_path(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > MAX_KIOSK_EXE_LEN {
        return Err("kiosk_exe must be 1..=512 characters".into());
    }
    if value
        .chars()
        .any(|c| c.is_control() || c == '"' || c == '\0')
    {
        return Err("kiosk_exe must not contain control characters or quotes".into());
    }
    let bytes = value.as_bytes();
    let drive_absolute = bytes.len() >= 4
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if !drive_absolute {
        return Err("kiosk_exe must be an absolute Windows path".into());
    }
    let file = value.rsplit(['\\', '/']).next().unwrap_or("");
    if file.is_empty() || file == "." || file == ".." {
        return Err("kiosk_exe must name a file".into());
    }
    if !file.to_ascii_lowercase().ends_with(".exe") {
        return Err("kiosk_exe must point to a .exe file".into());
    }
    if value.contains("..") {
        return Err("kiosk_exe must not contain '..'".into());
    }
    Ok(())
}

impl LockdownApplyParams {
    pub fn validate(&self) -> Result<(), IpcError> {
        validate_kiosk_exe_path(&self.kiosk_exe).map_err(IpcError::invalid_request)?;
        if !(MIN_MAINTENANCE_DURATION_S..=MAX_MAINTENANCE_DURATION_S)
            .contains(&self.maintenance_duration_s)
        {
            return Err(IpcError::invalid_request(
                "maintenance_duration_s must be between 300 and 3600 seconds",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockdownApplyResult {
    pub state: String,
    pub reboot_required: bool,
    pub kiosk_user: String,
    pub kiosk_sid: String,
    pub kiosk_exe: String,
    pub maintenance_duration_s: u32,
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockdownRemoveResult {
    pub state: String,
    pub reboot_required: bool,
    pub actions: Vec<String>,
}

/// Full admin-facing lockdown status.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LockdownStatusResult {
    pub lockdown_state: String,
    pub reboot_required: bool,
    pub kiosk_user: Option<String>,
    pub kiosk_sid: Option<String>,
    pub kiosk_exe: Option<String>,
    pub maintenance_state: String,
    pub maintenance_expires_at: Option<String>,
    pub maintenance_duration_s: Option<u32>,
    pub policy_snapshot_present: bool,
    pub keyboard_filter_snapshot_present: bool,
    pub keyboard_filter_pending: bool,
    pub last_applied_at: Option<String>,
    pub last_error: Option<String>,
    pub platform: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EndMaintenanceResult {
    pub state: String,
}

#[derive(Debug, Error)]
pub enum IpcTransportError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("frame error: {0}")]
    Frame(#[from] FrameError),
    #[error("request timed out")]
    Timeout,
    #[error("ipc protocol error ({code}): {message}")]
    Protocol { code: String, message: String },
    #[error("config error: {0}")]
    Config(String),
}

/// Performs the server-side handshake: reads `hello` and writes `welcome`.
pub async fn server_handshake<R, W>(
    reader: &mut R,
    writer: &mut W,
    agent_version: &str,
) -> Result<String, IpcTransportError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    server_handshake_for_kind(reader, writer, agent_version, CLIENT_KIND_KIOSK).await
}

/// Performs the server-side handshake, requiring the expected `client_kind`
/// (`kiosk` or `admin`). A kiosk client cannot connect to the admin pipe and
/// vice versa.
pub async fn server_handshake_for_kind<R, W>(
    reader: &mut R,
    writer: &mut W,
    agent_version: &str,
    expected_client_kind: &str,
) -> Result<String, IpcTransportError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let hello: Hello = tokio::time::timeout(DEFAULT_REQUEST_TIMEOUT, read_frame(reader))
        .await
        .map_err(|_| IpcTransportError::Timeout)?
        .map_err(IpcTransportError::from)?;
    if hello.protocol != PROTOCOL_VERSION || hello.client_kind != expected_client_kind {
        let err = IpcError::unauthorized_client("Unsupported protocol or client kind");
        let _ = write_frame(writer, &Response::error("hello", err)).await;
        return Err(IpcTransportError::Protocol {
            code: "unauthorized_client".into(),
            message: "Unsupported protocol or client kind".into(),
        });
    }
    let session_id = Uuid::new_v4().to_string();
    let welcome = Welcome {
        protocol: PROTOCOL_VERSION,
        session_id: session_id.clone(),
        agent_version: agent_version.to_string(),
    };
    write_frame(writer, &welcome).await?;
    Ok(session_id)
}

/// Performs the client-side handshake: sends `hello` and validates `welcome`.
pub async fn client_handshake<R, W>(
    reader: &mut R,
    writer: &mut W,
) -> Result<Welcome, IpcTransportError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    client_handshake_as(reader, writer, CLIENT_KIND_KIOSK).await
}

/// Client-side handshake that identifies itself as `client_kind` (`kiosk` by
/// default for existing callers, `admin` for the admin pipe/CLI).
pub async fn client_handshake_as<R, W>(
    reader: &mut R,
    writer: &mut W,
    client_kind: &str,
) -> Result<Welcome, IpcTransportError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    if client_kind != CLIENT_KIND_KIOSK && client_kind != CLIENT_KIND_ADMIN {
        return Err(IpcTransportError::Config(
            "unsupported client kind".to_string(),
        ));
    }
    let hello = Hello {
        protocol: PROTOCOL_VERSION,
        client_kind: client_kind.to_string(),
    };
    write_frame(writer, &hello).await?;
    let welcome: Welcome = tokio::time::timeout(DEFAULT_REQUEST_TIMEOUT, read_frame(reader))
        .await
        .map_err(|_| IpcTransportError::Timeout)?
        .map_err(IpcTransportError::from)?;
    if welcome.protocol != PROTOCOL_VERSION {
        return Err(IpcTransportError::Protocol {
            code: "unauthorized_client".into(),
            message: format!("Unsupported welcome protocol {}", welcome.protocol),
        });
    }
    Ok(welcome)
}

/// Sends one request over an already-handshaken connection and awaits its response.
pub async fn client_roundtrip<R, W>(
    reader: &mut R,
    writer: &mut W,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Response, IpcTransportError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let req = Request {
        id: Uuid::new_v4().to_string(),
        method: method.to_string(),
        params,
    };
    write_frame(writer, &req).await?;
    let resp: Response = tokio::time::timeout(timeout, read_frame(reader))
        .await
        .map_err(|_| IpcTransportError::Timeout)?
        .map_err(IpcTransportError::from)?;
    if resp.id != req.id {
        return Err(IpcTransportError::Protocol {
            code: "invalid_request".into(),
            message: "response id does not match request id".into(),
        });
    }
    Ok(resp)
}

/// Shared connection session loop used by Unix socket and Windows pipe servers.
pub async fn serve_session<R, W>(
    mut reader: R,
    mut writer: W,
    handler: Arc<dyn IpcHandler>,
    journal: Arc<dyn JournalSink>,
) -> Result<(), IpcTransportError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let agent_version = handler.agent_version();
    let client_kind = handler.client_kind();
    let session_id = match server_handshake_for_kind(
        &mut reader,
        &mut writer,
        &agent_version,
        client_kind,
    )
    .await
    {
        Ok(id) => id,
        Err(err) => {
            journal.record(
                "ipc.session_rejected",
                None,
                &serde_json::json!({"reason": err.to_string()}),
            );
            return Err(err);
        }
    };
    journal.record(
        "ipc.session_opened",
        Some(&session_id),
        &serde_json::json!({"protocol": PROTOCOL_VERSION, "client_kind": client_kind}),
    );
    let outcome = session_request_loop(&mut reader, &mut writer, &handler, &journal).await;
    journal.record(
        "ipc.session_closed",
        Some(&session_id),
        &serde_json::json!({"ok": outcome.is_ok()}),
    );
    outcome
}

async fn session_request_loop<R, W>(
    reader: &mut R,
    writer: &mut W,
    handler: &Arc<dyn IpcHandler>,
    journal: &Arc<dyn JournalSink>,
) -> Result<(), IpcTransportError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    loop {
        let read_result =
            tokio::time::timeout(DEFAULT_REQUEST_TIMEOUT, read_frame::<_, Value>(reader)).await;
        let value = match read_result {
            Err(_) => {
                let resp = Response::error("", IpcError::invalid_request("request timed out"));
                let _ = write_frame(writer, &resp).await;
                return Err(IpcTransportError::Timeout);
            }
            Ok(Err(FrameError::Io(e))) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Ok(());
            }
            Ok(Err(err)) => {
                let resp = Response::error("", IpcError::invalid_request(err.to_string()));
                let _ = write_frame(writer, &resp).await;
                return Err(IpcTransportError::Frame(err));
            }
            Ok(Ok(value)) => value,
        };
        let resp = dispatch::handle_request_value_async(handler.as_ref(), value).await;
        let ok = resp.ok;
        let code = resp.error.as_ref().map(|e| e.code.clone());
        let id = resp.id.clone();
        journal.record(
            "ipc.request",
            Some(&id),
            &serde_json::json!({"ok": ok, "code": code}),
        );
        write_frame(writer, &resp).await?;
    }
}

#[cfg(test)]
mod tests;
