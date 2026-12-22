use async_trait::async_trait;
use serde_json::Value;

use crate::{
    CheckForUpdatesResult, EmptyParams, EndMaintenanceResult, GetLockdownStatusResult,
    GetStatusResult, IpcError, LaunchGameParams, LaunchGameResult, ListGamesResult,
    LockdownApplyParams, LockdownApplyResult, LockdownRemoveResult, LockdownStatusResult,
    PingResult, Request, Response, SetupCompleteParams, SetupCompleteResult, SetupConnectParams,
    SetupConnectResult, SetupGamesResult, SetupSetGamePathParams, SetupSetGamePathResult,
    SetupStateResult, StaffLockResult, StaffUnlockParams, StaffUnlockResult,
    SuperadminUnlockParams, AGENT_VERSION, CLIENT_KIND_ADMIN, CLIENT_KIND_KIOSK,
};

/// Local audit sink for IPC handshakes/requests. Never receives secrets.
pub trait JournalSink: Send + Sync {
    fn record(&self, event_type: &str, entity_id: Option<&str>, details: &Value);
}

/// No-op sink for tests or when journaling is disabled.
#[derive(Debug, Default)]
pub struct NoopJournal;

impl JournalSink for NoopJournal {
    fn record(&self, _event_type: &str, _entity_id: Option<&str>, _details: &Value) {}
}

/// A ready journal sink collecting rows in memory (tests/diagnostics).
#[derive(Debug, Default)]
pub struct MemoryJournal {
    entries: std::sync::Mutex<Vec<(String, Option<String>, Value)>>,
}

impl MemoryJournal {
    pub fn entries(&self) -> Vec<(String, Option<String>, Value)> {
        self.entries.lock().unwrap().clone()
    }
}

impl JournalSink for MemoryJournal {
    fn record(&self, event_type: &str, entity_id: Option<&str>, details: &Value) {
        self.entries.lock().unwrap().push((
            event_type.to_string(),
            entity_id.map(ToString::to_string),
            details.clone(),
        ));
    }
}

/// Agent IPC surface. Only explicitly listed methods can be dispatched.
/// Kiosk methods are implemented by the kiosk handler and admin methods by the
/// admin handler; each handler identifies its pipe kind so a peer cannot call
/// the other pipe's methods. Default implementations reject with
/// `unsupported_method` so older handlers stay source-compatible.
#[async_trait]
pub trait IpcHandler: Send + Sync {
    /// Expected client kind for the handshake (`kiosk` or `admin`).
    fn client_kind(&self) -> &'static str {
        CLIENT_KIND_KIOSK
    }

    fn agent_version(&self) -> String {
        AGENT_VERSION.to_string()
    }

    fn ping(&self) -> PingResult;

    fn get_status(&self) -> Result<GetStatusResult, IpcError> {
        Err(IpcError::unsupported_method("get_status"))
    }

    /// Returns the agent's cached game assignments from its last server
    /// snapshot. Must never include paths, launch arguments or working dirs.
    fn list_games(&self) -> Result<ListGamesResult, IpcError> {
        Err(IpcError::unsupported_method("list_games"))
    }

    /// Launches one assignment previously exposed by `list_games`. Callers
    /// supply identifiers only; the agent validates paths locally.
    fn launch_game(&self, _params: &LaunchGameParams) -> Result<LaunchGameResult, IpcError> {
        Err(IpcError::unsupported_method("launch_game"))
    }

    async fn staff_unlock(
        &self,
        _params: &StaffUnlockParams,
    ) -> Result<StaffUnlockResult, IpcError> {
        Err(IpcError::unsupported_method("staff_unlock"))
    }

    async fn superadmin_unlock(
        &self,
        _params: &SuperadminUnlockParams,
    ) -> Result<StaffUnlockResult, IpcError> {
        Err(IpcError::unsupported_method("superadmin_unlock"))
    }

    async fn staff_lock(&self) -> Result<StaffLockResult, IpcError> {
        Err(IpcError::unsupported_method("staff_lock"))
    }

    /// Requests that the isolated update loop run a check promptly (used by
    /// kiosk startup). Never blocks on the network or update apply.
    async fn check_for_updates(&self) -> Result<CheckForUpdatesResult, IpcError> {
        Err(IpcError::unsupported_method("check_for_updates"))
    }

    async fn get_lockdown_status(&self) -> Result<GetLockdownStatusResult, IpcError> {
        Err(IpcError::unsupported_method("get_lockdown_status"))
    }

    /// Returns whether first-run setup is needed, the cached workspace
    /// identity and currently configured games. Kiosk-safe: no paths.
    async fn get_setup_state(&self) -> Result<SetupStateResult, IpcError> {
        Err(IpcError::unsupported_method("get_setup_state"))
    }

    /// Exchanges an optional pairing code for a device token, validates the
    /// credential against `GET /device/me` and, on match, persists
    /// provisioning + cached café identity.
    async fn setup_connect_workspace(
        &self,
        _params: &SetupConnectParams,
    ) -> Result<SetupConnectResult, IpcError> {
        Err(IpcError::unsupported_method("setup_connect_workspace"))
    }

    /// Lists enabled workspace games for the setup wizard, falling back to
    /// default templates when the panel list is empty.
    async fn get_setup_games(&self) -> Result<SetupGamesResult, IpcError> {
        Err(IpcError::unsupported_method("get_setup_games"))
    }

    /// Saves an executable path for a panel game (reported to the API when
    /// connected) or a local/default template game. Never returns the path.
    async fn setup_set_game_path(
        &self,
        _params: &SetupSetGamePathParams,
    ) -> Result<SetupSetGamePathResult, IpcError> {
        Err(IpcError::unsupported_method("setup_set_game_path"))
    }

    /// Marks first-run setup complete after a workspace is connected and at
    /// least one game has an added path. Idempotent.
    async fn setup_complete(
        &self,
        _params: &SetupCompleteParams,
    ) -> Result<SetupCompleteResult, IpcError> {
        Err(IpcError::unsupported_method("setup_complete"))
    }

    async fn lockdown_status(&self) -> Result<LockdownStatusResult, IpcError> {
        Err(IpcError::unsupported_method("lockdown_status"))
    }

    async fn lockdown_apply(
        &self,
        _params: &LockdownApplyParams,
    ) -> Result<LockdownApplyResult, IpcError> {
        Err(IpcError::unsupported_method("lockdown_apply"))
    }

    async fn lockdown_remove(&self) -> Result<LockdownRemoveResult, IpcError> {
        Err(IpcError::unsupported_method("lockdown_remove"))
    }

    async fn end_maintenance(&self) -> Result<EndMaintenanceResult, IpcError> {
        Err(IpcError::unsupported_method("end_maintenance"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Ping,
    GetStatus,
    ListGames,
    LaunchGame,
    StaffUnlock,
    SuperadminUnlock,
    StaffLock,
    GetLockdownStatus,
    LockdownStatus,
    LockdownApply,
    LockdownRemove,
    EndMaintenance,
    SetupState,
    SetupConnectWorkspace,
    SetupGames,
    SetupSetGamePath,
    SetupComplete,
    CheckForUpdates,
}

impl MethodKind {
    pub fn parse(method: &str) -> Result<Self, IpcError> {
        match method {
            "ping" => Ok(MethodKind::Ping),
            "get_status" => Ok(MethodKind::GetStatus),
            "list_games" => Ok(MethodKind::ListGames),
            "launch_game" => Ok(MethodKind::LaunchGame),
            "staff_unlock" => Ok(MethodKind::StaffUnlock),
            "superadmin_unlock" => Ok(MethodKind::SuperadminUnlock),
            "staff_lock" => Ok(MethodKind::StaffLock),
            "check_for_updates" => Ok(MethodKind::CheckForUpdates),
            "get_lockdown_status" => Ok(MethodKind::GetLockdownStatus),
            "lockdown_status" => Ok(MethodKind::LockdownStatus),
            "lockdown_apply" => Ok(MethodKind::LockdownApply),
            "lockdown_remove" => Ok(MethodKind::LockdownRemove),
            "end_maintenance" => Ok(MethodKind::EndMaintenance),
            "get_setup_state" => Ok(MethodKind::SetupState),
            "setup_connect_workspace" => Ok(MethodKind::SetupConnectWorkspace),
            "get_setup_games" => Ok(MethodKind::SetupGames),
            "setup_set_game_path" => Ok(MethodKind::SetupSetGamePath),
            "setup_complete" => Ok(MethodKind::SetupComplete),
            other => Err(IpcError::unsupported_method(other)),
        }
    }

    /// Returns the only client kind allowed to call this method, or `None` for
    /// shared utility methods such as `ping`.
    pub fn required_client_kind(self) -> Option<&'static str> {
        match self {
            MethodKind::Ping => None,
            MethodKind::GetStatus
            | MethodKind::ListGames
            | MethodKind::LaunchGame
            | MethodKind::StaffUnlock
            | MethodKind::SuperadminUnlock
            | MethodKind::StaffLock
            | MethodKind::CheckForUpdates
            | MethodKind::GetLockdownStatus
            | MethodKind::SetupState
            | MethodKind::SetupConnectWorkspace
            | MethodKind::SetupGames
            | MethodKind::SetupSetGamePath
            | MethodKind::SetupComplete => Some(CLIENT_KIND_KIOSK),
            MethodKind::LockdownStatus
            | MethodKind::LockdownApply
            | MethodKind::LockdownRemove
            | MethodKind::EndMaintenance => Some(CLIENT_KIND_ADMIN),
        }
    }
}

fn parse_empty_params(params: &Value, method: &str) -> Result<EmptyParams, IpcError> {
    let obj = if params.is_null() {
        serde_json::json!({})
    } else {
        params.clone()
    };
    serde_json::from_value::<EmptyParams>(obj)
        .map_err(|e| IpcError::invalid_request(format!("invalid params for {method}: {e}")))
}

/// Stricter variant for methods where the kiosk must send a literal `{}`:
/// null, arrays and objects with any extra keys are rejected.
fn parse_strict_empty_params(params: &Value, method: &str) -> Result<EmptyParams, IpcError> {
    match params {
        Value::Object(map) if map.is_empty() => Ok(EmptyParams {}),
        _ => Err(IpcError::invalid_request(format!(
            "invalid params for {method}: expected an empty object"
        ))),
    }
}

fn parse_launch_game_params(params: &Value, method: &str) -> Result<LaunchGameParams, IpcError> {
    let parsed: LaunchGameParams = serde_json::from_value(params.clone())
        .map_err(|e| IpcError::invalid_request(format!("invalid params for {method}: {e}")))?;
    parsed.validate()?;
    Ok(parsed)
}

fn parse_staff_unlock_params(params: &Value, method: &str) -> Result<StaffUnlockParams, IpcError> {
    let parsed: StaffUnlockParams = serde_json::from_value(params.clone())
        .map_err(|e| IpcError::invalid_request(format!("invalid params for {method}: {e}")))?;
    parsed.validate()?;
    Ok(parsed)
}

fn parse_superadmin_unlock_params(
    params: &Value,
    method: &str,
) -> Result<SuperadminUnlockParams, IpcError> {
    // Serde can decode a single-field struct from a positional array; require
    // an explicit object so only `{ "password": ... }` is accepted.
    if !params.is_object() {
        return Err(IpcError::invalid_request(format!(
            "invalid params for {method}: expected an object"
        )));
    }
    let parsed: SuperadminUnlockParams = serde_json::from_value(params.clone())
        .map_err(|e| IpcError::invalid_request(format!("invalid params for {method}: {e}")))?;
    parsed.validate()?;
    Ok(parsed)
}

fn parse_lockdown_apply_params(
    params: &Value,
    method: &str,
) -> Result<LockdownApplyParams, IpcError> {
    let parsed: LockdownApplyParams = serde_json::from_value(params.clone())
        .map_err(|e| IpcError::invalid_request(format!("invalid params for {method}: {e}")))?;
    parsed.validate()?;
    Ok(parsed)
}

fn parse_setup_connect_params(
    params: &Value,
    method: &str,
) -> Result<SetupConnectParams, IpcError> {
    if !params.is_object() {
        return Err(IpcError::invalid_request(format!(
            "invalid params for {method}: expected an object"
        )));
    }
    let parsed: SetupConnectParams = serde_json::from_value(params.clone())
        .map_err(|_| IpcError::invalid_request(format!("invalid params for {method}")))?;
    parsed.validate()?;
    Ok(parsed)
}

fn parse_setup_set_game_path_params(
    params: &Value,
    method: &str,
) -> Result<SetupSetGamePathParams, IpcError> {
    let parsed: SetupSetGamePathParams = serde_json::from_value(params.clone())
        .map_err(|e| IpcError::invalid_request(format!("invalid params for {method}: {e}")))?;
    parsed.validate()?;
    Ok(parsed)
}

fn parse_setup_complete_params(
    params: &Value,
    method: &str,
) -> Result<SetupCompleteParams, IpcError> {
    let value = match params {
        Value::Null => serde_json::json!({}),
        Value::Object(_) => params.clone(),
        _ => {
            return Err(IpcError::invalid_request(format!(
                "invalid params for {method}: expected an object"
            )))
        }
    };
    let parsed: SetupCompleteParams = serde_json::from_value(value)
        .map_err(|e| IpcError::invalid_request(format!("invalid params for {method}: {e}")))?;
    parsed.validate()?;
    Ok(parsed)
}

fn encode_result<T: serde::Serialize>(id: String, method: &str, result: &T) -> Response {
    match serde_json::to_value(result) {
        Ok(value) => Response::success(id, value),
        Err(e) => Response::error(
            id,
            IpcError::new(
                "invalid_request",
                format!("failed to encode {method} result: {e}"),
            ),
        ),
    }
}

/// Dispatches an already-parsed request; unknown methods never execute.
pub fn dispatch_request(handler: &dyn IpcHandler, req: Request) -> Response {
    let id = req.id.clone();
    let kind = match MethodKind::parse(&req.method) {
        Ok(kind) => kind,
        Err(err) => return Response::error(id, err),
    };
    if let Some(required) = kind.required_client_kind() {
        let actual = handler.client_kind();
        if actual != required {
            return Response::error(
                id,
                IpcError::new(
                    "unsupported_method",
                    format!(
                        "Method '{}' is not supported on the {actual} channel",
                        req.method
                    ),
                ),
            );
        }
    }
    match kind {
        MethodKind::Ping => {
            if let Err(err) = parse_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            encode_result(id, &req.method, &handler.ping())
        }
        MethodKind::GetStatus => {
            if let Err(err) = parse_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.get_status() {
                Ok(status) => encode_result(id, &req.method, &status),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::ListGames => {
            if let Err(err) = parse_strict_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.list_games() {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::LaunchGame => {
            let params = match parse_launch_game_params(&req.params, &req.method) {
                Ok(params) => params,
                Err(err) => return Response::error(id, err),
            };
            match handler.launch_game(&params) {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::StaffUnlock
        | MethodKind::SuperadminUnlock
        | MethodKind::StaffLock
        | MethodKind::CheckForUpdates
        | MethodKind::GetLockdownStatus
        | MethodKind::LockdownStatus
        | MethodKind::LockdownApply
        | MethodKind::LockdownRemove
        | MethodKind::EndMaintenance
        | MethodKind::SetupState
        | MethodKind::SetupConnectWorkspace
        | MethodKind::SetupGames
        | MethodKind::SetupSetGamePath
        | MethodKind::SetupComplete => Response::error(
            id,
            IpcError::new(
                "invalid_request",
                "this method requires asynchronous dispatch",
            ),
        ),
    }
}

/// Async dispatcher used by every IPC session (Unix socket and Windows pipe).
pub async fn dispatch_request_async(handler: &dyn IpcHandler, req: Request) -> Response {
    let id = req.id.clone();
    let kind = match MethodKind::parse(&req.method) {
        Ok(kind) => kind,
        Err(err) => return Response::error(id, err),
    };
    if let Some(required) = kind.required_client_kind() {
        let actual = handler.client_kind();
        if actual != required {
            return Response::error(
                id,
                IpcError::new(
                    "unsupported_method",
                    format!(
                        "Method '{}' is not supported on the {actual} channel",
                        req.method
                    ),
                ),
            );
        }
    }
    match kind {
        MethodKind::Ping
        | MethodKind::GetStatus
        | MethodKind::ListGames
        | MethodKind::LaunchGame => dispatch_request(handler, req),
        MethodKind::StaffUnlock => {
            let params = match parse_staff_unlock_params(&req.params, &req.method) {
                Ok(params) => params,
                Err(err) => return Response::error(id, err),
            };
            match handler.staff_unlock(&params).await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::SuperadminUnlock => {
            let params = match parse_superadmin_unlock_params(&req.params, &req.method) {
                Ok(params) => params,
                Err(err) => return Response::error(id, err),
            };
            match handler.superadmin_unlock(&params).await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::StaffLock => {
            if let Err(err) = parse_strict_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.staff_lock().await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::CheckForUpdates => {
            if let Err(err) = parse_strict_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.check_for_updates().await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::GetLockdownStatus => {
            if let Err(err) = parse_strict_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.get_lockdown_status().await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::LockdownStatus => {
            if let Err(err) = parse_strict_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.lockdown_status().await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::LockdownApply => {
            let params = match parse_lockdown_apply_params(&req.params, &req.method) {
                Ok(params) => params,
                Err(err) => return Response::error(id, err),
            };
            match handler.lockdown_apply(&params).await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::LockdownRemove => {
            if let Err(err) = parse_strict_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.lockdown_remove().await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::EndMaintenance => {
            if let Err(err) = parse_strict_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.end_maintenance().await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::SetupState => {
            if let Err(err) = parse_strict_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.get_setup_state().await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::SetupConnectWorkspace => {
            let params = match parse_setup_connect_params(&req.params, &req.method) {
                Ok(params) => params,
                Err(err) => return Response::error(id, err),
            };
            match handler.setup_connect_workspace(&params).await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::SetupGames => {
            if let Err(err) = parse_strict_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.get_setup_games().await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::SetupSetGamePath => {
            let params = match parse_setup_set_game_path_params(&req.params, &req.method) {
                Ok(params) => params,
                Err(err) => return Response::error(id, err),
            };
            match handler.setup_set_game_path(&params).await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::SetupComplete => {
            let params = match parse_setup_complete_params(&req.params, &req.method) {
                Ok(params) => params,
                Err(err) => return Response::error(id, err),
            };
            match handler.setup_complete(&params).await {
                Ok(result) => encode_result(id, &req.method, &result),
                Err(err) => Response::error(id, err),
            }
        }
    }
}

/// Async request-frame parser + dispatcher used by session loops.
pub async fn handle_request_value_async(handler: &dyn IpcHandler, value: Value) -> Response {
    let fallback_id = value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let req: Request = match serde_json::from_value(value) {
        Ok(req) => req,
        Err(e) => return Response::error(fallback_id, IpcError::invalid_request(e.to_string())),
    };
    if req.id.trim().is_empty() {
        return Response::error("", IpcError::invalid_request("id must not be empty"));
    }
    if req.method.trim().is_empty() {
        return Response::error(
            req.id,
            IpcError::invalid_request("method must not be empty"),
        );
    }
    dispatch_request_async(handler, req).await
}

/// Parses a raw JSON request frame and dispatches it. Malformed frames return
/// an error `Response` (never execute anything).
pub fn handle_request_value(handler: &dyn IpcHandler, value: Value) -> Result<Response, Response> {
    let fallback_id = value
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let req: Request = serde_json::from_value(value)
        .map_err(|e| Response::error(fallback_id, IpcError::invalid_request(e.to_string())))?;
    if req.id.trim().is_empty() {
        return Err(Response::error(
            "",
            IpcError::invalid_request("id must not be empty"),
        ));
    }
    if req.method.trim().is_empty() {
        return Err(Response::error(
            req.id,
            IpcError::invalid_request("method must not be empty"),
        ));
    }
    Ok(dispatch_request(handler, req))
}
