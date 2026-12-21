//! GGDesk Kiosk Tauri shell.
//!
//! Security posture:
//! - The customer access token lives only in managed in-memory state. It is
//!   never written to disk, logged, or returned to the webview.
//! - The password is forwarded once to the API login endpoint and never logged,
//!   stored or echoed back.
//! - The only IPC methods the frontend can trigger are the six commands below.
//!   Game/installation identifiers are validated here before being sent to the
//!   local agent; the kiosk never sends or receives filesystem paths.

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
const MAX_AGENT_ID_CHARS: usize = 128;
const MAX_TOKEN_BYTES: usize = 4096;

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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            let state = AppState::new()?;
            app.manage(state);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            login_customer,
            logout_customer,
            refresh_customer,
            get_agent_status,
            list_games,
            launch_game
        ])
        .run(tauri::generate_context!())
        .expect("error while running GGDesk Kiosk");
}
