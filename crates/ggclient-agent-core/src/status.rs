use std::sync::Arc;

use async_trait::async_trait;
use std::collections::{HashMap, HashSet};

use ggclient_agent_storage::{LocalGameInput, SecretProtector, WorkspaceGameInput};
use ggclient_api::{ApiError, DeviceApi, GameInstallationRequest, HttpDeviceApi, PairRequest};
use ggclient_ipc::{
    CheckForUpdatesResult, EndMaintenanceResult, GameHealth, GameSummary, GetLockdownStatusResult,
    GetStatusResult, IpcError, IpcHandler, JournalSink, LaunchGameParams, LaunchGameResult,
    ListGamesResult, LockdownApplyParams, LockdownApplyResult, LockdownRemoveResult,
    LockdownStatusResult, PingResult, SetupCompleteParams, SetupCompleteResult, SetupConnectParams,
    SetupConnectResult, SetupConnectedWorkspace, SetupGame, SetupGamesResult,
    SetupSetGamePathParams, SetupSetGamePathResult, SetupStateResult, StaffLockResult,
    StaffUnlockParams, StaffUnlockResult, SuperadminUnlockParams, CLIENT_KIND_ADMIN,
};
use serde_json::Value;

use crate::agent::{persist_provisioning, try_load_api, UpdateTrigger};
use crate::config::Config;
use crate::error::CoreError;
use crate::launch::{
    check_install, parse_launch_args, GameLauncher, InstallCheck, LaunchError, LaunchSpec,
    SystemLauncher,
};
use crate::lockdown::{
    admin_lockdown_status, apply_lockdown, begin_end_maintenance, begin_staff_lock,
    begin_staff_unlock, begin_superadmin_unlock, lockdown_status_for_kiosk, remove_lockdown,
    LockdownController, MaintenanceRuntime,
};
use crate::setup::{
    default_template, default_templates, setup_game_from_effective, setup_game_from_template,
    workspace_info_from_cache, PathExistence, SystemPathExistence,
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
    api: Option<Arc<dyn DeviceApi>>,
    path_checker: Arc<dyn PathExistence>,
    update_trigger: Option<Arc<UpdateTrigger>>,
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
            api: None,
            path_checker: Arc::new(SystemPathExistence),
            update_trigger: None,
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

    /// Overrides the API client used by setup methods. When not set, the
    /// handler builds an HTTP client from the stored device token on demand.
    pub fn with_api(mut self, api: Arc<dyn DeviceApi>) -> Self {
        self.api = Some(api);
        self
    }

    /// Overrides the executable-existence check used before saving paths
    /// (portable tests inject a fake; Windows uses the real filesystem).
    pub fn with_path_checker(mut self, checker: Arc<dyn PathExistence>) -> Self {
        self.path_checker = checker;
        self
    }

    /// Shares the runtime's update-loop wake-up handle so kiosk startup can
    /// request a prompt automatic update check.
    pub fn with_update_trigger(mut self, trigger: Arc<UpdateTrigger>) -> Self {
        self.update_trigger = Some(trigger);
        self
    }

    fn resolve_api(&self) -> Option<Arc<dyn DeviceApi>> {
        self.api
            .clone()
            .or_else(|| try_load_api(&self.store, &self.config, &self.protector))
    }

    fn require_connected_pc(&self) -> Result<String, IpcError> {
        let guard = lock_store(&self.store);
        let prov = guard
            .provisioning()
            .map_err(ipc_storage_error)?
            .ok_or_else(workspace_not_connected)?;
        if guard.load_token(self.protector.as_ref()).is_err() {
            return Err(workspace_not_connected());
        }
        Ok(prov.pc_id)
    }

    /// Collects the setup game cards from cached effective state. When no
    /// panel games and no locally configured games exist, returns defaults.
    fn collect_setup_games(&self, pc_id: &str) -> Result<Vec<SetupGame>, IpcError> {
        let (effective, panel_ids, local_ids) = {
            let guard = lock_store(&self.store);
            let effective = guard
                .list_effective_games(pc_id)
                .map_err(ipc_storage_error)?;
            let mut panel_ids: HashSet<String> = guard
                .workspace_games()
                .map_err(ipc_storage_error)?
                .into_iter()
                .map(|game| game.game_id)
                .collect();
            for assignment in guard.game_assignments(pc_id).map_err(ipc_storage_error)? {
                panel_ids.insert(assignment.game_id);
            }
            let local_ids: HashSet<String> = guard
                .local_games()
                .map_err(ipc_storage_error)?
                .into_iter()
                .map(|game| game.game_id)
                .collect();
            (effective, panel_ids, local_ids)
        };

        let mut games: Vec<SetupGame> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for record in &effective {
            if panel_ids.contains(&record.game_id) && record.enabled {
                games.push(setup_game_from_effective(record));
                seen.insert(record.game_id.clone());
            }
        }
        for record in &effective {
            if local_ids.contains(&record.game_id)
                && record.enabled
                && !seen.contains(&record.game_id)
            {
                games.push(setup_game_from_effective(record));
                seen.insert(record.game_id.clone());
            }
        }
        if games.is_empty() {
            let by_id: HashMap<&str, &ggclient_agent_storage::EffectiveGameRecord> = effective
                .iter()
                .map(|record| (record.game_id.as_str(), record))
                .collect();
            for template in default_templates() {
                let configured = by_id.get(template.game_id).copied();
                games.push(setup_game_from_template(&template, configured));
            }
            // Keep the curated template order when showing default cards.
            return Ok(games);
        }
        // Stable, case-insensitive ordering for workspace/local cards.
        games.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.game_id.cmp(&b.game_id))
        });
        Ok(games)
    }
}

fn workspace_not_connected() -> IpcError {
    IpcError::new(
        "workspace_not_connected",
        "Connect your workspace before continuing setup.",
    )
}

fn connect_invalid() -> IpcError {
    IpcError::new(
        "workspace_connect_failed",
        "Workspace or device token is invalid.",
    )
}

fn rate_limited_error() -> IpcError {
    IpcError::new(
        "rate_limited",
        "Too many attempts. Wait a moment and try again.",
    )
}

fn api_unreachable_error() -> IpcError {
    IpcError::new(
        "api_unreachable",
        "Could not reach GGDesk. Check the connection and try again.",
    )
}

fn map_connect_api_error(err: ApiError) -> IpcError {
    match err {
        ApiError::Unauthorized { .. }
        | ApiError::Forbidden { .. }
        | ApiError::NotFound { .. }
        | ApiError::Validation { .. } => connect_invalid(),
        ApiError::RateLimited { .. } => rate_limited_error(),
        ApiError::Network { .. } | ApiError::Unavailable { .. } | ApiError::Server { .. } => {
            api_unreachable_error()
        }
        ApiError::InvalidResponse { .. } => IpcError::new(
            "api_unreachable",
            "GGDesk returned an unexpected response. Try again.",
        ),
        ApiError::Config { .. } => IpcError::new(
            "setup_unavailable",
            "Setup can't reach GGDesk on this station. Contact support.",
        ),
    }
}

fn map_workspace_api_error(err: ApiError) -> IpcError {
    match err {
        ApiError::Unauthorized { .. } => connect_invalid(),
        ApiError::RateLimited { .. } => rate_limited_error(),
        ApiError::Network { .. } | ApiError::Unavailable { .. } | ApiError::Server { .. } => {
            api_unreachable_error()
        }
        ApiError::InvalidResponse { .. } => IpcError::new(
            "api_unreachable",
            "GGDesk returned an unexpected response. Try again.",
        ),
        ApiError::Config { .. } => IpcError::new(
            "setup_unavailable",
            "Setup can't reach GGDesk on this station. Contact support.",
        ),
        ApiError::Forbidden { .. } | ApiError::NotFound { .. } | ApiError::Validation { .. } => {
            IpcError::new(
                "workspace_unavailable",
                "Could not load the workspace games. Try again.",
            )
        }
    }
}

fn map_install_api_error(err: ApiError) -> IpcError {
    match err {
        ApiError::NotFound { .. } => IpcError::new(
            "game_not_assigned",
            "That game isn't assigned to this workspace anymore.",
        ),
        ApiError::Validation { .. } => IpcError::new(
            "invalid_path",
            "GGDesk rejected that game path. Check the path and try again.",
        ),
        ApiError::Unauthorized { .. } | ApiError::Forbidden { .. } => connect_invalid(),
        ApiError::RateLimited { .. } => rate_limited_error(),
        ApiError::Network { .. } | ApiError::Unavailable { .. } | ApiError::Server { .. } => {
            IpcError::new(
                "api_unreachable",
                "Could not reach GGDesk to save the game path. Try again.",
            )
        }
        ApiError::InvalidResponse { .. } => IpcError::new(
            "api_unreachable",
            "GGDesk returned an unexpected response. Try again.",
        ),
        ApiError::Config { .. } => IpcError::new(
            "setup_unavailable",
            "Setup can't reach GGDesk on this station. Contact support.",
        ),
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
        let cache = guard.workspace_cache().map_err(ipc_storage_error)?;
        let setup_completed = guard.setup_completed().map_err(ipc_storage_error)?;
        let workspace_name = cache
            .and_then(|record| record.tenant_name)
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "GGDesk Station".to_string());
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
            workspace_name,
            needs_setup: !setup_completed,
            setup_completed,
        })
    }

    fn list_games(&self) -> Result<ListGamesResult, IpcError> {
        // Cached SQLite state only: no network or filesystem access. Only
        // games with an added path are exposed to customers.
        let guard = lock_store(&self.store);
        let pc_id = guard
            .provisioning()
            .map_err(ipc_storage_error)?
            .map(|prov| prov.pc_id)
            .unwrap_or_default();
        let records = guard
            .list_effective_games(&pc_id)
            .map_err(ipc_storage_error)?;
        drop(guard);

        let mut games: Vec<GameSummary> = records
            .into_iter()
            .filter(|record| record.path_added())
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
        let (pc_id, record) = {
            let guard = lock_store(&self.store);
            let prov = guard
                .provisioning()
                .map_err(ipc_storage_error)?
                .ok_or_else(|| IpcError::agent_not_ready("PC is not provisioned"))?;
            let record = guard
                .effective_game(&prov.pc_id, &params.game_id)
                .map_err(ipc_storage_error)?
                .ok_or_else(|| {
                    IpcError::new(
                        "game_not_found",
                        "That game isn't assigned to this station.",
                    )
                })?;
            (prov.pc_id, record)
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
                self.persist_game_health(&pc_id, &record.game_id, "missing", &checked_at)?;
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
                self.persist_game_health(&pc_id, &record.game_id, "invalid", &checked_at)?;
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
                self.persist_game_health(&pc_id, &record.game_id, "valid", &checked_at)?;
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

    async fn superadmin_unlock(
        &self,
        params: &SuperadminUnlockParams,
    ) -> Result<StaffUnlockResult, IpcError> {
        params.validate()?;
        self.require_provisioned()?;
        let Some(runtime) = self.maintenance.as_ref() else {
            return Err(IpcError::new(
                "lockdown_not_installed",
                "Kiosk lockdown is not installed on this PC",
            ));
        };
        begin_superadmin_unlock(runtime, params).await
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

    async fn check_for_updates(&self) -> Result<CheckForUpdatesResult, IpcError> {
        if !self.config.auto_update {
            return Ok(CheckForUpdatesResult { triggered: false });
        }
        let Some(trigger) = self.update_trigger.as_ref() else {
            return Ok(CheckForUpdatesResult { triggered: false });
        };
        trigger.request();
        tracing::info!(
            event = "update.check_requested",
            "kiosk launch requested an immediate update check"
        );
        Ok(CheckForUpdatesResult { triggered: true })
    }

    async fn get_setup_state(&self) -> Result<SetupStateResult, IpcError> {
        let (pc_id, connected, completed, cache) = {
            let guard = lock_store(&self.store);
            let prov = guard.provisioning().map_err(ipc_storage_error)?;
            let connected = match &prov {
                Some(_) => guard.load_token(self.protector.as_ref()).is_ok(),
                None => false,
            };
            let completed = guard.setup_completed().map_err(ipc_storage_error)?;
            let cache = if connected {
                guard.workspace_cache().map_err(ipc_storage_error)?
            } else {
                None
            };
            let pc_id = prov.map(|p| p.pc_id).unwrap_or_default();
            (pc_id, connected, completed, cache)
        };
        let games = if connected {
            self.collect_setup_games(&pc_id)?
        } else {
            Vec::new()
        };
        let workspace = if connected {
            Some(workspace_info_from_cache(cache.as_ref()))
        } else {
            None
        };
        Ok(SetupStateResult {
            needs_setup: !connected || !completed,
            workspace,
            games,
        })
    }

    async fn setup_connect_workspace(
        &self,
        params: &SetupConnectParams,
    ) -> Result<SetupConnectResult, IpcError> {
        params.validate()?;
        let slug = params.workspace_slug.trim();
        let (token, api): (String, Arc<dyn DeviceApi>) =
            if let Some(code) = params.pairing_code.as_deref() {
                let pairing_api: Arc<dyn DeviceApi> = match &self.api {
                    Some(api) => Arc::clone(api),
                    None => Arc::new(
                        HttpDeviceApi::new_unauthenticated(&self.config.api_base_url)
                            .map_err(map_connect_api_error)?,
                    ),
                };
                let pair = pairing_api
                    .pair(PairRequest {
                        workspace_slug: slug.to_string(),
                        code: code.to_string(),
                    })
                    .await
                    .map_err(map_connect_api_error)?;
                let token = pair.token.trim().to_string();
                if token.is_empty() || token.len() > 4096 || token.chars().any(char::is_control) {
                    return Err(connect_invalid());
                }
                let api: Arc<dyn DeviceApi> = match &self.api {
                    Some(api) => Arc::clone(api),
                    None => Arc::new(
                        HttpDeviceApi::new(&self.config.api_base_url, &token)
                            .map_err(map_connect_api_error)?,
                    ),
                };
                (token, api)
            } else {
                let token = params
                    .device_token
                    .as_deref()
                    .ok_or_else(connect_invalid)?
                    .trim()
                    .to_string();
                let api: Arc<dyn DeviceApi> = match &self.api {
                    Some(api) => Arc::clone(api),
                    None => Arc::new(
                        HttpDeviceApi::new(&self.config.api_base_url, &token)
                            .map_err(map_connect_api_error)?,
                    ),
                };
                (token, api)
            };
        let me = api.me().await.map_err(map_connect_api_error)?;
        let tenant = me.tenant.as_ref().ok_or_else(connect_invalid)?;
        let tenant_slug = tenant.slug.trim();
        if tenant_slug.is_empty() || !tenant_slug.eq_ignore_ascii_case(slug) {
            return Err(connect_invalid());
        }
        let provisioning = persist_provisioning(
            &self.store,
            &me,
            &self.config,
            token.as_bytes(),
            self.protector.as_ref(),
            self.clock.as_ref(),
        )
        .map_err(|err| match err {
            CoreError::Api(api_err) => map_connect_api_error(api_err),
            other => {
                tracing::error!(error = %other, "failed to persist workspace connection");
                IpcError::new(
                    "setup_save_failed",
                    "Could not save the workspace connection. Try again.",
                )
            }
        })?;
        let workspace_name = if tenant.name.trim().is_empty() {
            tenant_slug.to_string()
        } else {
            tenant.name.trim().to_string()
        };
        self.journal_game_event(
            "setup.workspace_connected",
            &provisioning.pc_id,
            &serde_json::json!({
                "tenant_slug": tenant_slug,
                "tenant_name": workspace_name,
            }),
        );
        Ok(SetupConnectResult {
            connected: true,
            workspace: SetupConnectedWorkspace {
                name: workspace_name,
                slug: tenant_slug.to_string(),
            },
            station_name: provisioning.pc_name,
        })
    }

    async fn get_setup_games(&self) -> Result<SetupGamesResult, IpcError> {
        let pc_id = self.require_connected_pc()?;
        let api = self.resolve_api().ok_or_else(workspace_not_connected)?;
        let now = iso(self.clock.now());
        match api.workspace().await {
            Ok(workspace) => {
                let workspace_pc = workspace
                    .pc
                    .as_ref()
                    .map(|pc| pc.name.trim())
                    .filter(|name| !name.is_empty());
                let games: Vec<WorkspaceGameInput> = workspace
                    .games
                    .iter()
                    .map(|game| WorkspaceGameInput {
                        game_id: game.game_id.clone(),
                        installation_id: game.installation_id.clone(),
                        name: game.name.clone(),
                        artwork_url: game.artwork_url.clone(),
                        description: game.description.clone(),
                        enabled: game.enabled,
                        exe_path: game.exe_path.clone(),
                        working_dir: game.working_dir.clone(),
                        launch_args: game.launch_args.clone(),
                        path_source: game.path_source.clone(),
                    })
                    .collect();
                {
                    let mut guard = lock_store(&self.store);
                    guard
                        .update_workspace_cache(
                            Some(workspace.tenant.slug.as_str()),
                            Some(workspace.tenant.name.as_str()),
                            Some(workspace.branch.name.as_str()),
                            workspace_pc,
                            &now,
                        )
                        .map_err(ipc_storage_error)?;
                    guard
                        .apply_workspace(&games, &now)
                        .map_err(ipc_storage_error)?;
                    guard
                        .journal(
                            "setup.workspace_games_cached",
                            Some(&pc_id),
                            &serde_json::json!({
                                "games": games.len(),
                                "tenant_slug": workspace.tenant.slug,
                                "tenant_name": workspace.tenant.name,
                            }),
                        )
                        .map_err(ipc_storage_error)?;
                }
                let games = self.collect_setup_games(&pc_id)?;
                Ok(SetupGamesResult { games })
            }
            Err(err) => {
                // Offline fallback: use cached panel/local games when present.
                let usable_cache = {
                    let guard = lock_store(&self.store);
                    let cached_workspace = guard.workspace_games().map_err(ipc_storage_error)?;
                    let cached_local = guard.local_games().map_err(ipc_storage_error)?;
                    let cached_assignments =
                        guard.game_assignments(&pc_id).map_err(ipc_storage_error)?;
                    !cached_workspace.is_empty()
                        || !cached_local.is_empty()
                        || !cached_assignments.is_empty()
                };
                if usable_cache {
                    let games = self.collect_setup_games(&pc_id)?;
                    Ok(SetupGamesResult { games })
                } else {
                    Err(map_workspace_api_error(err))
                }
            }
        }
    }

    async fn setup_set_game_path(
        &self,
        params: &SetupSetGamePathParams,
    ) -> Result<SetupSetGamePathResult, IpcError> {
        params.validate()?;
        let exe_path = params.exe_path.trim();
        let working_dir = params
            .working_dir
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let launch_args = params
            .launch_args
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());

        if !self.path_checker.exists(exe_path) {
            return Err(IpcError::new(
                "path_not_found",
                "That executable wasn't found. Check the path and try again.",
            ));
        }

        let (pc_id, connected) = {
            let guard = lock_store(&self.store);
            let prov = guard.provisioning().map_err(ipc_storage_error)?;
            let connected = match &prov {
                Some(_) => guard.load_token(self.protector.as_ref()).is_ok(),
                None => false,
            };
            let pc_id = prov.map(|p| p.pc_id).unwrap_or_default();
            (pc_id, connected)
        };

        let (effective, panel_ids) = {
            let guard = lock_store(&self.store);
            let effective = guard
                .list_effective_games(&pc_id)
                .map_err(ipc_storage_error)?;
            let mut panel_ids: HashSet<String> = guard
                .workspace_games()
                .map_err(ipc_storage_error)?
                .into_iter()
                .map(|game| game.game_id)
                .collect();
            for assignment in guard.game_assignments(&pc_id).map_err(ipc_storage_error)? {
                panel_ids.insert(assignment.game_id);
            }
            (effective, panel_ids)
        };

        let target = effective
            .iter()
            .find(|record| record.game_id == params.game_id)
            .cloned();
        let template = default_template(&params.game_id);
        if target.is_none() && template.is_none() {
            return Err(IpcError::new(
                "game_not_found",
                "That game isn't available on this station.",
            ));
        }
        let is_panel_assigned = panel_ids.contains(&params.game_id);
        let now = iso(self.clock.now());

        if is_panel_assigned && connected {
            if let Some(api) = self.resolve_api() {
                let request = GameInstallationRequest {
                    exe_path: exe_path.to_string(),
                    working_dir: working_dir.map(ToString::to_string),
                    launch_args: launch_args.map(ToString::to_string),
                };
                let response = api
                    .report_game_installation(&params.game_id, request)
                    .await
                    .map_err(map_install_api_error)?;
                if !response.accepted {
                    return Err(IpcError::new(
                        "setup_save_failed",
                        "GGDesk did not accept that game path. Try again.",
                    ));
                }
                let stored_source = match response.path_source.as_deref() {
                    Some("panel") => "panel",
                    _ => "device",
                };
                {
                    let mut guard = lock_store(&self.store);
                    guard
                        .save_game_path(
                            &params.game_id,
                            exe_path,
                            working_dir,
                            launch_args,
                            stored_source,
                            &now,
                        )
                        .map_err(ipc_storage_error)?;
                    guard
                        .journal(
                            "setup.game_path_saved",
                            Some(&params.game_id),
                            &serde_json::json!({
                                "game_id": params.game_id,
                                "path_source": "panel",
                                "saved": true,
                            }),
                        )
                        .map_err(ipc_storage_error)?;
                }
                return Ok(SetupSetGamePathResult {
                    game_id: params.game_id.clone(),
                    saved: true,
                    path_source: "panel".to_string(),
                });
            }
        }

        // Local/default template or panel game while offline: persist both the
        // local game metadata and the executable path locally.
        let existing_local = {
            let guard = lock_store(&self.store);
            guard
                .local_game(&params.game_id)
                .map_err(ipc_storage_error)?
        };
        let (installation_id, name, artwork_url, description, enabled) = match &target {
            Some(record) => (
                existing_local
                    .as_ref()
                    .map(|local| local.installation_id.clone())
                    .filter(|id| !id.trim().is_empty())
                    .unwrap_or_else(|| record.installation_id.clone()),
                record.name.clone(),
                record.artwork_url.clone(),
                record.description.clone(),
                record.enabled,
            ),
            None => {
                let template = template.as_ref().ok_or_else(|| {
                    IpcError::new(
                        "game_not_found",
                        "That game isn't available on this station.",
                    )
                })?;
                (
                    existing_local
                        .as_ref()
                        .map(|local| local.installation_id.clone())
                        .filter(|id| !id.trim().is_empty())
                        .unwrap_or_else(|| template.installation_id.to_string()),
                    template.name.to_string(),
                    template.artwork_url.map(ToString::to_string),
                    Some(template.description.to_string()),
                    true,
                )
            }
        };
        {
            let mut guard = lock_store(&self.store);
            guard
                .upsert_local_game(&LocalGameInput {
                    game_id: params.game_id.clone(),
                    installation_id,
                    name,
                    artwork_url,
                    description,
                    enabled,
                    updated_at: now.clone(),
                })
                .map_err(ipc_storage_error)?;
            guard
                .save_game_path(
                    &params.game_id,
                    exe_path,
                    working_dir,
                    launch_args,
                    "local",
                    &now,
                )
                .map_err(ipc_storage_error)?;
            guard
                .journal(
                    "setup.game_path_saved",
                    Some(&params.game_id),
                    &serde_json::json!({
                        "game_id": params.game_id,
                        "path_source": "local",
                        "saved": true,
                    }),
                )
                .map_err(ipc_storage_error)?;
        }
        Ok(SetupSetGamePathResult {
            game_id: params.game_id.clone(),
            saved: true,
            path_source: "local".to_string(),
        })
    }

    async fn setup_complete(
        &self,
        params: &SetupCompleteParams,
    ) -> Result<SetupCompleteResult, IpcError> {
        params.validate()?;
        let pc_id = self.require_connected_pc()?;
        let effective = {
            let guard = lock_store(&self.store);
            guard
                .list_effective_games(&pc_id)
                .map_err(ipc_storage_error)?
        };
        let added: HashSet<&str> = effective
            .iter()
            .filter(|record| record.path_added())
            .map(|record| record.game_id.as_str())
            .collect();
        let incomplete = || {
            IpcError::new(
                "setup_incomplete",
                "Add a game path before finishing setup.",
            )
        };
        if added.is_empty() {
            return Err(incomplete());
        }
        if let Some(ids) = &params.game_ids {
            if !ids.is_empty() && ids.iter().any(|id| !added.contains(id.as_str())) {
                return Err(incomplete());
            }
        }
        let now = iso(self.clock.now());
        {
            let mut guard = lock_store(&self.store);
            guard
                .mark_setup_completed(&now)
                .map_err(ipc_storage_error)?;
            guard
                .journal(
                    "setup.completed",
                    Some(&pc_id),
                    &serde_json::json!({
                        "games_with_paths": added.len(),
                        "selected_games": params.game_ids.as_ref().map(Vec::len).unwrap_or(0),
                    }),
                )
                .map_err(ipc_storage_error)?;
        }
        Ok(SetupCompleteResult { completed: true })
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
