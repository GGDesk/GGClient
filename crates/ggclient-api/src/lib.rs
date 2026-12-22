//! Typed client for the GGDesk device API (`/api/v1/device/*`).
//!
//! The device token is sent only in the `X-Device-Token` header, is never
//! included in error messages or `Debug` output, and is never persisted here.

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE, RETRY_AFTER};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use url::Url;
use uuid::Uuid;

pub const DEVICE_TOKEN_HEADER: &str = "X-Device-Token";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Staff unlock and maintenance events must fail fast so the kiosk UI can
/// surface an actionable error instead of hanging.
pub const STAFF_UNLOCK_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hardware_info: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HeartbeatResponse {
    pub pc_id: Uuid,
    pub status: String,
    pub received_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveSession {
    pub session_id: Uuid,
    pub customer_id: Uuid,
    pub customer_name: String,
    pub started_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameAssignment {
    pub pc_id: Uuid,
    pub game_id: Uuid,
    pub name: String,
    #[serde(default)]
    pub artwork_url: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub exe_path: Option<String>,
    #[serde(default)]
    pub launch_args: Option<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub is_installed: bool,
    #[serde(default)]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PcSnapshot {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub branch_id: Uuid,
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub is_simulated: bool,
    #[serde(default)]
    pub enrolled: bool,
    #[serde(default)]
    pub hardware_info: Value,
    #[serde(default)]
    pub agent_version: Option<String>,
    #[serde(default)]
    pub last_heartbeat_at: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub maintenance_mode: bool,
    #[serde(default)]
    pub active_session: Option<ActiveSession>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub games: Vec<GameAssignment>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceCommand {
    pub id: Uuid,
    pub pc_id: Uuid,
    pub command_type: String,
    #[serde(default)]
    pub payload: Value,
    pub status: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub sent_at: Option<String>,
    #[serde(default)]
    pub acknowledged_at: Option<String>,
    #[serde(default)]
    pub result: Option<Value>,
}

/// Tenant/café identity returned by `GET /device/me` and `/device/workspace`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct TenantInfo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct BranchInfo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceMeResponse {
    pub pc: PcSnapshot,
    #[serde(default)]
    pub pending_commands: Vec<DeviceCommand>,
    /// Café/workspace summary; optional for compatibility with older fakes.
    #[serde(default)]
    pub tenant: Option<TenantInfo>,
    #[serde(default)]
    pub branch: Option<BranchInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspacePc {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceGame {
    #[serde(default)]
    pub game_id: String,
    #[serde(default)]
    pub installation_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub artwork_url: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub exe_path: Option<String>,
    #[serde(default)]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub launch_args: Option<String>,
    #[serde(default)]
    pub path_source: Option<String>,
}

/// Response from `GET /device/workspace`: café metadata, station identity and
/// panel-assigned games with effective installation paths.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceResponse {
    #[serde(default)]
    pub tenant: TenantInfo,
    #[serde(default)]
    pub branch: BranchInfo,
    #[serde(default)]
    pub pc: Option<WorkspacePc>,
    #[serde(default)]
    pub games: Vec<WorkspaceGame>,
}

/// Request body for `POST /device/pair`. `Debug` never prints the pairing code.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairRequest {
    pub workspace_slug: String,
    pub code: String,
}

impl fmt::Debug for PairRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairRequest")
            .field("workspace_slug", &self.workspace_slug)
            .field("code", &"<redacted>")
            .finish()
    }
}

/// Response from `POST /device/pair`. Extra fields are ignored; `token` is
/// required. `Debug` never prints the returned raw device token.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairResponse {
    pub token: String,
}

impl fmt::Debug for PairResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairResponse")
            .field("token", &"<redacted>")
            .finish()
    }
}

/// Request body for `PUT /device/games/{game_id}/installation`. `Debug` never
/// prints the executable path or working directory.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameInstallationRequest {
    pub exe_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_args: Option<String>,
}

impl fmt::Debug for GameInstallationRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GameInstallationRequest")
            .field("exe_path", &"<redacted>")
            .field("working_dir", &"<redacted>")
            .field("launch_args", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GameInstallationResponse {
    #[serde(default)]
    pub game_id: String,
    #[serde(default)]
    pub installation_id: String,
    #[serde(default)]
    pub accepted: bool,
    #[serde(default)]
    pub path_source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AckRequest {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
}

/// Request body for `POST /device/staff-unlock`. `Debug` never prints the
/// password.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StaffUnlockRequest {
    pub email: String,
    pub password: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub duration_s: u32,
}

impl fmt::Debug for StaffUnlockRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StaffUnlockRequest")
            .field("email", &"<redacted>")
            .field("password", &"<redacted>")
            .field("reason", &self.reason)
            .field("duration_s", &self.duration_s)
            .finish()
    }
}

/// Request body for `POST /device/superadmin-unlock`. `Debug` never prints the
/// password.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SuperadminUnlockRequest {
    pub password: String,
    pub duration_s: u32,
}

impl fmt::Debug for SuperadminUnlockRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SuperadminUnlockRequest")
            .field("password", &"<redacted>")
            .field("duration_s", &self.duration_s)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StaffUnlockResponse {
    pub authorization_id: Uuid,
    pub pc_id: Uuid,
    pub tenant_id: Uuid,
    pub branch_id: Uuid,
    /// Owner membership recorded by the API. The superadmin endpoint returns
    /// `null` when the tenant has no active owner, so this is optional.
    #[serde(default)]
    pub staff_user_id: Option<Uuid>,
    pub staff_name: String,
    pub expires_at: String,
    pub server_time: String,
    pub duration_s: u32,
}

/// Request body for `POST /device/maintenance-event`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaintenanceEventRequest {
    pub event: String,
    pub authorization_id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MaintenanceEventResponse {
    pub received: bool,
    pub server_time: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Typed API failure mapped from the `{error:{code,message}}` envelope.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ApiError {
    #[error("unauthorized ({code}): {message}")]
    Unauthorized { code: String, message: String },
    #[error("not found ({code}): {message}")]
    NotFound { code: String, message: String },
    #[error("forbidden ({code}): {message}")]
    Forbidden { code: String, message: String },
    #[error("api unreachable: {message}")]
    Unavailable { message: String },
    #[error("rate limited ({code}): {message}")]
    RateLimited {
        code: String,
        message: String,
        retry_after: Option<Duration>,
    },
    #[error("server error ({status} {code}): {message}")]
    Server {
        status: u16,
        code: String,
        message: String,
        retry_after: Option<Duration>,
    },
    #[error("validation error ({status} {code}): {message}")]
    Validation {
        status: u16,
        code: String,
        message: String,
    },
    #[error("network error: {message}")]
    Network { message: String },
    #[error("invalid response: {message}")]
    InvalidResponse { message: String },
    #[error("invalid configuration: {message}")]
    Config { message: String },
}

impl ApiError {
    pub fn code(&self) -> &str {
        match self {
            ApiError::Unauthorized { code, .. }
            | ApiError::NotFound { code, .. }
            | ApiError::Forbidden { code, .. }
            | ApiError::RateLimited { code, .. }
            | ApiError::Server { code, .. }
            | ApiError::Validation { code, .. } => code,
            ApiError::Network { .. } => "network",
            ApiError::Unavailable { .. } => "api_unreachable",
            ApiError::InvalidResponse { .. } => "invalid_response",
            ApiError::Config { .. } => "config",
        }
    }

    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            ApiError::RateLimited { retry_after, .. } | ApiError::Server { retry_after, .. } => {
                *retry_after
            }
            _ => None,
        }
    }

    pub fn is_unauthorized(&self) -> bool {
        matches!(self, ApiError::Unauthorized { .. })
    }

    pub fn is_not_found(&self) -> bool {
        matches!(self, ApiError::NotFound { .. })
    }

    pub fn is_rate_limited(&self) -> bool {
        matches!(self, ApiError::RateLimited { .. })
    }

    pub fn is_forbidden(&self) -> bool {
        matches!(self, ApiError::Forbidden { .. })
    }

    pub fn is_unavailable(&self) -> bool {
        matches!(
            self,
            ApiError::Unavailable { .. } | ApiError::Network { .. } | ApiError::Server { .. }
        )
    }
}

/// Parses a `Retry-After` header value (delta seconds or HTTP date).
pub fn parse_retry_after(value: &str, now: DateTime<Utc>) -> Option<Duration> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    if let Ok(secs) = v.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(v) {
        let dt = dt.with_timezone(&Utc);
        let delta = dt.signed_duration_since(now);
        if delta.num_seconds() <= 0 {
            return Some(Duration::ZERO);
        }
        return delta.to_std().ok();
    }
    None
}

fn header_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, Utc::now()))
}

fn parse_error_body(bytes: &[u8], fallback: &str) -> ErrorBody {
    serde_json::from_slice::<ErrorEnvelope>(bytes)
        .map(|e| e.error)
        .unwrap_or_else(|_| ErrorBody {
            code: "unknown_error".to_string(),
            message: fallback.to_string(),
            details: None,
        })
}

fn map_error_response(
    status: StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: &[u8],
) -> ApiError {
    let parsed = parse_error_body(body, status.canonical_reason().unwrap_or("request failed"));
    let code = if parsed.code.is_empty() {
        "unknown_error".to_string()
    } else {
        parsed.code
    };
    let message = if parsed.message.is_empty() {
        status.to_string()
    } else {
        parsed.message
    };
    let retry_after = header_retry_after(headers);
    match status.as_u16() {
        401 => ApiError::Unauthorized { code, message },
        403 => ApiError::Forbidden { code, message },
        404 => ApiError::NotFound { code, message },
        429 => ApiError::RateLimited {
            code,
            message,
            retry_after,
        },
        400 | 409 | 422 => ApiError::Validation {
            status: status.as_u16(),
            code,
            message,
        },
        500..=599 => ApiError::Server {
            status: status.as_u16(),
            code,
            message,
            retry_after,
        },
        other => ApiError::Server {
            status: other,
            code,
            message,
            retry_after,
        },
    }
}

/// Maps HTTP responses for staff unlock/maintenance events to the stable
/// contract codes: 401 `invalid_credentials`, 403 `forbidden`, 429
/// `rate_limited`, 5xx/network `api_unreachable`.
fn map_staff_error_response(
    status: StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: &[u8],
) -> ApiError {
    let parsed = parse_error_body(body, status.canonical_reason().unwrap_or("request failed"));
    let message = if parsed.message.is_empty() {
        status.to_string()
    } else {
        parsed.message
    };
    let retry_after = header_retry_after(headers);
    match status.as_u16() {
        401 => ApiError::Unauthorized {
            code: "invalid_credentials".to_string(),
            message,
        },
        403 => ApiError::Forbidden {
            code: "forbidden".to_string(),
            message,
        },
        429 => ApiError::RateLimited {
            code: "rate_limited".to_string(),
            message,
            retry_after,
        },
        500..=599 => ApiError::Unavailable {
            message: format!("API returned {}: {}", status.as_u16(), message),
        },
        400..=499 => ApiError::Validation {
            status: status.as_u16(),
            code: if parsed.code.is_empty() {
                "invalid_request".to_string()
            } else {
                parsed.code
            },
            message,
        },
        other => ApiError::Unavailable {
            message: format!("API returned {other}: {message}"),
        },
    }
}

/// Device API surface used by the agent core and by test fakes.
#[async_trait]
pub trait DeviceApi: Send + Sync {
    async fn heartbeat(&self, request: HeartbeatRequest) -> Result<HeartbeatResponse, ApiError>;
    async fn me(&self) -> Result<DeviceMeResponse, ApiError>;
    async fn ack_command(
        &self,
        command_id: Uuid,
        request: AckRequest,
    ) -> Result<DeviceCommand, ApiError>;

    /// Exchanges a one-time pairing code for a raw device token via
    /// `POST /device/pair` without a device-token header. Default rejects so
    /// existing test fakes remain source-compatible.
    async fn pair(&self, _request: PairRequest) -> Result<PairResponse, ApiError> {
        Err(ApiError::Config {
            message: "pair is not supported by this API client".to_string(),
        })
    }

    /// Authorizes an audited staff maintenance window. Default rejects so
    /// existing test fakes remain source-compatible.
    async fn staff_unlock(
        &self,
        _request: StaffUnlockRequest,
    ) -> Result<StaffUnlockResponse, ApiError> {
        Err(ApiError::Config {
            message: "staff_unlock is not supported by this API client".to_string(),
        })
    }

    async fn superadmin_unlock(
        &self,
        _request: SuperadminUnlockRequest,
    ) -> Result<StaffUnlockResponse, ApiError> {
        Err(ApiError::Config {
            message: "superadmin_unlock is not supported by this API client".to_string(),
        })
    }

    async fn maintenance_event(
        &self,
        _request: MaintenanceEventRequest,
    ) -> Result<MaintenanceEventResponse, ApiError> {
        Err(ApiError::Config {
            message: "maintenance_event is not supported by this API client".to_string(),
        })
    }

    /// Loads `GET /device/workspace` (café metadata, station and panel games).
    /// Default rejects so existing test fakes remain source-compatible.
    async fn workspace(&self) -> Result<WorkspaceResponse, ApiError> {
        Err(ApiError::Config {
            message: "workspace is not supported by this API client".to_string(),
        })
    }

    /// Reports a device-observed game executable path via
    /// `PUT /device/games/{game_id}/installation`.
    async fn report_game_installation(
        &self,
        _game_id: &str,
        _request: GameInstallationRequest,
    ) -> Result<GameInstallationResponse, ApiError> {
        Err(ApiError::Config {
            message: "report_game_installation is not supported by this API client".to_string(),
        })
    }
}

/// HTTP implementation backed by `reqwest` with rustls.
pub struct HttpDeviceApi {
    client: reqwest::Client,
    base_url: String,
    token_header: Option<HeaderValue>,
}

impl fmt::Debug for HttpDeviceApi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpDeviceApi")
            .field("base_url", &self.base_url)
            .field("token_header", &"<redacted>")
            .finish()
    }
}

impl HttpDeviceApi {
    /// Creates an authenticated client. `base_url` may be either
    /// `http://host:port` or include the `/api/v1` suffix.
    pub fn new(base_url: &str, token: &str) -> Result<Self, ApiError> {
        Self::build(base_url, Some(token))
    }

    /// Creates a tokenless client for the one-time pairing exchange only.
    /// Regular device API calls reject when no device token is attached.
    pub fn new_unauthenticated(base_url: &str) -> Result<Self, ApiError> {
        Self::build(base_url, None)
    }

    fn build(base_url: &str, token: Option<&str>) -> Result<Self, ApiError> {
        let trimmed = base_url.trim().trim_end_matches('/');
        let parsed = Url::parse(trimmed).map_err(|e| ApiError::Config {
            message: format!("invalid API base URL: {e}"),
        })?;
        if parsed.scheme() != "http" && parsed.scheme() != "https" {
            return Err(ApiError::Config {
                message: "API base URL must use http or https".to_string(),
            });
        }
        if parsed.host_str().is_none() {
            return Err(ApiError::Config {
                message: "API base URL must include a host".to_string(),
            });
        }
        let token_header = match token {
            Some(token) => {
                let token = token.trim();
                if token.is_empty() {
                    return Err(ApiError::Config {
                        message: "device token must not be empty".to_string(),
                    });
                }
                let mut header = HeaderValue::from_str(token).map_err(|_| ApiError::Config {
                    message: "device token contains invalid characters".to_string(),
                })?;
                header.set_sensitive(true);
                Some(header)
            }
            None => None,
        };

        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

        let client = reqwest::Client::builder()
            .default_headers(headers)
            .timeout(DEFAULT_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(format!("ggclient-agent/{}", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| ApiError::Network {
                message: e.to_string(),
            })?;

        Ok(Self {
            client,
            base_url: trimmed.to_string(),
            token_header,
        })
    }

    fn device_url(&self, suffix: &str) -> String {
        if self.base_url.ends_with("/api/v1") {
            format!("{}/device/{}", self.base_url, suffix)
        } else {
            format!("{}/api/v1/device/{}", self.base_url, suffix)
        }
    }

    fn authenticated_request(
        &self,
        method: reqwest::Method,
        url: String,
    ) -> Result<reqwest::RequestBuilder, ApiError> {
        let token = self.token_header.as_ref().ok_or_else(|| ApiError::Config {
            message: "device token is required for this request".to_string(),
        })?;
        Ok(self
            .client
            .request(method, &url)
            .header(DEVICE_TOKEN_HEADER, token.clone())
            .header(CONTENT_TYPE, HeaderValue::from_static("application/json")))
    }

    async fn send_json<B: Serialize, R: for<'de> Deserialize<'de>>(
        &self,
        method: reqwest::Method,
        url: String,
        body: Option<&B>,
    ) -> Result<R, ApiError> {
        let mut req = self.authenticated_request(method, url)?;
        if let Some(body) = body {
            let encoded = serde_json::to_vec(body).map_err(|e| ApiError::InvalidResponse {
                message: e.to_string(),
            })?;
            req = req.body(encoded);
        }
        let resp = req.send().await.map_err(|e| ApiError::Network {
            message: strip_url(&e.to_string()),
        })?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.bytes().await.map_err(|e| ApiError::Network {
            message: strip_url(&e.to_string()),
        })?;
        if !status.is_success() {
            return Err(map_error_response(status, &headers, &bytes));
        }
        serde_json::from_slice::<R>(&bytes).map_err(|e| ApiError::InvalidResponse {
            message: e.to_string(),
        })
    }

    async fn send_staff_json<B: Serialize, R: for<'de> Deserialize<'de>>(
        &self,
        url: String,
        body: &B,
    ) -> Result<R, ApiError> {
        let encoded = serde_json::to_vec(body).map_err(|e| ApiError::InvalidResponse {
            message: e.to_string(),
        })?;
        let req = self
            .authenticated_request(reqwest::Method::POST, url)?
            .timeout(STAFF_UNLOCK_TIMEOUT)
            .body(encoded);
        let resp = req.send().await.map_err(|e| ApiError::Unavailable {
            message: strip_url(&e.to_string()),
        })?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.bytes().await.map_err(|e| ApiError::Unavailable {
            message: strip_url(&e.to_string()),
        })?;
        if !status.is_success() {
            return Err(map_staff_error_response(status, &headers, &bytes));
        }
        serde_json::from_slice::<R>(&bytes).map_err(|e| ApiError::InvalidResponse {
            message: e.to_string(),
        })
    }
}

fn strip_url(message: &str) -> String {
    // Avoid echoing the token or full URL in logs/errors; reqwest errors contain only the URL.
    message.replace('\n', " ").chars().take(240).collect()
}

#[async_trait]
impl DeviceApi for HttpDeviceApi {
    async fn heartbeat(&self, request: HeartbeatRequest) -> Result<HeartbeatResponse, ApiError> {
        self.send_json(
            reqwest::Method::POST,
            self.device_url("heartbeat"),
            Some(&request),
        )
        .await
    }

    async fn me(&self) -> Result<DeviceMeResponse, ApiError> {
        self.send_json::<Value, DeviceMeResponse>(reqwest::Method::GET, self.device_url("me"), None)
            .await
    }

    async fn ack_command(
        &self,
        command_id: Uuid,
        request: AckRequest,
    ) -> Result<DeviceCommand, ApiError> {
        self.send_json(
            reqwest::Method::POST,
            self.device_url(&format!("commands/{command_id}/ack")),
            Some(&request),
        )
        .await
    }

    async fn pair(&self, request: PairRequest) -> Result<PairResponse, ApiError> {
        let url = self.device_url("pair");
        let encoded = serde_json::to_vec(&request).map_err(|e| ApiError::InvalidResponse {
            message: e.to_string(),
        })?;
        // Deliberately bypass `authenticated_request`: pairing carries no
        // device token and must never attach X-Device-Token.
        let req = self
            .client
            .post(&url)
            .header(CONTENT_TYPE, HeaderValue::from_static("application/json"))
            .body(encoded);
        let resp = req.send().await.map_err(|e| ApiError::Network {
            message: strip_url(&e.to_string()),
        })?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.bytes().await.map_err(|e| ApiError::Network {
            message: strip_url(&e.to_string()),
        })?;
        if !status.is_success() {
            return Err(map_error_response(status, &headers, &bytes));
        }
        let parsed: PairResponse =
            serde_json::from_slice(&bytes).map_err(|e| ApiError::InvalidResponse {
                message: e.to_string(),
            })?;
        let token = parsed.token.trim();
        if token.is_empty() || token.len() > 4096 || token.chars().any(char::is_control) {
            return Err(ApiError::InvalidResponse {
                message: "pair response token is invalid".to_string(),
            });
        }
        Ok(parsed)
    }

    async fn staff_unlock(
        &self,
        request: StaffUnlockRequest,
    ) -> Result<StaffUnlockResponse, ApiError> {
        self.send_staff_json(self.device_url("staff-unlock"), &request)
            .await
    }

    async fn superadmin_unlock(
        &self,
        request: SuperadminUnlockRequest,
    ) -> Result<StaffUnlockResponse, ApiError> {
        self.send_staff_json(self.device_url("superadmin-unlock"), &request)
            .await
    }

    async fn maintenance_event(
        &self,
        request: MaintenanceEventRequest,
    ) -> Result<MaintenanceEventResponse, ApiError> {
        self.send_staff_json(self.device_url("maintenance-event"), &request)
            .await
    }

    async fn workspace(&self) -> Result<WorkspaceResponse, ApiError> {
        self.send_json::<Value, WorkspaceResponse>(
            reqwest::Method::GET,
            self.device_url("workspace"),
            None,
        )
        .await
    }

    async fn report_game_installation(
        &self,
        game_id: &str,
        request: GameInstallationRequest,
    ) -> Result<GameInstallationResponse, ApiError> {
        self.send_json(
            reqwest::Method::PUT,
            self.device_url(&format!("games/{game_id}/installation")),
            Some(&request),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    use super::*;

    struct CapturedRequest {
        method: String,
        path: String,
        token: Option<String>,
        body: String,
    }

    type Responder =
        Box<dyn Fn(CapturedRequest) -> (u16, Vec<(String, String)>, String) + Send + Sync>;

    struct StubServer {
        addr: String,
        captured: Arc<Mutex<Vec<CapturedRequest>>>,
        stopping: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl StubServer {
        fn start(responder: Responder) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
            let addr = listener.local_addr().unwrap().to_string();
            let captured: Arc<Mutex<Vec<CapturedRequest>>> = Arc::new(Mutex::new(Vec::new()));
            let captured_thread = Arc::clone(&captured);
            let stopping = Arc::new(AtomicBool::new(false));
            let stopping_thread = Arc::clone(&stopping);
            let handle = thread::spawn(move || {
                for stream in listener.incoming() {
                    if stopping_thread.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut stream) = stream else { break };
                    if let Some(req) = read_http_request(&mut stream) {
                        captured_thread.lock().unwrap().push(CapturedRequest {
                            method: req.0.clone(),
                            path: req.1.clone(),
                            token: req.2.clone(),
                            body: req.3.clone(),
                        });
                        let (status, headers, body) = responder(CapturedRequest {
                            method: req.0,
                            path: req.1,
                            token: req.2,
                            body: req.3,
                        });
                        let reason = match status {
                            200 => "OK",
                            401 => "Unauthorized",
                            404 => "Not Found",
                            422 => "Unprocessable Entity",
                            429 => "Too Many Requests",
                            500 => "Internal Server Error",
                            _ => "Status",
                        };
                        let mut out = format!(
                            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                            body.len()
                        );
                        for (k, v) in headers {
                            out.push_str(&format!("{k}: {v}\r\n"));
                        }
                        out.push_str("\r\n");
                        out.push_str(&body);
                        let _ = stream.write_all(out.as_bytes());
                        let _ = stream.flush();
                    }
                }
            });
            Self {
                addr,
                captured,
                stopping,
                handle: Some(handle),
            }
        }

        fn base_url(&self) -> String {
            format!("http://{}", self.addr)
        }
    }

    impl Drop for StubServer {
        fn drop(&mut self) {
            // Mark the server as stopping and wake a blocked accept() so the
            // background thread exits promptly.
            self.stopping.store(true, Ordering::SeqCst);
            if let Ok(wake) = TcpStream::connect(&self.addr) {
                let _ = wake.shutdown(std::net::Shutdown::Both);
            }
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn read_http_request(
        stream: &mut TcpStream,
    ) -> Option<(String, String, Option<String>, String)> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        let header_end;
        loop {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = find_subsequence(&buf, b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
            if buf.len() > 64 * 1024 {
                return None;
            }
        }
        let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let mut lines = headers.lines();
        let request_line = lines.next()?;
        let mut parts = request_line.split_whitespace();
        let method = parts.next()?.to_string();
        let path = parts.next()?.to_string();
        let mut token = None;
        let mut content_length = 0usize;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                let k = k.trim().to_ascii_lowercase();
                let v = v.trim();
                if k == "x-device-token" {
                    token = Some(v.to_string());
                } else if k == "content-length" {
                    content_length = v.parse().unwrap_or(0);
                }
            }
        }
        while buf.len() < header_end + content_length {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let body =
            String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_length)])
                .to_string();
        Some((method, path, token, body))
    }

    fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }

    fn api_with(responder: Responder) -> (StubServer, HttpDeviceApi) {
        let server = StubServer::start(responder);
        let api = HttpDeviceApi::new(&server.base_url(), "ggdev_secret_token").expect("api");
        (server, api)
    }

    const PC_JSON: &str = r#"{
        "id":"11111111-1111-4111-8111-111111111111",
        "tenant_id":"22222222-2222-4222-8222-222222222222",
        "branch_id":"33333333-3333-4333-8333-333333333333",
        "name":"Real-PC-1","status":"available","is_simulated":false,"enrolled":true,
        "hardware_info":{"cpu":"Ryzen"},"agent_version":"0.1.0","last_heartbeat_at":"2026-12-20T10:00:00Z",
        "enabled":true,"maintenance_mode":false,"active_session":null,
        "created_at":"2026-12-20T09:00:00Z","updated_at":"2026-12-20T10:00:00Z",
        "games":[{"pc_id":"11111111-1111-4111-8111-111111111111","game_id":"44444444-4444-4444-8444-444444444444",
          "name":"Counter Strike","artwork_url":"/uploads/games/a.png","description":null,"enabled":true,
          "exe_path":"C:\\Games\\cs.exe","launch_args":"-console","working_dir":"C:\\Games","is_installed":true,
          "updated_at":"2026-12-20T09:00:00Z"}]
    }"#;

    #[tokio::test]
    async fn heartbeat_sends_device_header_and_parses_response() {
        let (server, api) = api_with(Box::new(|_req| {
            (
                200,
                vec![],
                r#"{"pc_id":"11111111-1111-4111-8111-111111111111","status":"available","received_at":"2026-12-20T10:00:00Z"}"#.to_string(),
            )
        }));
        let resp = api
            .heartbeat(HeartbeatRequest {
                agent_version: Some("0.1.0".to_string()),
                hardware_info: Some(serde_json::json!({"cpu":"Ryzen"})),
            })
            .await
            .expect("heartbeat");
        assert_eq!(resp.status, "available");
        assert_eq!(
            resp.pc_id.to_string(),
            "11111111-1111-4111-8111-111111111111"
        );
        let captured = server.captured.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].method, "POST");
        assert_eq!(captured[0].path, "/api/v1/device/heartbeat");
        assert_eq!(captured[0].token.as_deref(), Some("ggdev_secret_token"));
        let body: Value = serde_json::from_str(&captured[0].body).unwrap();
        assert_eq!(body["agent_version"], "0.1.0");
    }

    #[tokio::test]
    async fn pair_posts_without_auth_token_and_requires_token_field() {
        let (server, api) = api_with(Box::new(|_req| {
            (
                200,
                vec![],
                r#"{"token":"ggdev_paired_raw_token","pc":{"id":"11111111-1111-4111-8111-111111111111","name":"Station 04","tenant_id":"22222222-2222-4222-8222-222222222222","branch_id":"33333333-3333-4333-8333-333333333333"},"workspace":{"slug":"neon-arcade","name":"Neon Arcade"},"extra":true}"#
                    .to_string(),
            )
        }));
        let request = PairRequest {
            workspace_slug: "neon-arcade".into(),
            code: "123456".into(),
        };
        let debug = format!("{request:?}");
        assert!(!debug.contains("123456"));
        assert!(debug.contains("redacted"));
        let response = api.pair(request).await.expect("pair");
        assert_eq!(response.token, "ggdev_paired_raw_token");
        assert!(!format!("{response:?}").contains("ggdev_paired_raw_token"));
        {
            let captured = server.captured.lock().unwrap();
            assert_eq!(captured.len(), 1);
            assert_eq!(captured[0].method, "POST");
            assert_eq!(captured[0].path, "/api/v1/device/pair");
            // Pairing must never attach X-Device-Token, even on an
            // otherwise-authenticated client.
            assert_eq!(captured[0].token, None);
            let body: Value = serde_json::from_str(&captured[0].body).unwrap();
            assert_eq!(
                body,
                serde_json::json!({"workspace_slug":"neon-arcade","code":"123456"})
            );
        }

        // A tokenless client accepts a base URL that already ends in /api/v1.
        let server = StubServer::start(Box::new(|_req| {
            (
                200,
                vec![],
                r#"{"token":"ggdev_paired_suffix_token"}"#.to_string(),
            )
        }));
        let api = HttpDeviceApi::new_unauthenticated(&format!("{}/api/v1/", server.base_url()))
            .expect("pairing api");
        let response = api
            .pair(PairRequest {
                workspace_slug: "neon-arcade".into(),
                code: "012345".into(),
            })
            .await
            .expect("pair with suffix");
        assert_eq!(response.token, "ggdev_paired_suffix_token");
        {
            let captured = server.captured.lock().unwrap();
            assert_eq!(captured[0].path, "/api/v1/device/pair");
            assert_eq!(captured[0].token, None);
        }

        // The response must contain a usable token; extra fields are tolerated.
        for bad in [
            r#"{"pc":{},"workspace":{}}"#,
            r#"{"token":"   "}"#,
            r#"{"token":"bad\ntoken"}"#,
        ] {
            let body = bad.to_string();
            let (_server, _api) = api_with(Box::new(move |_| (200, vec![], body.clone())));
            let api = HttpDeviceApi::new_unauthenticated(&_server.base_url()).unwrap();
            let err = api
                .pair(PairRequest {
                    workspace_slug: "neon-arcade".into(),
                    code: "123456".into(),
                })
                .await
                .unwrap_err();
            assert!(
                matches!(err, ApiError::InvalidResponse { .. }),
                "unexpected error for {bad}: {err:?}"
            );
            assert!(!err.to_string().contains("123456"));
            assert!(!err.to_string().contains("bad\ntoken"));
        }

        // HTTP contract errors retain their typed code for the agent to map
        // to generic user-facing failures.
        let (_server, api) = api_with(Box::new(|_| {
            (
                403,
                vec![],
                r#"{"error":{"code":"forbidden","message":"Code expired"}}"#.to_string(),
            )
        }));
        let err = api
            .pair(PairRequest {
                workspace_slug: "neon-arcade".into(),
                code: "123456".into(),
            })
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Forbidden { ref code, .. } if code == "forbidden"));
    }

    #[tokio::test]
    async fn me_parses_pc_games_and_commands_and_handles_api_v1_base() {
        let (server, _api) = api_with(Box::new(|_req| {
            (
                200,
                vec![],
                format!(
                    r#"{{"pc":{PC_JSON},"pending_commands":[{{"id":"55555555-5555-4555-8555-555555555555","pc_id":"11111111-1111-4111-8111-111111111111","command_type":"sync_games","payload":{{}},"status":"pending","created_at":"2026-12-20T10:00:00Z","sent_at":null,"acknowledged_at":null,"result":null}}]}}"#
                ),
            )
        }));
        let api = HttpDeviceApi::new(
            &format!("{}/api/v1/", server.base_url()),
            "ggdev_secret_token",
        )
        .unwrap();
        let me = api.me().await.expect("me");
        assert_eq!(me.pc.name, "Real-PC-1");
        assert_eq!(me.pc.games.len(), 1);
        assert_eq!(me.pc.games[0].name, "Counter Strike");
        assert_eq!(me.pc.games[0].working_dir.as_deref(), Some("C:\\Games"));
        assert_eq!(me.pending_commands.len(), 1);
        assert_eq!(me.pending_commands[0].command_type, "sync_games");
        assert_eq!(server.captured.lock().unwrap()[0].path, "/api/v1/device/me");
        assert_eq!(server.captured.lock().unwrap()[0].method, "GET");
    }

    #[tokio::test]
    async fn ack_posts_success_and_result() {
        let (server, api) = api_with(Box::new(|_req| {
            (
                200,
                vec![],
                r#"{"id":"55555555-5555-4555-8555-555555555555","pc_id":"11111111-1111-4111-8111-111111111111","command_type":"sync_games","payload":{},"status":"acknowledged","created_at":"2026-12-20T10:00:00Z","sent_at":null,"acknowledged_at":"2026-12-20T10:01:00Z","result":{"count":1}}"#.to_string(),
            )
        }));
        let id = Uuid::parse_str("55555555-5555-4555-8555-555555555555").unwrap();
        let cmd = api
            .ack_command(
                id,
                AckRequest {
                    success: true,
                    result: Some(serde_json::json!({"count":1})),
                },
            )
            .await
            .expect("ack");
        assert_eq!(cmd.status, "acknowledged");
        assert_eq!(cmd.result.unwrap()["count"], 1);
        let captured = server.captured.lock().unwrap();
        assert_eq!(
            captured[0].path,
            format!("/api/v1/device/commands/{id}/ack")
        );
        let body: Value = serde_json::from_str(&captured[0].body).unwrap();
        assert_eq!(body["success"], true);
        assert_eq!(body["result"]["count"], 1);
    }

    #[tokio::test]
    async fn maps_401_404_422_429_500_and_retry_after() {
        // 401 Unauthorized
        let (_s, api) = api_with(Box::new(|_| {
            (
                401,
                vec![],
                r#"{"error":{"code":"unauthorized","message":"Invalid device token"}}"#.to_string(),
            )
        }));
        let err = api.me().await.unwrap_err();
        assert!(matches!(err, ApiError::Unauthorized { ref code, .. } if code == "unauthorized"));

        // 404 NotFound
        let (_s, api) = api_with(Box::new(|_| {
            (
                404,
                vec![],
                r#"{"error":{"code":"command_not_found","message":"Command not found"}}"#
                    .to_string(),
            )
        }));
        let err = api.me().await.unwrap_err();
        assert!(matches!(err, ApiError::NotFound { ref code, .. } if code == "command_not_found"));

        // 422 Validation
        let (_s, api) = api_with(Box::new(|_| {
            (
                422,
                vec![],
                r#"{"error":{"code":"validation_error","message":"Bad payload"}}"#.to_string(),
            )
        }));
        let err = api.me().await.unwrap_err();
        assert!(
            matches!(err, ApiError::Validation { status: 422, ref code, .. } if code == "validation_error")
        );

        // 429 RateLimited with Retry-After seconds
        let (_s, api) = api_with(Box::new(|_| {
            (
                429,
                vec![("Retry-After".to_string(), "7".to_string())],
                r#"{"error":{"code":"rate_limited","message":"Slow down"}}"#.to_string(),
            )
        }));
        let err = api.me().await.unwrap_err();
        match err {
            ApiError::RateLimited {
                code, retry_after, ..
            } => {
                assert_eq!(code, "rate_limited");
                assert_eq!(retry_after, Some(Duration::from_secs(7)));
            }
            other => panic!("unexpected error: {other:?}"),
        }

        // 500 Server with Retry-After HTTP date
        let future = Utc::now() + chrono::Duration::seconds(30);
        let http_date = future.format("%a, %d %b %Y %H:%M:%S GMT").to_string();
        let date_clone = http_date.clone();
        let (_s, api) = api_with(Box::new(move |_| {
            (
                500,
                vec![("Retry-After".to_string(), date_clone.clone())],
                r#"{"error":{"code":"internal_error","message":"Oops"}}"#.to_string(),
            )
        }));
        let err = api.me().await.unwrap_err();
        match err {
            ApiError::Server {
                status,
                code,
                retry_after,
                ..
            } => {
                assert_eq!(status, 500);
                assert_eq!(code, "internal_error");
                let ra = retry_after.expect("retry-after parsed");
                assert!(
                    ra.as_secs() <= 30 && ra.as_secs() >= 25,
                    "unexpected retry after {ra:?}"
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn maps_network_and_malformed_response_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let api = HttpDeviceApi::new(&format!("http://{addr}"), "ggdev_secret_token").unwrap();
        let err = api.me().await.unwrap_err();
        assert!(matches!(err, ApiError::Network { .. }), "got {err:?}");

        let (_s, api) = api_with(Box::new(|_| (200, vec![], "not json".to_string())));
        let err = api.me().await.unwrap_err();
        assert!(
            matches!(err, ApiError::InvalidResponse { .. }),
            "got {err:?}"
        );
    }

    #[test]
    fn retry_after_parser_and_debug_redaction() {
        let now = DateTime::parse_from_rfc3339("2026-12-20T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(parse_retry_after("12", now), Some(Duration::from_secs(12)));
        assert_eq!(parse_retry_after("bogus", now), None);
        let date = DateTime::parse_from_rfc2822("Sun, 20 Dec 2026 10:00:30 GMT")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            parse_retry_after("Sun, 20 Dec 2026 10:00:30 GMT", now),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            parse_retry_after("Sun, 20 Dec 2026 09:59:30 GMT", now),
            Some(Duration::ZERO)
        );
        let _ = date;

        let api = HttpDeviceApi::new("http://127.0.0.1:9", "ggdev_top_secret").unwrap();
        let debug = format!("{api:?}");
        assert!(!debug.contains("ggdev_top_secret"));
        assert!(debug.contains("redacted"));
        assert!(HttpDeviceApi::new("ftp://example.com", "x").is_err());
        assert!(HttpDeviceApi::new("http://example.com", "").is_err());
    }

    #[tokio::test]
    async fn staff_unlock_posts_credentials_and_parses_response() {
        let (server, api) = api_with(Box::new(|_req| {
            (
                200,
                vec![],
                r#"{"authorization_id":"11111111-1111-4111-8111-111111111111","pc_id":"22222222-2222-4222-8222-222222222222","tenant_id":"33333333-3333-4333-8333-333333333333","branch_id":"44444444-4444-4444-8444-444444444444","staff_user_id":"55555555-5555-4555-8555-555555555555","staff_name":"Tech","expires_at":"2026-12-21T00:15:00Z","server_time":"2026-12-21T00:00:00Z","duration_s":900}"#.to_string(),
            )
        }));
        let request = StaffUnlockRequest {
            email: "tech@example.com".into(),
            password: "super-secret-password".into(),
            reason: Some("GPU swap".into()),
            duration_s: 900,
        };
        assert!(!format!("{request:?}").contains("super-secret-password"));
        let resp = api.staff_unlock(request).await.expect("staff unlock");
        assert_eq!(resp.staff_name, "Tech");
        assert_eq!(resp.duration_s, 900);
        let captured = server.captured.lock().unwrap();
        assert_eq!(captured[0].method, "POST");
        assert_eq!(captured[0].path, "/api/v1/device/staff-unlock");
        assert_eq!(captured[0].token.as_deref(), Some("ggdev_secret_token"));
        let body: Value = serde_json::from_str(&captured[0].body).unwrap();
        assert_eq!(body["email"], "tech@example.com");
        assert_eq!(body["duration_s"], 900);
        assert_eq!(body["reason"], "GPU swap");
    }

    #[tokio::test]
    async fn staff_unlock_maps_contract_errors() {
        // 401 -> invalid_credentials
        let (_s, api) = api_with(Box::new(|_| {
            (
                401,
                vec![],
                r#"{"error":{"code":"invalid_credentials","message":"Invalid email or password"}}"#
                    .to_string(),
            )
        }));
        let err = api
            .staff_unlock(StaffUnlockRequest {
                email: "a@b.co".into(),
                password: "bad".into(),
                reason: None,
                duration_s: 900,
            })
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::Unauthorized { ref code, .. } if code == "invalid_credentials"),
            "{err:?}"
        );

        // 403 -> forbidden
        let (_s, api) = api_with(Box::new(|_| {
            (
                403,
                vec![],
                r#"{"error":{"code":"forbidden","message":"No"}}"#.to_string(),
            )
        }));
        let err = api
            .staff_unlock(StaffUnlockRequest {
                email: "a@b.co".into(),
                password: "x".into(),
                reason: None,
                duration_s: 300,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Forbidden { ref code, .. } if code == "forbidden"));
        assert_eq!(err.code(), "forbidden");
        assert!(err.is_forbidden());

        // 429 -> rate_limited
        let (_s, api) = api_with(Box::new(|_| {
            (
                429,
                vec![("Retry-After".to_string(), "3".to_string())],
                r#"{"error":{"code":"rate_limited","message":"Slow down"}}"#.to_string(),
            )
        }));
        let err = api
            .staff_unlock(StaffUnlockRequest {
                email: "a@b.co".into(),
                password: "x".into(),
                reason: None,
                duration_s: 300,
            })
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::RateLimited { ref code, .. } if code == "rate_limited"),
            "{err:?}"
        );
        assert_eq!(err.code(), "rate_limited");

        // 500 -> api_unreachable
        let (_s, api) = api_with(Box::new(|_| {
            (
                500,
                vec![],
                r#"{"error":{"code":"internal_error","message":"Oops"}}"#.to_string(),
            )
        }));
        let err = api
            .staff_unlock(StaffUnlockRequest {
                email: "a@b.co".into(),
                password: "x".into(),
                reason: None,
                duration_s: 300,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Unavailable { .. }), "{err:?}");
        assert_eq!(err.code(), "api_unreachable");

        // Network failure -> api_unreachable
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let api = HttpDeviceApi::new(&format!("http://{addr}"), "ggdev_secret_token").unwrap();
        let err = api
            .maintenance_event(MaintenanceEventRequest {
                event: "failed".into(),
                authorization_id: Uuid::new_v4(),
                detail: None,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Unavailable { .. }), "{err:?}");
        assert_eq!(err.code(), "api_unreachable");
    }

    #[tokio::test]
    async fn superadmin_unlock_posts_password_and_parses_response() {
        let (server, api) = api_with(Box::new(|_req| {
            (
                200,
                vec![],
                r#"{"authorization_id":"11111111-1111-4111-8111-111111111111","pc_id":"22222222-2222-4222-8222-222222222222","tenant_id":"33333333-3333-4333-8333-333333333333","branch_id":"44444444-4444-4444-8444-444444444444","staff_user_id":null,"staff_name":"Super admin","expires_at":"2026-12-21T00:15:00Z","server_time":"2026-12-21T00:00:00Z","duration_s":900}"#.to_string(),
            )
        }));
        let request = SuperadminUnlockRequest {
            password: "super-secret-password".into(),
            duration_s: 900,
        };
        let debug = format!("{request:?}");
        assert!(!debug.contains("super-secret-password"));
        assert!(debug.contains("redacted"));
        let resp = api
            .superadmin_unlock(request)
            .await
            .expect("superadmin unlock");
        assert_eq!(resp.staff_name, "Super admin");
        assert_eq!(resp.duration_s, 900);
        assert!(resp.staff_user_id.is_none());

        let captured = server.captured.lock().unwrap();
        assert_eq!(captured[0].method, "POST");
        assert_eq!(captured[0].path, "/api/v1/device/superadmin-unlock");
        assert_eq!(captured[0].token.as_deref(), Some("ggdev_secret_token"));
        let body: Value = serde_json::from_str(&captured[0].body).unwrap();
        let map = body.as_object().unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(body["password"], "super-secret-password");
        assert_eq!(body["duration_s"], 900);
    }

    #[tokio::test]
    async fn superadmin_unlock_maps_contract_errors_without_leaking_password() {
        // 401 -> invalid_credentials (API message preserved, password absent)
        let (_s, api) = api_with(Box::new(|_| {
            (
                401,
                vec![],
                r#"{"error":{"code":"invalid_credentials","message":"Incorrect super admin password."}}"#
                    .to_string(),
            )
        }));
        let err = api
            .superadmin_unlock(SuperadminUnlockRequest {
                password: "wrong-superadmin-password".into(),
                duration_s: 900,
            })
            .await
            .unwrap_err();
        assert!(
            matches!(
                &err,
                ApiError::Unauthorized { code, message, .. }
                    if code == "invalid_credentials"
                        && message == "Incorrect super admin password."
            ),
            "{err:?}"
        );
        assert_eq!(err.code(), "invalid_credentials");
        assert!(!err.to_string().contains("wrong-superadmin-password"));

        // 403 -> forbidden
        let (_s, api) = api_with(Box::new(|_| {
            (
                403,
                vec![],
                r#"{"error":{"code":"forbidden","message":"No"}}"#.to_string(),
            )
        }));
        let err = api
            .superadmin_unlock(SuperadminUnlockRequest {
                password: "wrong-superadmin-password".into(),
                duration_s: 900,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Forbidden { ref code, .. } if code == "forbidden"));
        assert_eq!(err.code(), "forbidden");
        assert!(err.is_forbidden());

        // 429 -> rate_limited
        let (_s, api) = api_with(Box::new(|_| {
            (
                429,
                vec![("Retry-After".to_string(), "3".to_string())],
                r#"{"error":{"code":"rate_limited","message":"Slow down"}}"#.to_string(),
            )
        }));
        let err = api
            .superadmin_unlock(SuperadminUnlockRequest {
                password: "wrong-superadmin-password".into(),
                duration_s: 900,
            })
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::RateLimited { ref code, .. } if code == "rate_limited"),
            "{err:?}"
        );
        assert_eq!(err.code(), "rate_limited");

        // 500 -> api_unreachable
        let (_s, api) = api_with(Box::new(|_| {
            (
                500,
                vec![],
                r#"{"error":{"code":"internal_error","message":"Oops"}}"#.to_string(),
            )
        }));
        let err = api
            .superadmin_unlock(SuperadminUnlockRequest {
                password: "wrong-superadmin-password".into(),
                duration_s: 900,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::Unavailable { .. }), "{err:?}");
        assert_eq!(err.code(), "api_unreachable");
    }

    #[tokio::test]
    async fn maintenance_event_posts_and_never_leaks_password_debug() {
        let (server, api) = api_with(Box::new(|_| {
            (
                200,
                vec![],
                r#"{"received":true,"server_time":"2026-12-21T00:00:00Z"}"#.to_string(),
            )
        }));
        let authorization_id = Uuid::parse_str("11111111-1111-4111-8111-111111111111").unwrap();
        let resp = api
            .maintenance_event(MaintenanceEventRequest {
                event: "started".into(),
                authorization_id,
                detail: Some("auto logon disabled".into()),
            })
            .await
            .expect("maintenance event");
        assert!(resp.received);
        let captured = server.captured.lock().unwrap();
        assert_eq!(captured[0].path, "/api/v1/device/maintenance-event");
        let body: Value = serde_json::from_str(&captured[0].body).unwrap();
        assert_eq!(body["event"], "started");
        assert_eq!(body["authorization_id"], authorization_id.to_string());

        let debug = format!(
            "{:?}",
            StaffUnlockRequest {
                email: "a@b.co".into(),
                password: "leaky-password".into(),
                reason: None,
                duration_s: 900,
            }
        );
        assert!(!debug.contains("leaky-password"));
    }

    #[tokio::test]
    async fn me_parses_tenant_and_branch_and_missing_fields_default() {
        let (_s, api) = api_with(Box::new(|_req| {
            (
                200,
                vec![],
                format!(
                    r#"{{"pc":{PC_JSON},"pending_commands":[],"tenant":{{"id":"22222222-2222-4222-8222-222222222222","name":"Neon Arcade","slug":"neon-arcade","currency":"USD","timezone":"Asia/Kolkata"}},"branch":{{"id":"33333333-3333-4333-8333-333333333333","name":"Downtown"}}}}"#
                ),
            )
        }));
        let me = api.me().await.expect("me");
        let tenant = me.tenant.expect("tenant");
        assert_eq!(tenant.name, "Neon Arcade");
        assert_eq!(tenant.slug, "neon-arcade");
        assert_eq!(tenant.currency.as_deref(), Some("USD"));
        assert_eq!(tenant.timezone.as_deref(), Some("Asia/Kolkata"));
        assert_eq!(me.branch.unwrap().name, "Downtown");

        // Older payload without tenant/branch still parses.
        let (_s2, api2) = api_with(Box::new(|_| {
            (
                200,
                vec![],
                format!(r#"{{"pc":{PC_JSON},"pending_commands":[]}}"#),
            )
        }));
        let me2 = api2.me().await.expect("me legacy");
        assert!(me2.tenant.is_none());
        assert!(me2.branch.is_none());
    }

    #[tokio::test]
    async fn workspace_get_parses_tenant_pc_and_games() {
        let (server, api) = api_with(Box::new(|_req| {
            (
                200,
                vec![],
                r#"{
                  "tenant":{"id":"22222222-2222-4222-8222-222222222222","name":"Neon Arcade","slug":"neon-arcade","currency":"USD","timezone":"UTC"},
                  "branch":{"id":"33333333-3333-4333-8333-333333333333","name":"Downtown"},
                  "pc":{"id":"11111111-1111-4111-8111-111111111111","name":"Station 04"},
                  "games":[
                    {"game_id":"44444444-4444-4444-8444-000000000001","installation_id":"66666666-6666-4666-8666-000000000001","name":"Valorant","artwork_url":"https://cdn.example/v.png","description":"Tactical","enabled":true,"exe_path":"C:\\Games\\valorant.exe","working_dir":"C:\\Games","launch_args":"-fullscreen","path_source":"panel"},
                    {"game_id":"44444444-4444-4444-8444-000000000002","installation_id":"66666666-6666-4666-8666-000000000002","name":"No path","artwork_url":null,"description":null,"enabled":false,"exe_path":null,"working_dir":null,"launch_args":null,"path_source":null}
                  ]
                }"#
                .to_string(),
            )
        }));
        let workspace = api.workspace().await.expect("workspace");
        assert_eq!(workspace.tenant.name, "Neon Arcade");
        assert_eq!(workspace.branch.name, "Downtown");
        assert_eq!(workspace.pc.unwrap().name, "Station 04");
        assert_eq!(workspace.games.len(), 2);
        assert_eq!(workspace.games[0].name, "Valorant");
        assert_eq!(workspace.games[0].path_source.as_deref(), Some("panel"));
        assert_eq!(workspace.games[0].working_dir.as_deref(), Some("C:\\Games"));
        assert!(!workspace.games[1].enabled);
        assert!(workspace.games[1].exe_path.is_none());

        let captured = server.captured.lock().unwrap();
        assert_eq!(captured[0].method, "GET");
        assert_eq!(captured[0].path, "/api/v1/device/workspace");
        assert_eq!(captured[0].token.as_deref(), Some("ggdev_secret_token"));
        assert!(captured[0].body.is_empty());
    }

    #[tokio::test]
    async fn report_game_installation_puts_path_and_maps_contract_errors() {
        let (server, api) = api_with(Box::new(|_req| {
            (
                200,
                vec![],
                r#"{"game_id":"44444444-4444-4444-8444-000000000001","installation_id":"66666666-6666-4666-8666-000000000001","accepted":true,"path_source":"device"}"#.to_string(),
            )
        }));
        let request = GameInstallationRequest {
            exe_path: "D:\\Arcade\\Valorant\\valorant.exe".into(),
            working_dir: Some("D:\\Arcade\\Valorant".into()),
            launch_args: Some("-fullscreen".into()),
        };
        let debug = format!("{request:?}");
        assert!(!debug.contains("valorant.exe"));
        assert!(!debug.contains("D:\\Arcade"));
        assert!(debug.contains("redacted"));
        let resp = api
            .report_game_installation("44444444-4444-4444-8444-000000000001", request)
            .await
            .expect("report installation");
        assert!(resp.accepted);
        assert_eq!(resp.path_source.as_deref(), Some("device"));
        assert_eq!(resp.game_id, "44444444-4444-4444-8444-000000000001");
        {
            let captured = server.captured.lock().unwrap();
            assert_eq!(captured[0].method, "PUT");
            assert_eq!(
                captured[0].path,
                "/api/v1/device/games/44444444-4444-4444-8444-000000000001/installation"
            );
            let body: Value = serde_json::from_str(&captured[0].body).unwrap();
            assert_eq!(body["exe_path"], "D:\\Arcade\\Valorant\\valorant.exe");
            assert_eq!(body["working_dir"], "D:\\Arcade\\Valorant");
            assert_eq!(body["launch_args"], "-fullscreen");
        }

        // 404 -> typed NotFound (game not assigned to this device).
        let (_s, api) = api_with(Box::new(|_| {
            (
                404,
                vec![],
                r#"{"error":{"code":"not_found","message":"Game installation not found"}}"#
                    .to_string(),
            )
        }));
        let err = api
            .report_game_installation(
                "44444444-4444-4444-8444-000000000001",
                GameInstallationRequest {
                    exe_path: "/opt/game.exe".into(),
                    working_dir: None,
                    launch_args: None,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::NotFound { ref code, .. } if code == "not_found"));
        assert!(err.is_not_found());

        // 422 -> typed Validation.
        let (_s, api) = api_with(Box::new(|_| {
            (
                422,
                vec![],
                r#"{"error":{"code":"invalid_path","message":"Path is invalid"}}"#.to_string(),
            )
        }));
        let err = api
            .report_game_installation(
                "44444444-4444-4444-8444-000000000001",
                GameInstallationRequest {
                    exe_path: "relative.exe".into(),
                    working_dir: None,
                    launch_args: None,
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::Validation { status: 422, ref code, .. } if code == "invalid_path")
        );
    }
}
