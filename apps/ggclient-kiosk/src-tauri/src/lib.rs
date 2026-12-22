//! GGDesk Kiosk Tauri shell.
//!
//! Security posture:
//! - The customer access token lives only in managed in-memory state. It is
//!   never written to disk, logged, or returned to the webview.
//! - Customer, staff and super admin passwords are forwarded once to the
//!   agent and never logged, stored or echoed back. The staff/super admin
//!   password is dropped as soon as the one-shot `staff_unlock` /
//!   `superadmin_unlock` IPC request settles.
//! - The only IPC methods the frontend can trigger are the commands in the
//!   `invoke_handler` allowlist below (customer session, station status, game
//!   library/launch, first-run setup and audited staff lockdown). Game /
//!   installation / setup identifiers and staff fields are validated here
//!   before being sent to the local agent. The kiosk frontend never receives
//!   filesystem paths or device tokens: setup responses contain only
//!   `path_added`/`path_source` flags, and setup request paths are forwarded
//!   once to the local agent and never echoed back. Staff, super admin and
//!   setup IPC errors are re-worded here so raw agent messages, paths or stack
//!   traces never reach the webview. Kiosk startup additionally wakes the
//!   agent's isolated update loop via `check_for_updates`; that call is
//!   internal to the Rust shell and is not a Tauri command.

#[cfg(unix)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

#[cfg(unix)]
use ggclient_ipc::unix::UnixIpcClient;
#[cfg(windows)]
use ggclient_ipc::windows_pipe::{WindowsPipeClient, DEFAULT_PIPE_NAME};
use ggclient_ipc::{
    GameHealth, GetStatusResult, IpcError, IpcTransportError, ListGamesResult, Response,
    DEFAULT_REQUEST_TIMEOUT,
};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State};

const WINDOW_LABEL: &str = "main";
const WINDOW_MODE_WATCH_INTERVAL: Duration = Duration::from_secs(3);
const UPDATE_TRIGGER_RETRY_INTERVAL: Duration = Duration::from_secs(3);
const UPDATE_TRIGGER_MAX_ATTEMPTS: u32 = 20;
const DEFAULT_API_BASE_URL: &str = "https://ggapi.sparklee.space/api/v1";
const DEFAULT_TENANT_SLUG: &str = "ggdesk";
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_IDENTIFIER_CHARS: usize = 256;
const MAX_PASSWORD_BYTES: usize = 1024;
const MAX_STAFF_EMAIL_CHARS: usize = 255;
const MAX_STAFF_PASSWORD_BYTES: usize = 256;
const MAX_SUPERADMIN_PASSWORD_CHARS: usize = 256;
const MAX_MAINTENANCE_REASON_CHARS: usize = 200;
const MAX_AGENT_ID_CHARS: usize = 128;
const MAX_TOKEN_BYTES: usize = 4096;
const MAX_SETUP_SLUG_CHARS: usize = 100;
const MAX_SETUP_PATH_LEN: usize = 512;
const MAX_SETUP_ARGS_LEN: usize = 1024;
const MAX_SETUP_GAME_IDS: usize = 200;
const STAFF_UNAVAILABLE_MESSAGE: &str =
    "Staff access is unavailable right now. Ask an administrator.";
const SETUP_UNAVAILABLE_MESSAGE: &str =
    "Setup couldn't complete that step. Check the details and try again.";

/// Typed error returned to the webview as `{ code, message }`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandError {
    pub code: String,
    pub message: String,
}

impl CommandError {
    fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CommandError {}

/// Managed in-memory session state. Deliberately does not implement `Debug`
/// or `Serialize`, so the access token cannot accidentally be formatted out.
pub struct AppState {
    access_token: Mutex<Option<String>>,
    http: Client,
}

impl AppState {
    fn new() -> Result<Self, CommandError> {
        let http = Client::builder()
            .connect_timeout(HTTP_CONNECT_TIMEOUT)
            .timeout(HTTP_REQUEST_TIMEOUT)
            .user_agent(concat!("GGDesk-Kiosk/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| {
                CommandError::new(
                    "configuration_error",
                    "The station could not prepare its network client. Please restart the kiosk.",
                )
            })?;
        Ok(Self {
            access_token: Mutex::new(None),
            http,
        })
    }

    fn current_token(&self) -> Result<Option<String>, CommandError> {
        self.access_token
            .lock()
            .map(|guard| guard.clone())
            .map_err(|_| {
                CommandError::new(
                    "internal_error",
                    "The kiosk session state is unavailable. Please restart the kiosk.",
                )
            })
    }

    fn store_token(&self, token: String) -> Result<(), CommandError> {
        let mut guard = self.access_token.lock().map_err(|_| {
            CommandError::new(
                "internal_error",
                "The kiosk session state is unavailable. Please restart the kiosk.",
            )
        })?;
        *guard = Some(token);
        Ok(())
    }

    fn clear_token(&self) -> Result<(), CommandError> {
        let mut guard = self.access_token.lock().map_err(|_| {
            CommandError::new(
                "internal_error",
                "The kiosk session state is unavailable. Please restart the kiosk.",
            )
        })?;
        *guard = None;
        Ok(())
    }
}

/// Tracks whether the main window has transitioned into locked-down kiosk
/// presentation. The transition is monotonic: once the station is provisioned
/// and first-run setup is complete, transient agent errors cannot reopen the
/// windowed setup frame or allow closing the window.
pub struct WindowModeState {
    kiosk: AtomicBool,
}

impl WindowModeState {
    fn new() -> Self {
        Self {
            kiosk: AtomicBool::new(false),
        }
    }

    fn is_kiosk(&self) -> bool {
        self.kiosk.load(Ordering::SeqCst)
    }

    fn mark_kiosk(&self) -> bool {
        !self.kiosk.swap(true, Ordering::SeqCst)
    }
}

/// The kiosk may only enter locked-down fullscreen mode after first-run setup
/// has completed against a provisioned station. Any other state (setup wizard,
/// unprovisioned station, or an unreadable agent status) stays windowed.
fn should_enter_kiosk_mode(setup_completed: bool, needs_setup: bool) -> bool {
    setup_completed && !needs_setup
}

fn apply_window_mode(window: &tauri::WebviewWindow, kiosk: bool) -> tauri::Result<()> {
    if kiosk {
        window.set_decorations(false)?;
        window.set_resizable(false)?;
        window.set_skip_taskbar(true)?;
        window.set_always_on_top(true)?;
        window.set_fullscreen(true)?;
    } else {
        window.set_fullscreen(false)?;
        window.set_always_on_top(false)?;
        window.set_skip_taskbar(false)?;
        window.set_resizable(true)?;
        window.set_decorations(true)?;
        window.center()?;
    }
    Ok(())
}

/// Enters kiosk presentation only when `ready` is true and the window has not
/// already transitioned. Returns true once the window is in kiosk mode.
fn enter_kiosk_if_ready(app: &AppHandle, ready: bool) -> bool {
    if !ready {
        return false;
    }
    let state = app.state::<WindowModeState>();
    if state.is_kiosk() {
        return true;
    }
    let Some(window) = app.get_webview_window(WINDOW_LABEL) else {
        return false;
    };
    if apply_window_mode(&window, true).is_err() {
        return false;
    }
    state.mark_kiosk();
    true
}

fn sync_window_mode_from_status(app: &AppHandle, status: &AgentStatus) {
    if should_enter_kiosk_mode(status.setup_completed, status.needs_setup) {
        enter_kiosk_if_ready(app, true);
    }
}

/// Background fallback for the startup race where the kiosk launches before
/// the agent service is ready. While the window remains windowed it polls the
/// read-only setup state and enters kiosk mode once setup is complete.
async fn watch_for_kiosk_mode(app: AppHandle) {
    loop {
        if app.state::<WindowModeState>().is_kiosk() {
            return;
        }
        if let Ok(value) = ipc_request("get_setup_state", json!({})).await {
            if let Ok(wire) = serde_json::from_value::<SetupStateWire>(value) {
                if should_enter_kiosk_mode(!wire.needs_setup, wire.needs_setup)
                    && enter_kiosk_if_ready(&app, true)
                {
                    return;
                }
            }
        }
        tokio::time::sleep(WINDOW_MODE_WATCH_INTERVAL).await;
    }
}

fn should_retry_update_trigger(error: &CommandError) -> bool {
    error.code == "agent_unreachable"
}

/// Returns how long to wait before the next launch update-trigger attempt,
/// or `None` when the request should stop. Only transient transport failures
/// retry, and only for the bounded startup window; old agents
/// (`unsupported_method`), disabled auto-update (`triggered: false`) and any
/// other response are final.
fn next_update_trigger_retry_delay(
    attempt: u32,
    result: &Result<Value, CommandError>,
) -> Option<Duration> {
    match result {
        Err(error)
            if should_retry_update_trigger(error) && attempt + 1 < UPDATE_TRIGGER_MAX_ATTEMPTS =>
        {
            Some(UPDATE_TRIGGER_RETRY_INTERVAL)
        }
        _ => None,
    }
}

/// Kiosk startup asks the agent to wake its isolated update loop as soon as
/// the local IPC endpoint is reachable, so a launch does not wait for the
/// agent's jittered initial delay. Internal to the Rust shell: this method is
/// intentionally absent from `invoke_handler` and never exposed to the webview.
async fn request_update_check_on_launch() {
    for attempt in 0..UPDATE_TRIGGER_MAX_ATTEMPTS {
        let result = ipc_request("check_for_updates", json!({})).await;
        match next_update_trigger_retry_delay(attempt, &result) {
            Some(delay) => tokio::time::sleep(delay).await,
            None => return,
        }
    }
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

#[derive(Serialize)]
struct LoginRequest<'a> {
    tenant_slug: &'a str,
    identifier: &'a str,
    password: &'a str,
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ApiErrorBody,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    code: String,
    message: String,
}

#[derive(Deserialize, Default)]
struct WalletWire {
    #[serde(default)]
    available_seconds: i64,
    #[serde(default)]
    reserved_seconds: i64,
    #[serde(default)]
    total_seconds: Option<i64>,
    #[serde(default)]
    currency: Option<String>,
}

#[derive(Deserialize)]
struct CustomerWire {
    id: String,
    #[serde(default)]
    full_name: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    wallet: WalletWire,
}

#[derive(Deserialize)]
struct LoginResponse {
    access_token: String,
    customer: CustomerWire,
}

#[derive(Deserialize)]
struct CustomerEnvelopeWire {
    customer: CustomerWire,
}

#[derive(Debug, Serialize)]
struct Wallet {
    available_seconds: i64,
    reserved_seconds: i64,
    total_seconds: i64,
    currency: String,
}

#[derive(Debug, Serialize)]
struct Customer {
    id: String,
    full_name: String,
    username: String,
    email: String,
    wallet: Wallet,
}

#[derive(Serialize)]
struct CustomerEnvelope {
    customer: Customer,
}

#[derive(Serialize)]
struct EmptyResponse {}

#[derive(Serialize)]
struct AgentStatus {
    station_name: String,
    status: &'static str,
    workspace_name: String,
    needs_setup: bool,
    setup_completed: bool,
}

#[derive(Serialize)]
struct AgentGame {
    game_id: String,
    installation_id: String,
    name: String,
    artwork_url: Option<String>,
    description: String,
    enabled: bool,
    health: GameHealth,
}

#[derive(Serialize)]
struct AgentGames {
    games: Vec<AgentGame>,
}

// First-run setup DTOs. Responses are normalized to kiosk-safe shapes: no
// executable paths, working directories, launch arguments or device tokens.

#[derive(Deserialize)]
struct SetupStateWire {
    needs_setup: bool,
    #[serde(default)]
    workspace: Option<SetupWorkspaceWire>,
    #[serde(default)]
    games: Vec<SetupGameWire>,
}

#[derive(Debug, Deserialize)]
struct SetupWorkspaceWire {
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SetupGameWire {
    game_id: String,
    #[serde(default)]
    installation_id: String,
    name: String,
    #[serde(default)]
    artwork_url: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    path_added: bool,
    #[serde(default)]
    path_source: Option<String>,
}

#[derive(Deserialize)]
struct SetupGamesWire {
    #[serde(default)]
    games: Vec<SetupGameWire>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct SetupWorkspaceInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    slug: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct SetupGameInfo {
    game_id: String,
    installation_id: String,
    name: String,
    artwork_url: Option<String>,
    description: Option<String>,
    enabled: bool,
    path_added: bool,
    path_source: Option<String>,
}

#[derive(Serialize)]
struct SetupState {
    needs_setup: bool,
    workspace: Option<SetupWorkspaceInfo>,
    games: Vec<SetupGameInfo>,
}

#[derive(Serialize)]
struct SetupGames {
    games: Vec<SetupGameInfo>,
}

#[derive(Deserialize)]
struct SetupConnectedWorkspaceWire {
    #[serde(default)]
    name: String,
    #[serde(default)]
    slug: String,
}

#[derive(Deserialize)]
struct SetupConnectWire {
    #[serde(default)]
    connected: bool,
    workspace: SetupConnectedWorkspaceWire,
    #[serde(default)]
    station_name: String,
}

#[derive(Serialize, PartialEq, Eq)]
struct SetupConnectedWorkspace {
    name: String,
    slug: String,
}

#[derive(Serialize, PartialEq, Eq)]
struct SetupConnectResult {
    connected: bool,
    workspace: SetupConnectedWorkspace,
    station_name: String,
}

#[derive(Deserialize)]
struct SetupSetGamePathWire {
    #[serde(default)]
    game_id: String,
    #[serde(default)]
    saved: bool,
    #[serde(default)]
    path_source: String,
}

#[derive(Serialize, PartialEq, Eq)]
struct SetupSetGamePathResult {
    game_id: String,
    saved: bool,
    path_source: String,
}

#[derive(Deserialize)]
struct SetupCompleteWire {
    #[serde(default)]
    completed: bool,
}

#[derive(Serialize, PartialEq, Eq)]
struct SetupCompleteResult {
    completed: bool,
}

// Local staff-maintenance DTOs. These intentionally mirror the agent's
// `staff_unlock` / `staff_lock` / `get_lockdown_status` wire shapes without
// depending on exported root-crate type names.

#[derive(Serialize)]
struct StaffUnlockRequest<'a> {
    email: &'a str,
    password: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

#[derive(Serialize)]
struct SuperadminUnlockRequest<'a> {
    password: &'a str,
}

#[derive(Deserialize)]
struct StaffUnlockResultWire {
    authorization_id: String,
    staff_name: String,
    expires_at: String,
    duration_s: u64,
    state: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct StaffUnlockResult {
    authorization_id: String,
    staff_name: String,
    expires_at: String,
    duration_s: u64,
    state: String,
}

#[derive(Deserialize)]
struct StaffLockResultWire {
    state: String,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct StaffLockResult {
    state: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LockdownState {
    Inactive,
    Installed,
    NeedsReboot,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum MaintenanceState {
    Idle,
    Authorized,
    Active,
    Relocking,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct LockdownStatus {
    lockdown_state: LockdownState,
    maintenance_state: MaintenanceState,
    maintenance_expires_at: Option<String>,
    kiosk_user: Option<String>,
}

#[derive(Deserialize)]
struct LockdownStatusWire {
    lockdown_state: LockdownState,
    maintenance_state: MaintenanceState,
    #[serde(default)]
    maintenance_expires_at: Option<String>,
    #[serde(default)]
    kiosk_user: Option<String>,
}

// ---------------------------------------------------------------------------
// Configuration + mapping helpers
// ---------------------------------------------------------------------------

fn api_base_url() -> Result<String, CommandError> {
    let raw = std::env::var("GGDESK_API_BASE_URL").ok();
    let configured = raw
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_API_BASE_URL);
    let trimmed = configured.trim_end_matches('/');
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        CommandError::new(
            "configuration_error",
            "The station's GGDesk API address isn't configured correctly. Ask staff for help.",
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(CommandError::new(
            "configuration_error",
            "The station's GGDesk API address isn't configured correctly. Ask staff for help.",
        ));
    }
    Ok(trimmed.to_string())
}

fn tenant_slug() -> String {
    std::env::var("GGDESK_TENANT_SLUG")
        .ok()
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_TENANT_SLUG.to_string())
}

fn invalid_response_error() -> CommandError {
    CommandError::new(
        "invalid_response",
        "The sign-in service returned an unexpected response. Please try again.",
    )
}

fn map_request_error(error: reqwest::Error) -> CommandError {
    if error.is_timeout() {
        CommandError::new(
            "network_timeout",
            "The GGDesk service took too long to respond. Please try again.",
        )
    } else if error.is_connect() {
        CommandError::new(
            "network_error",
            "We couldn't reach the GGDesk service. Check the station's connection and try again.",
        )
    } else if error.is_decode() {
        invalid_response_error()
    } else {
        CommandError::new(
            "network_error",
            "We couldn't reach the GGDesk service. Check the station's connection and try again.",
        )
    }
}

fn fallback_error_for_status(
    status: StatusCode,
    unauthorized_code: &str,
    unauthorized_message: &str,
) -> CommandError {
    match status.as_u16() {
        401 => CommandError::new(unauthorized_code, unauthorized_message),
        403 => CommandError::new(
            "customer_suspended",
            "This customer account is suspended. Please ask a staff member for help.",
        ),
        429 => CommandError::new(
            "rate_limited",
            "Too many sign-in attempts. Wait a moment and try again.",
        ),
        400 | 422 => CommandError::new(
            "invalid_request",
            "Enter your username or email and password to continue.",
        ),
        500..=599 => CommandError::new(
            "service_unavailable",
            "The GGDesk service is temporarily unavailable. Please try again in a moment.",
        ),
        _ => CommandError::new(
            "service_unavailable",
            "The GGDesk service couldn't complete the request. Please try again.",
        ),
    }
}

/// Prefers the API's `{ "error": { "code", "message" } }` envelope and falls
/// back to a status-appropriate typed error when the body isn't an envelope.
async fn api_error_from_response(
    response: reqwest::Response,
    unauthorized_code: &str,
    unauthorized_message: &str,
) -> CommandError {
    let fallback =
        fallback_error_for_status(response.status(), unauthorized_code, unauthorized_message);
    match response.json::<ErrorEnvelope>().await {
        Ok(envelope) => {
            let code = envelope.error.code.trim();
            let message = envelope.error.message.trim();
            if code.is_empty() || message.is_empty() {
                fallback
            } else {
                CommandError::new(code, message)
            }
        }
        Err(_) => fallback,
    }
}

fn is_valid_access_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_TOKEN_BYTES
        && token.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'=')
        })
}

fn normalize_customer(wire: CustomerWire) -> Result<Customer, CommandError> {
    let id = wire.id.trim().to_string();
    let full_name = wire.full_name.trim().to_string();
    if id.is_empty() || full_name.is_empty() {
        return Err(invalid_response_error());
    }

    let available_seconds = wire.wallet.available_seconds.max(0);
    let reserved_seconds = wire.wallet.reserved_seconds.max(0);
    let total_seconds = wire
        .wallet
        .total_seconds
        .unwrap_or_else(|| available_seconds.saturating_add(reserved_seconds))
        .max(0);
    let currency = wire
        .wallet
        .currency
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("time")
        .to_string();

    Ok(Customer {
        id,
        full_name,
        username: wire.username.trim().to_string(),
        email: wire.email.trim().to_string(),
        wallet: Wallet {
            available_seconds,
            reserved_seconds,
            total_seconds,
            currency,
        },
    })
}

// ---------------------------------------------------------------------------
// Agent IPC (ggclient-ipc)
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn agent_socket_path() -> Result<PathBuf, CommandError> {
    let state_dir = std::env::var_os("GGDESK_STATE_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("./state"));
    Ok(state_dir.join("agent.sock"))
}

#[cfg(unix)]
async fn send_ipc(method: &str, params: Value) -> Result<Response, CommandError> {
    let client = UnixIpcClient::new(agent_socket_path()?);
    client
        .request(method, params, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_ipc_transport_error)
}

#[cfg(windows)]
async fn send_ipc(method: &str, params: Value) -> Result<Response, CommandError> {
    let client = WindowsPipeClient::new(DEFAULT_PIPE_NAME);
    client
        .request(method, params, DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(map_ipc_transport_error)
}

fn map_ipc_transport_error(error: IpcTransportError) -> CommandError {
    match error {
        IpcTransportError::Timeout => CommandError::new(
            "agent_unreachable",
            "The station agent didn't respond in time. Make sure the GGClient Agent is running on this PC.",
        ),
        IpcTransportError::Protocol { code, message } => CommandError::new(&code, message),
        IpcTransportError::Io(_)
        | IpcTransportError::Frame(_)
        | IpcTransportError::Config(_) => CommandError::new(
            "agent_unreachable",
            "The station agent isn't reachable. Make sure the GGClient Agent is running on this PC.",
        ),
    }
}

async fn ipc_request(method: &str, params: Value) -> Result<Value, CommandError> {
    let response = send_ipc(method, params).await?;
    if response.ok {
        response.result.ok_or_else(|| {
            CommandError::new(
                "invalid_agent_response",
                "The station agent returned an empty response.",
            )
        })
    } else {
        let error = response.error.unwrap_or_else(|| {
            IpcError::new(
                "agent_error",
                "The station agent couldn't complete the request.",
            )
        });
        Err(CommandError::new(&error.code, error.message))
    }
}

fn normalize_pc_status(raw: Option<&str>) -> &'static str {
    match raw
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("available") | Some("free") | Some("idle") | Some("ready") => "available",
        Some("occupied") | Some("in_use") | Some("busy") | Some("in_session") => "occupied",
        Some("maintenance") | Some("under_maintenance") => "maintenance",
        Some("offline") | Some("unreachable") => "offline",
        _ => "unknown",
    }
}

fn validate_agent_id(value: &str, field: &str) -> Result<String, CommandError> {
    let trimmed = value.trim();
    let invalid = trimmed.is_empty()
        || trimmed.chars().count() > MAX_AGENT_ID_CHARS
        || trimmed.contains("..")
        || trimmed.chars().any(|character| {
            character.is_control() || character == '/' || character == '\\' || character == '\0'
        });
    if invalid {
        return Err(CommandError::new(
            "invalid_request",
            format!("{field} is missing or invalid."),
        ));
    }
    Ok(trimmed.to_string())
}

// ---------------------------------------------------------------------------
// Staff maintenance helpers + IPC
// ---------------------------------------------------------------------------

fn invalid_staff_response_error() -> CommandError {
    CommandError::new(
        "invalid_agent_response",
        "The station agent returned an unexpected staff access response.",
    )
}

fn validate_staff_email(raw: &str) -> Result<String, CommandError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_STAFF_EMAIL_CHARS {
        return Err(CommandError::new(
            "invalid_request",
            "Enter the email address for your staff account.",
        ));
    }
    Ok(trimmed.to_string())
}

/// Staff passwords are length-checked only: whitespace and characters are
/// preserved exactly as typed and the value is never trimmed.
fn validate_staff_password(raw: String) -> Result<String, CommandError> {
    if raw.is_empty() || raw.len() > MAX_STAFF_PASSWORD_BYTES {
        return Err(CommandError::new(
            "invalid_request",
            "Enter your staff password to continue.",
        ));
    }
    Ok(raw)
}

fn validate_staff_reason(raw: Option<String>) -> Result<Option<String>, CommandError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_MAINTENANCE_REASON_CHARS {
        return Err(CommandError::new(
            "invalid_request",
            "Keep the maintenance reason to 200 characters or fewer.",
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Validates a super admin password from the webview: 1..=256 characters,
/// no control characters. Never trims or logs the value.
fn validate_superadmin_password(password: String) -> Result<String, CommandError> {
    if password.is_empty() {
        return Err(CommandError::new(
            "invalid_request",
            "Enter the super admin password.",
        ));
    }
    if password.chars().count() > MAX_SUPERADMIN_PASSWORD_CHARS {
        return Err(CommandError::new(
            "invalid_request",
            "That password is too long.",
        ));
    }
    if password.chars().any(|c| c.is_control()) {
        return Err(CommandError::new(
            "invalid_request",
            "That password contains characters that aren't allowed.",
        ));
    }
    Ok(password)
}

fn build_superadmin_unlock_params(password: &str) -> Result<Value, CommandError> {
    serde_json::to_value(SuperadminUnlockRequest { password }).map_err(|_| {
        CommandError::new(
            "internal_error",
            "The super admin request couldn't be prepared. Please try again.",
        )
    })
}

fn build_staff_unlock_params(
    email: &str,
    password: &str,
    reason: Option<&str>,
) -> Result<Value, CommandError> {
    serde_json::to_value(StaffUnlockRequest {
        email,
        password,
        reason,
    })
    .map_err(|_| {
        CommandError::new(
            "internal_error",
            "The staff request couldn't be prepared. Please try again.",
        )
    })
}

/// Re-words every agent/IPC error for staff commands so raw agent text,
/// filesystem paths or stack traces never reach the webview. The error code
/// is preserved for frontend copy mapping.
fn sanitize_staff_ipc_error(code: &str) -> CommandError {
    let message = match code {
        "invalid_credentials" => "Email or password is incorrect.",
        "forbidden" => "This staff account can't unlock this station.",
        "api_unreachable" => "Can't reach GGDesk right now. Check the connection and try again.",
        "rate_limited" => "Too many attempts. Wait a minute and try again.",
        "maintenance_active" => "Maintenance access is already active.",
        "no_active_maintenance" => "No maintenance session is active.",
        "lockdown_not_installed" => "Kiosk lockdown isn't configured on this station.",
        "invalid_request" => "Check the staff details and try again.",
        _ => STAFF_UNAVAILABLE_MESSAGE,
    };
    CommandError::new(code, message)
}

/// Rewords super admin IPC failures so raw agent text never reaches the
/// webview. Codes are preserved for frontend copy mapping.
fn sanitize_superadmin_ipc_error(code: &str) -> CommandError {
    let message = match code {
        "invalid_credentials" => "Incorrect super admin password.",
        "forbidden" => "Super admin access isn't allowed on this station.",
        "invalid_request" => "Check the super admin password and try again.",
        _ => return sanitize_staff_ipc_error(code),
    };
    CommandError::new(code, message)
}

async fn staff_ipc_request(method: &str, params: Value) -> Result<Value, CommandError> {
    ipc_request(method, params)
        .await
        .map_err(|error| sanitize_staff_ipc_error(&error.code))
}

async fn superadmin_ipc_request(method: &str, params: Value) -> Result<Value, CommandError> {
    ipc_request(method, params)
        .await
        .map_err(|error| sanitize_superadmin_ipc_error(&error.code))
}

fn normalize_staff_unlock_result(
    wire: StaffUnlockResultWire,
) -> Result<StaffUnlockResult, CommandError> {
    let authorization_id = wire.authorization_id.trim().to_string();
    let staff_name = wire.staff_name.trim().to_string();
    let expires_at = wire.expires_at.trim().to_string();
    let state = wire.state.trim().to_string();
    if authorization_id.is_empty()
        || staff_name.is_empty()
        || expires_at.is_empty()
        || state.is_empty()
    {
        return Err(invalid_staff_response_error());
    }
    Ok(StaffUnlockResult {
        authorization_id,
        staff_name,
        expires_at,
        duration_s: wire.duration_s,
        state,
    })
}

fn normalize_staff_lock_result(wire: StaffLockResultWire) -> Result<StaffLockResult, CommandError> {
    let state = wire.state.trim().to_string();
    if state.is_empty() {
        return Err(invalid_staff_response_error());
    }
    Ok(StaffLockResult { state })
}

fn trim_optional(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn normalize_lockdown_status(wire: LockdownStatusWire) -> LockdownStatus {
    LockdownStatus {
        lockdown_state: wire.lockdown_state,
        maintenance_state: wire.maintenance_state,
        maintenance_expires_at: trim_optional(wire.maintenance_expires_at),
        kiosk_user: trim_optional(wire.kiosk_user),
    }
}

// ---------------------------------------------------------------------------
// First-run setup validation + IPC
// ---------------------------------------------------------------------------

fn setup_invalid_request() -> CommandError {
    CommandError::new("invalid_request", SETUP_UNAVAILABLE_MESSAGE)
}

fn setup_invalid_agent_response() -> CommandError {
    CommandError::new(
        "invalid_agent_response",
        "The station agent returned an unexpected setup response.",
    )
}

fn validate_setup_slug(raw: &str) -> Result<String, CommandError> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let valid = !trimmed.is_empty()
        && trimmed.chars().count() <= MAX_SETUP_SLUG_CHARS
        && bytes
            .first()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if !valid {
        return Err(setup_invalid_request());
    }
    Ok(trimmed.to_string())
}

fn validate_setup_token(raw: &str) -> Result<String, CommandError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_TOKEN_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return Err(setup_invalid_request());
    }
    Ok(trimmed.to_string())
}

fn validate_setup_pairing_code(raw: &str) -> Result<String, CommandError> {
    if raw.len() != 6 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(setup_invalid_request());
    }
    Ok(raw.to_string())
}

fn build_setup_connect_params(
    workspace_slug: &str,
    device_token: Option<&str>,
    pairing_code: Option<&str>,
) -> Result<Value, CommandError> {
    let slug = validate_setup_slug(workspace_slug)?;
    match (device_token, pairing_code) {
        (Some(token), None) => {
            let token = validate_setup_token(token)?;
            let params = json!({
                "workspace_slug": slug,
                "device_token": token,
            });
            drop(token);
            Ok(params)
        }
        (None, Some(code)) => {
            let code = validate_setup_pairing_code(code)?;
            let params = json!({
                "workspace_slug": slug,
                "pairing_code": code,
            });
            drop(code);
            Ok(params)
        }
        _ => Err(setup_invalid_request()),
    }
}

fn validate_setup_game_id(raw: &str) -> Result<String, CommandError> {
    let trimmed = raw.trim();
    let invalid = trimmed.is_empty()
        || trimmed.chars().count() > MAX_AGENT_ID_CHARS
        || trimmed.contains("..")
        || trimmed.chars().any(|character| {
            character.is_control() || character.is_whitespace() || character == '/'
        })
        || trimmed.contains('\\');
    if invalid {
        return Err(setup_invalid_request());
    }
    Ok(trimmed.to_string())
}

/// Mirrors the portable absolute-path validation performed by the agent IPC so
/// malformed paths are rejected before crossing the IPC boundary. Error
/// messages never echo the supplied value.
fn validate_setup_path(raw: &str, require_file: bool) -> Result<String, CommandError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_SETUP_PATH_LEN
        || trimmed.chars().any(char::is_control)
    {
        return Err(setup_invalid_request());
    }
    let bytes = trimmed.as_bytes();
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    let unc_absolute = trimmed.starts_with(r"\\") && trimmed.len() > 2;
    let posix_absolute = trimmed.starts_with('/');
    if !(drive_absolute || unc_absolute || posix_absolute) {
        return Err(setup_invalid_request());
    }
    let components: Vec<&str> = trimmed
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    let prefix_only = components.is_empty()
        || (drive_absolute && components.len() <= 1)
        || (unc_absolute && components.len() <= 1);
    if prefix_only {
        return Err(setup_invalid_request());
    }
    if components.iter().any(|part| *part == "." || *part == "..") {
        return Err(setup_invalid_request());
    }
    if require_file && (trimmed.ends_with('/') || trimmed.ends_with('\\')) {
        return Err(setup_invalid_request());
    }
    Ok(trimmed.to_string())
}

fn validate_optional_setup_dir(raw: Option<String>) -> Result<Option<String>, CommandError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    if value.trim().is_empty() {
        return Ok(None);
    }
    validate_setup_path(&value, false).map(Some)
}

fn validate_optional_setup_args(raw: Option<String>) -> Result<Option<String>, CommandError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_SETUP_ARGS_LEN || trimmed.chars().any(char::is_control) {
        return Err(setup_invalid_request());
    }
    Ok(Some(trimmed.to_string()))
}

/// Re-words setup IPC errors so raw agent text or paths never reach the
/// webview. Error codes are preserved for frontend copy mapping.
fn sanitize_setup_ipc_error(code: &str) -> CommandError {
    let message = match code {
        "workspace_connect_failed" => "Workspace or device token is invalid.",
        "invalid_request" => "Check the setup details and try again.",
        "rate_limited" => "Too many attempts. Wait a moment and try again.",
        "api_unreachable" => "Could not reach GGDesk. Check the connection and try again.",
        "workspace_not_connected" => "Connect your workspace before continuing setup.",
        "workspace_unavailable" => "Could not load the workspace games. Try again.",
        "path_not_found" => "That executable wasn't found. Check the path and try again.",
        "invalid_path" => "GGDesk rejected that game path. Check the path and try again.",
        "game_not_assigned" => "That game isn't assigned to this workspace anymore.",
        "game_not_found" => "That game isn't available on this station.",
        "setup_save_failed" => "Could not save the game path. Try again.",
        "setup_incomplete" => "Add a game path before finishing setup.",
        "setup_unavailable" => "Setup can't reach GGDesk on this station. Contact support.",
        "agent_unreachable" => "The station agent isn't responding. Try again in a moment.",
        "agent_not_ready" => "This station isn't ready for setup yet.",
        _ => SETUP_UNAVAILABLE_MESSAGE,
    };
    CommandError::new(code, message)
}

async fn setup_ipc_request(method: &str, params: Value) -> Result<Value, CommandError> {
    ipc_request(method, params)
        .await
        .map_err(|error| sanitize_setup_ipc_error(&error.code))
}

fn normalize_setup_workspace(wire: Option<SetupWorkspaceWire>) -> Option<SetupWorkspaceInfo> {
    let wire = wire?;
    let slug = trim_optional(wire.slug);
    let name = trim_optional(wire.name);
    if slug.is_none() && name.is_none() {
        return None;
    }
    Some(SetupWorkspaceInfo { slug, name })
}

fn normalize_setup_game(wire: SetupGameWire) -> Result<SetupGameInfo, CommandError> {
    let game_id = wire.game_id.trim().to_string();
    let name = wire.name.trim().to_string();
    if game_id.is_empty() || name.is_empty() {
        return Err(setup_invalid_agent_response());
    }
    let path_source = if wire.path_added {
        wire.path_source
            .map(|value| value.trim().to_string())
            .filter(|value| matches!(value.as_str(), "panel" | "device" | "local"))
    } else {
        None
    };
    Ok(SetupGameInfo {
        game_id,
        installation_id: wire.installation_id.trim().to_string(),
        name,
        artwork_url: trim_optional(wire.artwork_url),
        description: trim_optional(wire.description),
        enabled: wire.enabled,
        path_added: wire.path_added,
        path_source,
    })
}

// ---------------------------------------------------------------------------
// Tauri commands (exact contract consumed by src/lib/backend.ts)
// ---------------------------------------------------------------------------

#[tauri::command(rename_all = "snake_case")]
async fn login_customer(
    identifier: String,
    password: String,
    state: State<'_, AppState>,
) -> Result<CustomerEnvelope, CommandError> {
    let identifier = identifier.trim();
    if identifier.is_empty()
        || password.is_empty()
        || identifier.chars().count() > MAX_IDENTIFIER_CHARS
        || password.len() > MAX_PASSWORD_BYTES
    {
        return Err(CommandError::new(
            "invalid_request",
            "Enter your username or email and password to continue.",
        ));
    }

    let base = api_base_url()?;
    let tenant = tenant_slug();
    let url = format!("{base}/auth/customer/login");
    let request = LoginRequest {
        tenant_slug: &tenant,
        identifier,
        password: &password,
    };

    let response = state
        .http
        .post(&url)
        .json(&request)
        .send()
        .await
        .map_err(map_request_error)?;

    if !response.status().is_success() {
        return Err(api_error_from_response(
            response,
            "invalid_credentials",
            "Invalid identifier or password.",
        )
        .await);
    }

    let payload: LoginResponse = response
        .json()
        .await
        .map_err(|_| invalid_response_error())?;
    let access_token = payload.access_token.trim();
    if !is_valid_access_token(access_token) {
        return Err(invalid_response_error());
    }
    let customer = normalize_customer(payload.customer)?;

    // In-memory only. The token is never sent back to the webview.
    state.store_token(access_token.to_string())?;
    Ok(CustomerEnvelope { customer })
}

#[tauri::command]
fn logout_customer(state: State<'_, AppState>) -> Result<EmptyResponse, CommandError> {
    state.clear_token()?;
    Ok(EmptyResponse {})
}

#[tauri::command]
async fn refresh_customer(state: State<'_, AppState>) -> Result<CustomerEnvelope, CommandError> {
    let Some(token) = state.current_token()? else {
        return Err(CommandError::new(
            "session_expired",
            "Your session has expired. Please sign in again.",
        ));
    };

    let base = api_base_url()?;
    let url = format!("{base}/auth/customer/me");
    let response = state
        .http
        .get(&url)
        .bearer_auth(&token)
        .send()
        .await
        .map_err(map_request_error)?;

    if response.status() == StatusCode::UNAUTHORIZED {
        state.clear_token()?;
        return Err(api_error_from_response(
            response,
            "session_expired",
            "Your session has expired. Please sign in again.",
        )
        .await);
    }

    if !response.status().is_success() {
        return Err(api_error_from_response(
            response,
            "service_unavailable",
            "The GGDesk service is temporarily unavailable. Please try again in a moment.",
        )
        .await);
    }

    let payload: CustomerEnvelopeWire = response
        .json()
        .await
        .map_err(|_| invalid_response_error())?;
    let customer = normalize_customer(payload.customer)?;
    Ok(CustomerEnvelope { customer })
}

#[tauri::command]
async fn get_agent_status(app: AppHandle) -> Result<AgentStatus, CommandError> {
    let result = ipc_request("get_status", json!({})).await?;
    let status: GetStatusResult = serde_json::from_value(result).map_err(|_| {
        CommandError::new(
            "invalid_agent_response",
            "The station agent returned an unexpected status.",
        )
    })?;
    let station_name = status.pc_name.trim();
    let workspace_name = status.workspace_name.trim();
    let agent_status = AgentStatus {
        station_name: if station_name.is_empty() {
            "GGDesk Station".to_string()
        } else {
            station_name.to_string()
        },
        status: normalize_pc_status(status.pc_status.as_deref()),
        workspace_name: if workspace_name.is_empty() {
            "GGDesk Station".to_string()
        } else {
            workspace_name.to_string()
        },
        needs_setup: status.needs_setup,
        setup_completed: status.setup_completed,
    };
    sync_window_mode_from_status(&app, &agent_status);
    Ok(agent_status)
}

#[tauri::command]
async fn list_games() -> Result<AgentGames, CommandError> {
    // The agent's `list_games` path requires a literal empty object.
    let result = ipc_request("list_games", json!({})).await?;
    let parsed: ListGamesResult = serde_json::from_value(result).map_err(|_| {
        CommandError::new(
            "invalid_agent_response",
            "The station agent returned an unexpected game library.",
        )
    })?;
    let games = parsed
        .games
        .into_iter()
        .map(|game| AgentGame {
            game_id: game.game_id,
            installation_id: game.installation_id,
            name: game.name,
            artwork_url: game
                .artwork_url
                .map(|url| url.trim().to_string())
                .filter(|url| !url.is_empty()),
            description: game.description.unwrap_or_default().trim().to_string(),
            enabled: game.enabled,
            health: game.health,
        })
        .collect();
    Ok(AgentGames { games })
}

#[tauri::command(rename_all = "snake_case")]
async fn launch_game(game_id: String, installation_id: String) -> Result<Value, CommandError> {
    let game_id = validate_agent_id(&game_id, "Game ID")?;
    let installation_id = validate_agent_id(&installation_id, "Installation ID")?;
    ipc_request(
        "launch_game",
        json!({
            "game_id": game_id,
            "installation_id": installation_id,
        }),
    )
    .await
}

#[tauri::command]
async fn staff_unlock(
    email: String,
    password: String,
    reason: Option<String>,
) -> Result<StaffUnlockResult, CommandError> {
    let email = validate_staff_email(&email)?;
    let password = validate_staff_password(password)?;
    let reason = validate_staff_reason(reason)?;
    let params = build_staff_unlock_params(&email, &password, reason.as_deref())?;

    // Never log, store or echo the password. The local copy is dropped before
    // awaiting the agent; only the one-shot IPC payload carries it.
    drop(password);
    drop(email);
    drop(reason);

    let result = staff_ipc_request("staff_unlock", params).await?;
    let wire: StaffUnlockResultWire =
        serde_json::from_value(result).map_err(|_| invalid_staff_response_error())?;
    normalize_staff_unlock_result(wire)
}

#[tauri::command]
async fn superadmin_unlock(password: String) -> Result<StaffUnlockResult, CommandError> {
    let password = validate_superadmin_password(password)?;
    let params = build_superadmin_unlock_params(&password)?;

    // Never log, store or echo the password. The local copy is dropped before
    // awaiting the agent; only the one-shot IPC payload carries it.
    drop(password);

    let result = superadmin_ipc_request("superadmin_unlock", params).await?;
    let wire: StaffUnlockResultWire =
        serde_json::from_value(result).map_err(|_| invalid_staff_response_error())?;
    normalize_staff_unlock_result(wire)
}

#[tauri::command]
async fn staff_lock() -> Result<StaffLockResult, CommandError> {
    // The agent requires a literal empty object for strict `{}` params.
    let result = staff_ipc_request("staff_lock", json!({})).await?;
    let wire: StaffLockResultWire =
        serde_json::from_value(result).map_err(|_| invalid_staff_response_error())?;
    normalize_staff_lock_result(wire)
}

#[tauri::command]
async fn get_lockdown_status() -> Result<LockdownStatus, CommandError> {
    // The agent requires a literal empty object for strict `{}` params.
    let result = staff_ipc_request("get_lockdown_status", json!({})).await?;
    let wire: LockdownStatusWire =
        serde_json::from_value(result).map_err(|_| invalid_staff_response_error())?;
    Ok(normalize_lockdown_status(wire))
}

#[tauri::command]
async fn get_setup_state(app: AppHandle) -> Result<SetupState, CommandError> {
    let result = setup_ipc_request("get_setup_state", json!({})).await?;
    let wire: SetupStateWire =
        serde_json::from_value(result).map_err(|_| setup_invalid_agent_response())?;
    // The agent reports `needs_setup: false` only when the station is
    // connected and setup has completed.
    let kiosk_ready = should_enter_kiosk_mode(!wire.needs_setup, wire.needs_setup);
    let games = wire
        .games
        .into_iter()
        .map(normalize_setup_game)
        .collect::<Result<Vec<_>, _>>()?;
    if kiosk_ready {
        enter_kiosk_if_ready(&app, true);
    }
    Ok(SetupState {
        needs_setup: wire.needs_setup,
        workspace: normalize_setup_workspace(wire.workspace),
        games,
    })
}

#[tauri::command]
async fn get_setup_games() -> Result<SetupGames, CommandError> {
    let result = setup_ipc_request("get_setup_games", json!({})).await?;
    let wire: SetupGamesWire =
        serde_json::from_value(result).map_err(|_| setup_invalid_agent_response())?;
    let games = wire
        .games
        .into_iter()
        .map(normalize_setup_game)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(SetupGames { games })
}

#[tauri::command(rename_all = "snake_case")]
async fn setup_connect_workspace(
    workspace_slug: String,
    device_token: Option<String>,
    pairing_code: Option<String>,
) -> Result<SetupConnectResult, CommandError> {
    let params = build_setup_connect_params(
        &workspace_slug,
        device_token.as_deref(),
        pairing_code.as_deref(),
    )?;
    drop(workspace_slug);
    drop(device_token);
    drop(pairing_code);
    let result = setup_ipc_request("setup_connect_workspace", params).await?;
    let wire: SetupConnectWire =
        serde_json::from_value(result).map_err(|_| setup_invalid_agent_response())?;
    let name = wire.workspace.name.trim().to_string();
    let slug = wire.workspace.slug.trim().to_string();
    if !wire.connected || name.is_empty() || slug.is_empty() {
        return Err(setup_invalid_agent_response());
    }
    let station_name = wire.station_name.trim();
    Ok(SetupConnectResult {
        connected: true,
        workspace: SetupConnectedWorkspace { name, slug },
        station_name: if station_name.is_empty() {
            "GGDesk Station".to_string()
        } else {
            station_name.to_string()
        },
    })
}

#[tauri::command(rename_all = "snake_case")]
async fn setup_set_game_path(
    game_id: String,
    exe_path: String,
    working_dir: Option<String>,
    launch_args: Option<String>,
) -> Result<SetupSetGamePathResult, CommandError> {
    let game_id = validate_setup_game_id(&game_id)?;
    let exe_path = validate_setup_path(&exe_path, true)?;
    let working_dir = validate_optional_setup_dir(working_dir)?;
    let launch_args = validate_optional_setup_args(launch_args)?;
    let mut params = json!({
        "game_id": game_id,
        "exe_path": exe_path,
    });
    if let Some(dir) = working_dir {
        params["working_dir"] = json!(dir);
    }
    if let Some(args) = launch_args {
        params["launch_args"] = json!(args);
    }
    let result = setup_ipc_request("setup_set_game_path", params).await?;
    let wire: SetupSetGamePathWire =
        serde_json::from_value(result).map_err(|_| setup_invalid_agent_response())?;
    let returned_id = wire.game_id.trim().to_string();
    if !wire.saved || returned_id != game_id {
        return Err(setup_invalid_agent_response());
    }
    let path_source = wire.path_source.trim().to_string();
    if !matches!(path_source.as_str(), "panel" | "local") {
        return Err(setup_invalid_agent_response());
    }
    Ok(SetupSetGamePathResult {
        game_id: returned_id,
        saved: true,
        path_source,
    })
}

#[tauri::command(rename_all = "snake_case")]
async fn setup_complete(
    app: AppHandle,
    game_ids: Option<Vec<String>>,
) -> Result<SetupCompleteResult, CommandError> {
    let params = match game_ids {
        Some(ids) => {
            if ids.len() > MAX_SETUP_GAME_IDS {
                return Err(setup_invalid_request());
            }
            let mut validated = Vec::with_capacity(ids.len());
            for id in ids {
                validated.push(validate_setup_game_id(&id)?);
            }
            json!({ "game_ids": validated })
        }
        None => json!({}),
    };
    let result = setup_ipc_request("setup_complete", params).await?;
    let wire: SetupCompleteWire =
        serde_json::from_value(result).map_err(|_| setup_invalid_agent_response())?;
    if !wire.completed {
        return Err(setup_invalid_agent_response());
    }
    enter_kiosk_if_ready(&app, true);
    Ok(SetupCompleteResult { completed: true })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let state = AppState::new()?;
            app.manage(state);
            app.manage(WindowModeState::new());
            let handle = app.handle().clone();
            // Start windowed so first-run setup is usable (movable, closeable
            // while configuring). Kiosk presentation is applied only after the
            // station is provisioned and setup has completed.
            if let Some(window) = handle.get_webview_window(WINDOW_LABEL) {
                let _ = apply_window_mode(&window, false);
            }
            tauri::async_runtime::spawn(watch_for_kiosk_mode(handle));
            tauri::async_runtime::spawn(request_update_check_on_launch());
            Ok(())
        })
        .on_window_event(|window, event| {
            // Once setup is complete the kiosk window cannot be closed with
            // the window close button or Alt+F4; staff end maintenance through
            // the agent instead. While windowed (first-run setup) closing is
            // allowed.
            if window.label() == WINDOW_LABEL {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    let locked = window
                        .app_handle()
                        .try_state::<WindowModeState>()
                        .is_some_and(|state| state.is_kiosk());
                    if locked {
                        api.prevent_close();
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            login_customer,
            logout_customer,
            refresh_customer,
            get_agent_status,
            list_games,
            launch_game,
            staff_unlock,
            superadmin_unlock,
            staff_lock,
            get_lockdown_status,
            get_setup_state,
            get_setup_games,
            setup_connect_workspace,
            setup_set_game_path,
            setup_complete
        ])
        .run(tauri::generate_context!())
        .expect("error while running GGDesk Kiosk");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kiosk_mode_requires_completed_setup_and_no_pending_setup() {
        assert!(should_enter_kiosk_mode(true, false));
        assert!(!should_enter_kiosk_mode(false, false));
        assert!(!should_enter_kiosk_mode(true, true));
        assert!(!should_enter_kiosk_mode(false, true));
    }

    #[test]
    fn update_trigger_retries_only_transient_unreachable_errors_then_stops() {
        let unreachable = || CommandError::new("agent_unreachable", "not ready");
        assert!(should_retry_update_trigger(&unreachable()));
        for code in [
            "unsupported_method",
            "agent_not_ready",
            "invalid_agent_response",
            "agent_error",
            "unauthorized_client",
        ] {
            assert!(
                !should_retry_update_trigger(&CommandError::new(code, "no retry")),
                "{code} must be final"
            );
        }

        // A reachable agent (triggered true/false) is final.
        assert_eq!(
            next_update_trigger_retry_delay(0, &Ok(json!({ "triggered": true }))),
            None
        );
        assert_eq!(
            next_update_trigger_retry_delay(0, &Ok(json!({ "triggered": false }))),
            None
        );
        assert_eq!(
            next_update_trigger_retry_delay(
                0,
                &Err(CommandError::new("unsupported_method", "old"))
            ),
            None
        );

        // Transient transport failures retry on a 3 s delay until the bounded
        // startup window is exhausted.
        let retry = next_update_trigger_retry_delay(0, &Err(unreachable()));
        assert_eq!(retry, Some(UPDATE_TRIGGER_RETRY_INTERVAL));
        assert_eq!(retry, Some(Duration::from_secs(3)));
        assert_eq!(
            next_update_trigger_retry_delay(UPDATE_TRIGGER_MAX_ATTEMPTS - 2, &Err(unreachable())),
            Some(UPDATE_TRIGGER_RETRY_INTERVAL)
        );
        assert_eq!(
            next_update_trigger_retry_delay(UPDATE_TRIGGER_MAX_ATTEMPTS - 1, &Err(unreachable())),
            None
        );
    }

    #[test]
    fn accepts_a_trimmed_staff_email_within_bounds() {
        assert_eq!(
            validate_staff_email("  staff@example.com ").unwrap(),
            "staff@example.com"
        );
        assert!(validate_staff_email(&"a".repeat(MAX_STAFF_EMAIL_CHARS)).is_ok());
        assert_eq!(
            validate_staff_email("   ").unwrap_err().code,
            "invalid_request"
        );
        assert_eq!(
            validate_staff_email(&"a".repeat(MAX_STAFF_EMAIL_CHARS + 1))
                .unwrap_err()
                .code,
            "invalid_request"
        );
    }

    #[test]
    fn staff_password_is_not_trimmed_and_is_length_bounded() {
        assert_eq!(
            validate_staff_password("  pass word  ".to_string()).unwrap(),
            "  pass word  "
        );
        assert_eq!(
            validate_staff_password(String::new()).unwrap_err().code,
            "invalid_request"
        );
        assert!(validate_staff_password("a".repeat(MAX_STAFF_PASSWORD_BYTES)).is_ok());
        assert_eq!(
            validate_staff_password("a".repeat(MAX_STAFF_PASSWORD_BYTES + 1))
                .unwrap_err()
                .code,
            "invalid_request"
        );
    }

    #[test]
    fn blank_reason_is_omitted_and_reason_is_length_bounded() {
        assert_eq!(validate_staff_reason(None).unwrap(), None);
        assert_eq!(
            validate_staff_reason(Some("   ".to_string())).unwrap(),
            None
        );
        assert_eq!(
            validate_staff_reason(Some("  swap RAM  ".to_string())).unwrap(),
            Some("swap RAM".to_string())
        );
        assert!(validate_staff_reason(Some("x".repeat(MAX_MAINTENANCE_REASON_CHARS))).is_ok());
        assert_eq!(
            validate_staff_reason(Some("x".repeat(MAX_MAINTENANCE_REASON_CHARS + 1)))
                .unwrap_err()
                .code,
            "invalid_request"
        );
    }

    #[test]
    fn superadmin_unlock_validates_password_and_builds_strict_params() {
        assert_eq!(validate_superadmin_password("s".into()).unwrap(), "s");
        assert!(validate_superadmin_password("x".repeat(MAX_SUPERADMIN_PASSWORD_CHARS)).is_ok());
        let empty = validate_superadmin_password(String::new()).unwrap_err();
        assert_eq!(empty.code, "invalid_request");
        assert_eq!(empty.message, "Enter the super admin password.");
        let long = validate_superadmin_password("x".repeat(MAX_SUPERADMIN_PASSWORD_CHARS + 1))
            .unwrap_err();
        assert_eq!(long.code, "invalid_request");
        for bad in [
            "bad\npassword",
            "bad\rpassword",
            "bad\0password",
            "bad\tpassword",
        ] {
            let error = validate_superadmin_password(bad.into()).unwrap_err();
            assert_eq!(error.code, "invalid_request");
            assert!(!error.message.contains(bad));
        }

        let params = build_superadmin_unlock_params("panel-secret").unwrap();
        assert_eq!(params, json!({ "password": "panel-secret" }));
        assert_eq!(params.as_object().unwrap().len(), 1);
    }

    #[test]
    fn superadmin_ipc_errors_are_rewritten_and_keep_their_codes() {
        let credentials = sanitize_superadmin_ipc_error("invalid_credentials");
        assert_eq!(credentials.code, "invalid_credentials");
        assert_eq!(credentials.message, "Incorrect super admin password.");

        let invalid = sanitize_superadmin_ipc_error("invalid_request");
        assert_eq!(invalid.code, "invalid_request");
        assert_eq!(
            invalid.message,
            "Check the super admin password and try again."
        );

        let forbidden = sanitize_superadmin_ipc_error("forbidden");
        assert_eq!(forbidden.code, "forbidden");
        assert_eq!(
            forbidden.message,
            "Super admin access isn't allowed on this station."
        );

        for code in [
            "rate_limited",
            "maintenance_active",
            "lockdown_not_installed",
            "agent_unreachable",
            "some_future_code",
        ] {
            let error = sanitize_superadmin_ipc_error(code);
            assert_eq!(error.code, code);
            assert_eq!(error.message, sanitize_staff_ipc_error(code).message);
        }
    }

    #[test]
    fn staff_unlock_params_omit_missing_or_empty_reason() {
        let params = build_staff_unlock_params("staff@example.com", "secret", None).unwrap();
        assert_eq!(
            params,
            json!({ "email": "staff@example.com", "password": "secret" })
        );
        assert!(params.get("reason").is_none());

        let params =
            build_staff_unlock_params("staff@example.com", "secret", Some("swap RAM")).unwrap();
        assert_eq!(
            params,
            json!({ "email": "staff@example.com", "password": "secret", "reason": "swap RAM" })
        );
    }

    #[test]
    fn staff_ipc_errors_are_rewritten_and_keep_their_codes() {
        let credentials = sanitize_staff_ipc_error("invalid_credentials");
        assert_eq!(credentials.code, "invalid_credentials");
        assert_eq!(credentials.message, "Email or password is incorrect.");

        let forbidden = sanitize_staff_ipc_error("forbidden");
        assert_eq!(
            forbidden.message,
            "This staff account can't unlock this station."
        );

        for code in [
            "agent_unreachable",
            "agent_not_ready",
            "unauthorized_client",
            "unsupported_method",
            "agent_error",
            "some_future_code",
        ] {
            let error = sanitize_staff_ipc_error(code);
            assert_eq!(error.code, code);
            assert_eq!(error.message, STAFF_UNAVAILABLE_MESSAGE);
        }
    }

    #[test]
    fn staff_unlock_result_requires_core_fields() {
        let valid: StaffUnlockResultWire = serde_json::from_value(json!({
            "authorization_id": "auth-1",
            "staff_name": "  Alex Morgan ",
            "expires_at": "2026-12-21T12:15:00Z",
            "duration_s": 900,
            "state": "maintenance_pending"
        }))
        .unwrap();
        let result = normalize_staff_unlock_result(valid).unwrap();
        assert_eq!(result.staff_name, "Alex Morgan");
        assert_eq!(result.duration_s, 900);
        assert_eq!(result.state, "maintenance_pending");

        let missing: StaffUnlockResultWire = serde_json::from_value(json!({
            "authorization_id": "auth-1",
            "staff_name": " ",
            "expires_at": "2026-12-21T12:15:00Z",
            "duration_s": 900,
            "state": "maintenance_pending"
        }))
        .unwrap();
        assert_eq!(
            normalize_staff_unlock_result(missing).unwrap_err().code,
            "invalid_agent_response"
        );
    }

    #[test]
    fn staff_lock_result_requires_a_state() {
        let valid: StaffLockResultWire =
            serde_json::from_value(json!({ "state": "relocking" })).unwrap();
        assert_eq!(
            normalize_staff_lock_result(valid).unwrap().state,
            "relocking"
        );

        let blank: StaffLockResultWire = serde_json::from_value(json!({ "state": "" })).unwrap();
        assert_eq!(
            normalize_staff_lock_result(blank).unwrap_err().code,
            "invalid_agent_response"
        );
    }

    #[test]
    fn lockdown_status_round_trips_snake_case_fields() {
        let wire: LockdownStatusWire = serde_json::from_value(json!({
            "lockdown_state": "needs_reboot",
            "maintenance_state": "authorized",
            "maintenance_expires_at": " 2026-12-21T12:15:00Z ",
            "kiosk_user": " GGKiosk "
        }))
        .unwrap();
        let status = normalize_lockdown_status(wire);
        assert_eq!(status.lockdown_state, LockdownState::NeedsReboot);
        assert_eq!(status.maintenance_state, MaintenanceState::Authorized);
        assert_eq!(
            status.maintenance_expires_at.as_deref(),
            Some("2026-12-21T12:15:00Z")
        );
        assert_eq!(status.kiosk_user.as_deref(), Some("GGKiosk"));
        assert_eq!(
            serde_json::to_value(&status).unwrap(),
            json!({
                "lockdown_state": "needs_reboot",
                "maintenance_state": "authorized",
                "maintenance_expires_at": "2026-12-21T12:15:00Z",
                "kiosk_user": "GGKiosk"
            })
        );
    }

    #[test]
    fn lockdown_status_rejects_unknown_states_and_blank_optionals() {
        assert!(serde_json::from_value::<LockdownStatusWire>(json!({
            "lockdown_state": "exploded",
            "maintenance_state": "idle"
        }))
        .is_err());

        let wire: LockdownStatusWire = serde_json::from_value(json!({
            "lockdown_state": "installed",
            "maintenance_state": "idle",
            "maintenance_expires_at": null,
            "kiosk_user": "  "
        }))
        .unwrap();
        let status = normalize_lockdown_status(wire);
        assert_eq!(status.maintenance_expires_at, None);
        assert_eq!(status.kiosk_user, None);
    }

    #[test]
    fn setup_validators_accept_expected_forms_and_never_echo_inputs() {
        assert_eq!(
            validate_setup_slug("  neon-arcade ").unwrap(),
            "neon-arcade"
        );
        for bad in [
            "",
            " ",
            "neon arcade",
            "-neon",
            "neon/arcade",
            "neon\narcade",
        ] {
            let err = validate_setup_slug(bad).unwrap_err();
            assert_eq!(err.code, "invalid_request");
            if !bad.trim().is_empty() {
                assert!(!err.message.contains(bad));
            }
        }
        assert_eq!(
            validate_setup_token("  ggdev_secret_token  ").unwrap(),
            "ggdev_secret_token"
        );
        for bad in ["", "   ", "bad\ntoken"] {
            let err = validate_setup_token(bad).unwrap_err();
            assert_eq!(err.code, "invalid_request");
            assert!(!err.message.contains("bad"));
        }
        assert_eq!(validate_setup_pairing_code("012345").unwrap(), "012345");
        for bad in [
            "",
            "12345",
            "1234567",
            "12345a",
            " 123456",
            "123456 ",
            "１２３４５６",
            "12345\n",
        ] {
            let err = validate_setup_pairing_code(bad).unwrap_err();
            assert_eq!(err.code, "invalid_request");
            if !bad.trim().is_empty() {
                assert!(!err.message.contains(bad.trim()));
            }
        }
        assert_eq!(
            validate_setup_path("C:\\Games\\Valorant\\valorant.exe", true).unwrap(),
            "C:\\Games\\Valorant\\valorant.exe"
        );
        assert!(validate_setup_path("/opt/games/valorant", true).is_ok());
        assert!(validate_setup_path("\\\\server\\share\\games\\game.exe", true).is_ok());
        for bad in [
            "",
            "relative.exe",
            "C:relative.exe",
            "C:\\",
            "/",
            "C:\\Games\\..\\escape.exe",
            "/opt/games/game.exe/",
            "/opt/games/bad\u{0007}.exe",
        ] {
            let err = validate_setup_path(bad, true).unwrap_err();
            assert_eq!(err.code, "invalid_request", "path {bad:?}");
            if !bad.trim().is_empty() {
                assert!(!err.message.contains(bad));
            }
        }
        assert!(validate_setup_path(&format!("/{}", "a".repeat(600)), true).is_err());
        assert_eq!(
            validate_setup_game_id(" default-valorant ").unwrap(),
            "default-valorant"
        );
        for bad in ["", "bad id", "../escape", "a/b", "a\\b"] {
            assert_eq!(
                validate_setup_game_id(bad).unwrap_err().code,
                "invalid_request"
            );
        }
        assert_eq!(validate_optional_setup_dir(None).unwrap(), None);
        assert_eq!(
            validate_optional_setup_dir(Some("  ".into())).unwrap(),
            None
        );
        assert_eq!(
            validate_optional_setup_dir(Some(" D:\\Games ".into())).unwrap(),
            Some("D:\\Games".into())
        );
        assert_eq!(
            validate_optional_setup_args(Some(" -fullscreen ".into())).unwrap(),
            Some("-fullscreen".into())
        );
        assert_eq!(validate_optional_setup_args(None).unwrap(), None);
        assert!(validate_optional_setup_args(Some("a\nb".into())).is_err());
        assert!(validate_optional_setup_args(Some("a".repeat(MAX_SETUP_ARGS_LEN + 1))).is_err());
    }

    #[test]
    fn setup_connect_params_accept_either_credential_and_reject_ambiguity() {
        let paired = build_setup_connect_params("  neon-arcade ", None, Some("012345")).unwrap();
        assert_eq!(
            paired,
            json!({"workspace_slug": "neon-arcade", "pairing_code": "012345"})
        );
        let token = build_setup_connect_params("neon-arcade", Some("  ggdev_secret_token  "), None)
            .unwrap();
        assert_eq!(
            token,
            json!({"workspace_slug": "neon-arcade", "device_token": "ggdev_secret_token"})
        );

        for (token, code) in [(None, None), (Some("ggdev_top_secret"), Some("012345"))] {
            let err = build_setup_connect_params("neon-arcade", token, code).unwrap_err();
            assert_eq!(err.code, "invalid_request");
            assert!(!err.message.contains("ggdev_top_secret"));
            assert!(!err.message.contains("012345"));
        }
        let err = build_setup_connect_params("neon-arcade", None, Some("12345")).unwrap_err();
        assert_eq!(err.code, "invalid_request");
        assert!(!err.message.contains("12345"));
    }

    #[test]
    fn setup_ipc_errors_are_rewritten_and_keep_codes() {
        let invalid = sanitize_setup_ipc_error("workspace_connect_failed");
        assert_eq!(invalid.code, "workspace_connect_failed");
        assert_eq!(invalid.message, "Workspace or device token is invalid.");
        let raw = sanitize_setup_ipc_error("some_raw_agent_code");
        assert_eq!(raw.code, "some_raw_agent_code");
        assert_eq!(raw.message, SETUP_UNAVAILABLE_MESSAGE);
        for (code, expected) in [
            (
                "path_not_found",
                "That executable wasn't found. Check the path and try again.",
            ),
            (
                "setup_incomplete",
                "Add a game path before finishing setup.",
            ),
            (
                "api_unreachable",
                "Could not reach GGDesk. Check the connection and try again.",
            ),
        ] {
            let err = sanitize_setup_ipc_error(code);
            assert_eq!(err.message, expected);
        }
    }

    #[test]
    fn setup_response_normalization_is_kiosk_safe() {
        let wire: SetupGameWire = serde_json::from_value(json!({
            "game_id": " 44444444-4444-4444-8444-000000000101 ",
            "installation_id": " inst-1 ",
            "name": " Valorant ",
            "artwork_url": " https://cdn.example/v.png ",
            "description": " Tactical ",
            "enabled": true,
            "path_added": true,
            "path_source": "panel",
            "exe_path": "C:\\Secret\\valorant.exe"
        }))
        .unwrap();
        let normalized = normalize_setup_game(wire).unwrap();
        assert_eq!(normalized.game_id, "44444444-4444-4444-8444-000000000101");
        assert_eq!(normalized.name, "Valorant");
        assert_eq!(normalized.path_source.as_deref(), Some("panel"));
        assert!(normalized.path_added);
        let json = serde_json::to_string(&normalized).unwrap();
        assert!(!json.contains("Secret"));
        assert!(!json.contains("valorant.exe"));

        // Unknown path sources are dropped even when path_added is true.
        let wire: SetupGameWire = serde_json::from_value(json!({
            "game_id": "default-valorant",
            "installation_id": "inst-default-valorant",
            "name": "Valorant",
            "enabled": true,
            "path_added": true,
            "path_source": "C:\\Secret\\very-long-source"
        }))
        .unwrap();
        let normalized = normalize_setup_game(wire).unwrap();
        assert_eq!(normalized.path_source, None);

        // Path metadata is always omitted when no path is added.
        let wire: SetupGameWire = serde_json::from_value(json!({
            "game_id": "default-cs2",
            "installation_id": "inst-default-cs2",
            "name": "Counter-Strike 2",
            "enabled": true,
            "path_added": false,
            "path_source": "panel"
        }))
        .unwrap();
        assert_eq!(normalize_setup_game(wire).unwrap().path_source, None);

        // Blank identifiers are rejected as invalid agent responses.
        for value in [
            json!({"game_id": " ", "name": "Val", "enabled": true}),
            json!({"game_id": "default-valorant", "name": " ", "enabled": true}),
        ] {
            let wire: SetupGameWire = serde_json::from_value(value).unwrap();
            assert_eq!(
                normalize_setup_game(wire).unwrap_err().code,
                "invalid_agent_response"
            );
        }

        assert_eq!(
            normalize_setup_workspace(Some(SetupWorkspaceWire {
                slug: Some(" neon-arcade ".into()),
                name: Some(" ".into())
            })),
            Some(SetupWorkspaceInfo {
                slug: Some("neon-arcade".into()),
                name: None
            })
        );
        assert_eq!(
            normalize_setup_workspace(Some(SetupWorkspaceWire {
                slug: None,
                name: None
            })),
            None
        );
        assert_eq!(normalize_setup_workspace(None), None);
    }
}
