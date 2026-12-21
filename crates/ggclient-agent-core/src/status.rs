use std::sync::Arc;

use async_trait::async_trait;
use ggclient_agent_storage::SecretProtector;
use ggclient_ipc::{
    EndMaintenanceResult, GameHealth, GameSummary, GetLockdownStatusResult, GetStatusResult,
    IpcError, IpcHandler, JournalSink, LaunchGameParams, LaunchGameResult, ListGamesResult,
    LockdownApplyParams, LockdownApplyResult, LockdownRemoveResult, LockdownStatusResult,
    PingResult, StaffLockResult, StaffUnlockParams, StaffUnlockResult, CLIENT_KIND_ADMIN,
};
use serde_json::Value;

use crate::config::Config;
use crate::launch::{
    check_install, parse_launch_args, GameLauncher, InstallCheck, LaunchError, LaunchSpec,
    SystemLauncher,
};
use crate::lockdown::{
    admin_lockdown_status, apply_lockdown, begin_end_maintenance, begin_staff_lock,
    begin_staff_unlock, lockdown_status_for_kiosk, remove_lockdown, LockdownController,
    MaintenanceRuntime,
};
use crate::time::{iso, parse_iso, Clock, RuntimeStatus};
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
/// `get_status`, cached `list_games` and `launch_game`; all other methods are
/// rejected in dispatch.
pub struct AgentIpcHandler {
    store: SharedStore,
    protector: Arc<dyn SecretProtector>,
    status: Arc<RuntimeStatus>,
    config: Arc<Config>,
    clock: Arc<dyn Clock>,
    launcher: Arc<dyn GameLauncher>,
    maintenance: Option<MaintenanceRuntime>,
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
            launcher: Arc::new(SystemLauncher),
            maintenance: None,
        }
    }

    pub fn with_launcher(mut self, launcher: Arc<dyn GameLauncher>) -> Self {
        self.launcher = launcher;
        self
    }

    pub fn with_maintenance(mut self, runtime: MaintenanceRuntime) -> Self {
        self.maintenance = Some(runtime);
        self
    }
}

fn ipc_storage_error(err: impl std::fmt::Display) -> IpcError {
    // Log details locally; never leak raw paths/stack traces across IPC.
    tracing::error!(error = %err, "local state unavailable for IPC request");
    IpcError::agent_not_ready("local state unavailable")
}

impl AgentIpcHandler {
    fn require_provisioned(&self) -> Result<(), IpcError> {
        let guard = lock_store(&self.store);
        guard
            .provisioning()
            .map_err(ipc_storage_error)?
            .ok_or_else(|| IpcError::agent_not_ready("PC is not provisioned"))?;
        guard.load_token(self.protector.as_ref()).map_err(|_| {
            IpcError::agent_not_ready(
                "device token is missing or unreadable; re-provisioning is required",
            )
        })?;
        Ok(())
    }

    fn persist_game_health(
        &self,
        pc_id: &str,
        game_id: &str,
        health_status: &str,
        checked_at: &str,
    ) -> Result<(), IpcError> {
        let guard = lock_store(&self.store);
        guard
            .set_game_health(pc_id, game_id, health_status, checked_at)
            .map_err(ipc_storage_error)?;
        Ok(())
    }

    fn journal_game_event(&self, event_type: &str, game_id: &str, details: &Value) {
        let mut guard = lock_store(&self.store);
        if let Err(err) = guard.journal(event_type, Some(game_id), details) {
            tracing::warn!(error = %err, event_type, "failed to persist journal entry");
        }
    }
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

#[async_trait]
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

    fn launch_game(&self, params: &LaunchGameParams) -> Result<LaunchGameResult, IpcError> {
        params.validate()?;
        let record = {
            let guard = lock_store(&self.store);
            let prov = guard
                .provisioning()
                .map_err(ipc_storage_error)?
                .ok_or_else(|| IpcError::agent_not_ready("PC is not provisioned"))?;
            guard
                .game_assignments(&prov.pc_id)
                .map_err(ipc_storage_error)?
                .into_iter()
                .find(|record| record.game_id == params.game_id)
                .ok_or_else(|| {
                    IpcError::new(
                        "game_not_found",
                        "That game isn't assigned to this station.",
                    )
                })?
        };

        if record.installation_id != params.installation_id {
            return Err(IpcError::new(
                "installation_not_found",
                "The game library on this station changed. Refresh the library and try again.",
            ));
        }
        if !record.enabled {
            return Err(IpcError::new(
                "game_disabled",
                "This game is turned off on this station. Ask staff for help.",
            ));
        }
        let args = parse_launch_args(record.launch_args.as_deref()).map_err(|_| {
            IpcError::new(
                "launch_failed",
                "The game's launch settings are invalid. Ask staff to check them.",
            )
        })?;

        let not_installed = || {
            IpcError::new(
                "game_not_installed",
                "This game isn't installed on this station. Ask staff for help.",
            )
        };

        if matches!(record.health_status.as_str(), "missing" | "invalid") {
            self.journal_game_event(
                "game.launch_failed",
                &record.game_id,
                &serde_json::json!({
                    "game_id": record.game_id,
                    "installation_id": record.installation_id,
                    "reason": record.health_status,
                    "success": false
                }),
            );
            return Err(not_installed());
        }

        let checked_at = iso(self.clock.now());
        match check_install(record.exe_path.as_deref(), record.working_dir.as_deref()) {
            InstallCheck::Missing => {
                self.persist_game_health(&record.pc_id, &record.game_id, "missing", &checked_at)?;
                self.journal_game_event(
                    "game.launch_failed",
                    &record.game_id,
                    &serde_json::json!({
                        "game_id": record.game_id,
                        "installation_id": record.installation_id,
                        "reason": "missing",
                        "success": false
                    }),
                );
                Err(not_installed())
            }
            InstallCheck::Invalid => {
                self.persist_game_health(&record.pc_id, &record.game_id, "invalid", &checked_at)?;
                self.journal_game_event(
                    "game.launch_failed",
                    &record.game_id,
                    &serde_json::json!({
                        "game_id": record.game_id,
                        "installation_id": record.installation_id,
                        "reason": "invalid",
                        "success": false
                    }),
                );
                Err(not_installed())
            }
            InstallCheck::Valid {
                exe_path,
                working_dir,
            } => {
                self.persist_game_health(&record.pc_id, &record.game_id, "valid", &checked_at)?;
                // The store lock is no longer held while the child process starts.
                let spec = LaunchSpec {
                    game_id: record.game_id.clone(),
                    exe_path,
                    args,
                    working_dir,
                };
                match self.launcher.launch(&spec) {
                    Ok(receipt) => {
                        self.journal_game_event(
                            "game.launched",
                            &record.game_id,
                            &serde_json::json!({
                                "game_id": record.game_id,
                                "installation_id": record.installation_id,
                                "pid": receipt.pid,
                                "success": true
                            }),
                        );
                        Ok(LaunchGameResult {
                            launched: true,
                            game_id: record.game_id,
                        })
                    }
                    Err(err) => {
                        tracing::warn!(
                            game_id = %record.game_id,
                            error = %err,
                            "game launch failed"
                        );
                        let error_kind = match &err {
                            LaunchError::Spawn { kind } => kind.clone(),
                        };
                        self.journal_game_event(
                            "game.launch_failed",
                            &record.game_id,
                            &serde_json::json!({
                                "game_id": record.game_id,
                                "installation_id": record.installation_id,
                                "success": false,
                                "error_kind": error_kind
                            }),
                        );
                        Err(IpcError::new(
                            "launch_failed",
                            "The game couldn't start. Ask staff to check the installation.",
                        ))
                    }
                }
            }
        }
    }

    async fn staff_unlock(
        &self,
        params: &StaffUnlockParams,
    ) -> Result<StaffUnlockResult, IpcError> {
        params.validate()?;
        self.require_provisioned()?;
        let Some(runtime) = self.maintenance.as_ref() else {
            return Err(IpcError::new(
                "lockdown_not_installed",
                "Kiosk lockdown is not installed on this PC",
            ));
        };
        begin_staff_unlock(runtime, params).await
    }

    async fn staff_lock(&self) -> Result<StaffLockResult, IpcError> {
        self.require_provisioned()?;
        let Some(runtime) = self.maintenance.as_ref() else {
            return Err(IpcError::new(
                "lockdown_not_installed",
                "Kiosk lockdown is not installed on this PC",
            ));
        };
        begin_staff_lock(runtime)
    }

    async fn get_lockdown_status(&self) -> Result<GetLockdownStatusResult, IpcError> {
        self.require_provisioned()?;
        lockdown_status_for_kiosk(&self.store)
    }
}

/// Admin-pipe handler. Implements only admin lockdown methods; kiosk methods
/// are rejected by dispatch because `client_kind()` is `admin`.
pub struct AdminIpcHandler {
    store: SharedStore,
    clock: Arc<dyn Clock>,
    controller: Arc<dyn LockdownController>,
    maintenance: MaintenanceRuntime,
}

impl AdminIpcHandler {
    pub fn new(
        store: SharedStore,
        clock: Arc<dyn Clock>,
        controller: Arc<dyn LockdownController>,
        maintenance: MaintenanceRuntime,
    ) -> Self {
        Self {
            store,
            clock,
            controller,
            maintenance,
        }
    }
}

#[async_trait]
impl IpcHandler for AdminIpcHandler {
    fn client_kind(&self) -> &'static str {
        CLIENT_KIND_ADMIN
    }

    fn ping(&self) -> PingResult {
        let guard = lock_store(&self.store);
        let pc_id = guard.provisioning().ok().flatten().map(|p| p.pc_id);
        PingResult {
            agent_version: self.agent_version(),
            pc_id,
            enrolment: "admin".to_string(),
            api_reachable: false,
        }
    }

    async fn lockdown_status(&self) -> Result<LockdownStatusResult, IpcError> {
        admin_lockdown_status(&self.store, self.controller.as_ref()).await
    }

    async fn lockdown_apply(
        &self,
        params: &LockdownApplyParams,
    ) -> Result<LockdownApplyResult, IpcError> {
        apply_lockdown(
            &self.store,
            self.clock.as_ref(),
            self.controller.as_ref(),
            params,
        )
        .await
    }

    async fn lockdown_remove(&self) -> Result<LockdownRemoveResult, IpcError> {
        remove_lockdown(&self.store, self.clock.as_ref(), self.controller.as_ref()).await
    }

    async fn end_maintenance(&self) -> Result<EndMaintenanceResult, IpcError> {
        begin_end_maintenance(&self.maintenance)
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
