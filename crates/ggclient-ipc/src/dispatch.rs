use serde_json::Value;

use crate::{
    EmptyParams, GetStatusResult, IpcError, LaunchGameParams, LaunchGameResult, ListGamesResult,
    PingResult, Request, Response, AGENT_VERSION,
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

/// Agent status surface exposed over IPC. Only explicitly listed methods can
/// be dispatched; future methods must be added here.
pub trait IpcHandler: Send + Sync {
    fn agent_version(&self) -> String {
        AGENT_VERSION.to_string()
    }

    fn ping(&self) -> PingResult;

    fn get_status(&self) -> Result<GetStatusResult, IpcError>;

    /// Returns the agent's cached game assignments from its last server
    /// snapshot. Must never include paths, launch arguments or working dirs.
    fn list_games(&self) -> Result<ListGamesResult, IpcError>;

    /// Launches one assignment previously exposed by `list_games`. Callers
    /// supply identifiers only; the agent validates paths locally.
    fn launch_game(&self, params: &LaunchGameParams) -> Result<LaunchGameResult, IpcError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Ping,
    GetStatus,
    ListGames,
    LaunchGame,
}

impl MethodKind {
    pub fn parse(method: &str) -> Result<Self, IpcError> {
        match method {
            "ping" => Ok(MethodKind::Ping),
            "get_status" => Ok(MethodKind::GetStatus),
            "list_games" => Ok(MethodKind::ListGames),
            "launch_game" => Ok(MethodKind::LaunchGame),
            other => Err(IpcError::unsupported_method(other)),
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

/// Dispatches an already-parsed request; unknown methods never execute.
pub fn dispatch_request(handler: &dyn IpcHandler, req: Request) -> Response {
    let id = req.id.clone();
    let kind = match MethodKind::parse(&req.method) {
        Ok(kind) => kind,
        Err(err) => return Response::error(id, err),
    };
    match kind {
        MethodKind::Ping => {
            if let Err(err) = parse_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            let result = handler.ping();
            match serde_json::to_value(result) {
                Ok(value) => Response::success(id, value),
                Err(e) => Response::error(
                    id,
                    IpcError::new(
                        "invalid_request",
                        format!("failed to encode ping result: {e}"),
                    ),
                ),
            }
        }
        MethodKind::GetStatus => {
            if let Err(err) = parse_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.get_status() {
                Ok(status) => match serde_json::to_value(status) {
                    Ok(value) => Response::success(id, value),
                    Err(e) => Response::error(
                        id,
                        IpcError::new(
                            "invalid_request",
                            format!("failed to encode status result: {e}"),
                        ),
                    ),
                },
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::ListGames => {
            if let Err(err) = parse_strict_empty_params(&req.params, &req.method) {
                return Response::error(id, err);
            }
            match handler.list_games() {
                Ok(result) => match serde_json::to_value(result) {
                    Ok(value) => Response::success(id, value),
                    Err(e) => Response::error(
                        id,
                        IpcError::new(
                            "invalid_request",
                            format!("failed to encode list_games result: {e}"),
                        ),
                    ),
                },
                Err(err) => Response::error(id, err),
            }
        }
        MethodKind::LaunchGame => {
            let params = match parse_launch_game_params(&req.params, &req.method) {
                Ok(params) => params,
                Err(err) => return Response::error(id, err),
            };
            match handler.launch_game(&params) {
                Ok(result) => match serde_json::to_value(result) {
                    Ok(value) => Response::success(id, value),
                    Err(e) => Response::error(
                        id,
                        IpcError::new(
                            "invalid_request",
                            format!("failed to encode launch_game result: {e}"),
                        ),
                    ),
                },
                Err(err) => Response::error(id, err),
            }
        }
    }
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
