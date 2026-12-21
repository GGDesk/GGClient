//! GGDesk Kiosk Tauri shell.
//!
//! Security posture:
//! - The customer access token lives only in managed in-memory state. It is
//!   never written to disk, logged, or returned to the webview.
//! - Customer and staff passwords are forwarded once to the agent and never
//!   logged, stored or echoed back. The staff password is dropped as soon as
//!   the one-shot `staff_unlock` IPC request settles.
//! - The only IPC methods the frontend can trigger are the nine commands below.
//!   Game/installation identifiers and staff fields are validated here before
//!   being sent to the local agent; the kiosk never sends or receives
//!   filesystem paths. Staff IPC errors are re-worded here so raw agent
//!   messages, paths or stack traces never reach the webview.

use std::sync::Mutex;
#[cfg(unix)]
use std::path::PathBuf;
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
use tauri::{Manager, State};

const DEFAULT_API_BASE_URL: &str = "https://ggapi.sparklee.space/api/v1";
const DEFAULT_TENANT_SLUG: &str = "ggdesk";
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_IDENTIFIER_CHARS: usize = 256;
const MAX_PASSWORD_BYTES: usize = 1024;
const MAX_STAFF_EMAIL_CHARS: usize = 255;
const MAX_STAFF_PASSWORD_BYTES: usize = 256;
const MAX_MAINTENANCE_REASON_CHARS: usize = 200;
const MAX_AGENT_ID_CHARS: usize = 128;
const MAX_TOKEN_BYTES: usize = 4096;
const STAFF_UNAVAILABLE_MESSAGE: &str = "Staff access is unavailable right now. Ask an administrator.";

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
    let fallback = fallback_error_for_status(
        response.status(),
        unauthorized_code,
        unauthorized_message,
    );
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
            character.is_control()
                || character == '/'
                || character == '\\'
                || character == '\0'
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

async fn staff_ipc_request(method: &str, params: Value) -> Result<Value, CommandError> {
    ipc_request(method, params)
        .await
        .map_err(|error| sanitize_staff_ipc_error(&error.code))
}

fn normalize_staff_unlock_result(
    wire: StaffUnlockResultWire,
) -> Result<StaffUnlockResult, CommandError> {
    let authorization_id = wire.authorization_id.trim().to_string();
    let staff_name = wire.staff_name.trim().to_string();
    let expires_at = wire.expires_at.trim().to_string();
    let state = wire.state.trim().to_string();
    if authorization_id.is_empty() || staff_name.is_empty() || expires_at.is_empty() || state.is_empty()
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

    let payload: LoginResponse = response.json().await.map_err(|_| invalid_response_error())?;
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

    let payload: CustomerEnvelopeWire =
        response.json().await.map_err(|_| invalid_response_error())?;
    let customer = normalize_customer(payload.customer)?;
    Ok(CustomerEnvelope { customer })
}

#[tauri::command]
async fn get_agent_status() -> Result<AgentStatus, CommandError> {
    let result = ipc_request("get_status", json!({})).await?;
    let status: GetStatusResult = serde_json::from_value(result).map_err(|_| {
        CommandError::new(
            "invalid_agent_response",
            "The station agent returned an unexpected status.",
        )
    })?;
    let station_name = status.pc_name.trim();
    Ok(AgentStatus {
        station_name: if station_name.is_empty() {
            "GGDesk Station".to_string()
        } else {
            station_name.to_string()
        },
        status: normalize_pc_status(status.pc_status.as_deref()),
    })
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
async fn launch_game(
    game_id: String,
    installation_id: String,
) -> Result<Value, CommandError> {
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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let state = AppState::new()?;
            app.manage(state);
            Ok(())
        })
        .on_window_event(|window, event| {
            // The kiosk window cannot be closed with the window close button
            // or Alt+F4; staff end maintenance through the agent instead.
            if window.label() == "main" {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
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
            staff_lock,
            get_lockdown_status
        ])
        .run(tauri::generate_context!())
        .expect("error while running GGDesk Kiosk");
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(forbidden.message, "This staff account can't unlock this station.");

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
        assert_eq!(normalize_staff_lock_result(valid).unwrap().state, "relocking");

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
}
