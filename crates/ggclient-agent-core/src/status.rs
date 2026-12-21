use std::sync::Arc;

use ggclient_agent_storage::SecretProtector;
use ggclient_ipc::{
    GameHealth, GameSummary, GetStatusResult, IpcError, IpcHandler, JournalSink, ListGamesResult,
    PingResult,
};
use serde_json::Value;

use crate::config::Config;
use crate::time::{parse_iso, Clock, RuntimeStatus};
use crate::{lock_store, SharedStore};

/// Persists IPC audit events into the local `journal` table. Callers pass only
/// method names, outcomes and IDs — never tokens, passwords or executable paths.
pub struct StoreJournalSink {
    store: SharedStore,
}

impl StoreJournalSink {
    pub fn new(store: SharedStore) -> Self {
        Self { store }
    }
}

impl JournalSink for StoreJournalSink {
    fn record(&self, event_type: &str, entity_id: Option<&str>, details: &Value) {
        let mut guard = lock_store(&self.store);
        if let Err(err) = guard.journal(event_type, entity_id, details) {
            tracing::warn!(error = %err, event_type, "failed to persist journal entry");
        }
    }
}

/// `ggclient-ipc` handler backed by the live agent state. Exposes `ping`,
/// `get_status` and cached `list_games`; all other methods are rejected in dispatch.
pub struct AgentIpcHandler {
    store: SharedStore,
    protector: Arc<dyn SecretProtector>,
    status: Arc<RuntimeStatus>,
    config: Arc<Config>,
    clock: Arc<dyn Clock>,
}

impl AgentIpcHandler {
    pub fn new(
        store: SharedStore,
        protector: Arc<dyn SecretProtector>,
        status: Arc<RuntimeStatus>,
        config: Arc<Config>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            store,
            protector,
            status,
            config,
            clock,
        }
    }
}

fn ipc_storage_error(err: impl std::fmt::Display) -> IpcError {
    // Log details locally; never leak raw paths/stack traces across IPC.
    tracing::error!(error = %err, "local state unavailable for IPC request");
    IpcError::agent_not_ready("local state unavailable")
}

/// Maximum number of cached games returned over IPC.
pub const MAX_LIST_GAMES: usize = 200;

/// Maps the Agent-observed DB health status to the kiosk-safe enum. Unknown,
/// null or unexpected values degrade to `unknown`.
pub fn map_game_health(status: &str) -> GameHealth {
    match status {
        "valid" => GameHealth::Valid,
        "missing" => GameHealth::Missing,
        "invalid" => GameHealth::InvalidPath,
        "unknown" => GameHealth::Unknown,
        _ => GameHealth::Unknown,
    }
}

impl IpcHandler for AgentIpcHandler {
    fn ping(&self) -> PingResult {
        let guard = lock_store(&self.store);
        let (pc_id, token_ok, credential_state) = match guard.provisioning() {
            Ok(Some(prov)) => {
                let token_ok = guard.load_token(self.protector.as_ref()).is_ok();
                let credential_state = match guard.api_state() {
                    Ok(state) => state.credential_state,
                    Err(err) => {
                        tracing::error!(error = %err, "failed to read api_state for ping");
                        "unknown".to_string()
                    }
                };
                (Some(prov.pc_id), token_ok, credential_state)
            }
            Ok(None) => (None, false, "unknown".to_string()),
            Err(err) => {
                tracing::error!(error = %err, "failed to read provisioning for ping");
                (None, false, "unknown".to_string())
            }
        };
        drop(guard);
        let enrolment = if !token_ok {
            "needs_provisioning"
        } else if credential_state == "invalid" {
            "credential_invalid"
        } else {
            "provisioned"
        };
        PingResult {
            agent_version: self.agent_version(),
            pc_id,
            enrolment: enrolment.to_string(),
            api_reachable: self.status.api_reachable(),
        }
    }

    fn get_status(&self) -> Result<GetStatusResult, IpcError> {
        let guard = lock_store(&self.store);
        let prov = guard
            .provisioning()
            .map_err(ipc_storage_error)?
            .ok_or_else(|| IpcError::agent_not_ready("PC is not provisioned"))?;
        guard.load_token(self.protector.as_ref()).map_err(|_| {
            IpcError::agent_not_ready(
                "device token is missing or unreadable; re-provisioning is required",
            )
        })?;
        let snapshot = guard.snapshot().map_err(ipc_storage_error)?;
        let state = guard.api_state().map_err(ipc_storage_error)?;
        let games_cached = guard
            .assignment_count(&prov.pc_id)
            .map_err(ipc_storage_error)?;
        let pending_commands = guard.pending_command_count().map_err(ipc_storage_error)?;
        drop(guard);

        let now = self.clock.now();
        let next_heartbeat_in_s = state
            .next_retry_at
            .as_deref()
            .and_then(parse_iso)
            .map(|due| (due - now).num_seconds().max(0) as u64)
            .unwrap_or(self.config.heartbeat_interval_s);

        Ok(GetStatusResult {
            pc_id: prov.pc_id,
            tenant_id: prov.tenant_id,
            branch_id: prov.branch_id,
            pc_name: prov.pc_name,
            pc_status: snapshot.and_then(|s| s.status),
            last_heartbeat_server_time: state.last_heartbeat_server_received_at,
            next_heartbeat_in_s,
            api_reachable: self.status.api_reachable(),
            games_cached,
            pending_commands,
        })
    }

    fn list_games(&self) -> Result<ListGamesResult, IpcError> {
        // Cached SQLite snapshot only: no network or filesystem access.
        let guard = lock_store(&self.store);
        let prov = match guard.provisioning().map_err(ipc_storage_error)? {
            Some(prov) => prov,
            None => return Ok(ListGamesResult::default()),
        };
        let records = guard
            .game_assignments(&prov.pc_id)
            .map_err(ipc_storage_error)?;
        drop(guard);

        let mut games: Vec<GameSummary> = records
            .into_iter()
            .map(|record| GameSummary {
                game_id: record.game_id,
                installation_id: record.installation_id,
                name: record.name,
                artwork_url: record.artwork_url,
                description: record.description,
                enabled: record.enabled,
                health: map_game_health(&record.health_status),
            })
            .collect();
        games.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.game_id.cmp(&b.game_id))
        });
        games.truncate(MAX_LIST_GAMES);
        Ok(ListGamesResult { games })
    }
}

#[cfg(test)]
mod tests {
    use super::{map_game_health, MAX_LIST_GAMES};
    use ggclient_ipc::GameHealth;

    #[test]
    fn map_game_health_covers_db_values_and_fallbacks() {
        assert_eq!(map_game_health("unknown"), GameHealth::Unknown);
        assert_eq!(map_game_health("valid"), GameHealth::Valid);
        assert_eq!(map_game_health("missing"), GameHealth::Missing);
        assert_eq!(map_game_health("invalid"), GameHealth::InvalidPath);
        // NULL is read as an empty string by the storage layer; any unexpected
        // or differently cased value also degrades to unknown.
        assert_eq!(map_game_health(""), GameHealth::Unknown);
        assert_eq!(map_game_health("corrupt"), GameHealth::Unknown);
        assert_eq!(map_game_health("VALID"), GameHealth::Unknown);
        assert_eq!(MAX_LIST_GAMES, 200);
    }
}
