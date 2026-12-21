use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use ggclient_agent_storage::{CommandInput, GameAssignmentInput, Provisioning, ProvisioningInput};
use ggclient_api::{DeviceApi, DeviceMeResponse, HeartbeatRequest, HttpDeviceApi};
use ggclient_ipc::ShutdownSignal;
use ggclient_updater::{ServiceRestarter, UpdateClient, Version};
use serde_json::json;
use tokio::sync::Notify;

use crate::command::{ack_pending_outbox, execute_pending_commands};
use crate::config::{Config, INITIAL_UPDATE_DELAY_S};
use crate::error::CoreError;
use crate::heartbeat::{
    mark_api_success, mark_credential_invalid, AttemptOutcome, HeartbeatMachine,
};
use crate::time::{apply_jitter, iso, parse_iso, Clock, Jitter, RuntimeStatus};
use crate::{lock_store, SharedStore};

/// Coalescing wake-up handle for the isolated update loop. A request (for
/// example from kiosk startup over IPC) cuts short the current initial-delay
/// or interval wait so the next check runs promptly; multiple requests before
/// a check starts collapse into one check.
#[derive(Debug, Default)]
pub struct UpdateTrigger {
    pending: AtomicBool,
    notify: Notify,
}

impl UpdateTrigger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a request for an immediate update check and wakes a waiting
    /// update loop. Never blocks; safe to call from any async task.
    pub fn request(&self) {
        self.pending.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }

    /// Returns whether a request is currently pending (test/diagnostic only).
    #[cfg(test)]
    pub(crate) fn is_pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    pub(crate) fn take_pending(&self) -> bool {
        self.pending.swap(false, Ordering::SeqCst)
    }

    async fn notified(&self) {
        loop {
            if self.pending.load(Ordering::SeqCst) {
                return;
            }
            self.notify.notified().await;
        }
    }
}

/// Runtime dependencies for the portable agent loops.
#[derive(Clone)]
pub struct AgentRuntime {
    pub config: Config,
    pub store: SharedStore,
    pub api: Option<Arc<dyn DeviceApi>>,
    pub protector: Arc<dyn ggclient_agent_storage::SecretProtector>,
    pub clock: Arc<dyn Clock>,
    pub jitter: Arc<dyn Jitter>,
    pub hardware_info: serde_json::Value,
    pub status: Arc<RuntimeStatus>,
    pub updater: Option<Arc<UpdateClient>>,
    pub restarter: Option<Arc<dyn ServiceRestarter>>,
    update_trigger: Arc<UpdateTrigger>,
}

impl AgentRuntime {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: Config,
        store: SharedStore,
        api: Option<Arc<dyn DeviceApi>>,
        protector: Arc<dyn ggclient_agent_storage::SecretProtector>,
        clock: Arc<dyn Clock>,
        jitter: Arc<dyn Jitter>,
        hardware_info: serde_json::Value,
        status: Arc<RuntimeStatus>,
    ) -> Self {
        Self {
            config,
            store,
            api,
            protector,
            clock,
            jitter,
            hardware_info,
            status,
            updater: None,
            restarter: None,
            update_trigger: Arc::new(UpdateTrigger::new()),
        }
    }

    pub fn with_update(
        mut self,
        updater: Arc<UpdateClient>,
        restarter: Arc<dyn ServiceRestarter>,
    ) -> Self {
        self.updater = Some(updater);
        self.restarter = Some(restarter);
        self
    }

    /// Returns the shared trigger for the configured update loop, or `None`
    /// when automatic updates are disabled or no update client is configured.
    pub fn update_trigger(&self) -> Option<Arc<UpdateTrigger>> {
        if self.config.auto_update && self.updater.is_some() {
            Some(Arc::clone(&self.update_trigger))
        } else {
            None
        }
    }
}

/// Validates the token with `GET /device/me`, then persists protected token
/// material + provisioning metadata + snapshot + assignments + pending commands.
/// The raw token is never logged, journaled or stored in SQLite.
pub async fn provision(
    store: &SharedStore,
    api: &dyn DeviceApi,
    config: &Config,
    token: &[u8],
    protector: &dyn ggclient_agent_storage::SecretProtector,
    clock: &dyn Clock,
) -> Result<Provisioning, CoreError> {
    let token_text = std::str::from_utf8(token)
        .map_err(|_| CoreError::Config("device token must be valid UTF-8 text".into()))?;
    let token = token_text.trim().as_bytes();
    if token.is_empty() {
        return Err(CoreError::Config("device token must not be empty".into()));
    }
    if token.iter().any(|b| b.is_ascii_control()) {
        return Err(CoreError::Config(
            "device token must not contain control characters".into(),
        ));
    }

    // Validate first: nothing is persisted for a rejected token.
    let me = api.me().await?;
    persist_provisioning(store, &me, config, token, protector, clock)
}

/// Persists an already-validated `/device/me` response (used by both the CLI
/// `provision` command and the kiosk first-run setup wizard). Nothing is
/// persisted if any validation fails.
pub(crate) fn persist_provisioning(
    store: &SharedStore,
    me: &DeviceMeResponse,
    config: &Config,
    token: &[u8],
    protector: &dyn ggclient_agent_storage::SecretProtector,
    clock: &dyn Clock,
) -> Result<Provisioning, CoreError> {
    let token_text = std::str::from_utf8(token)
        .map_err(|_| CoreError::Config("device token must be valid UTF-8 text".into()))?;
    let token = token_text.trim().as_bytes();
    if token.is_empty() {
        return Err(CoreError::Config("device token must not be empty".into()));
    }
    if token.iter().any(|b| b.is_ascii_control()) {
        return Err(CoreError::Config(
            "device token must not contain control characters".into(),
        ));
    }

    let now = iso(clock.now());
    let pc_id = me.pc.id.to_string();
    let games: Vec<GameAssignmentInput> = mapping_games(me);
    let commands: Vec<CommandInput> = mapping_commands(me, &now);
    let pc_raw_json = serde_json::to_string(&me.pc)?;
    let active_session_json = me
        .pc
        .active_session
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;

    let mut guard = lock_store(store);
    let count = guard.apply_sync(
        &pc_id,
        &pc_raw_json,
        Some(&me.pc.status),
        active_session_json.as_deref(),
        &now,
        &games,
        &commands,
    )?;
    cache_workspace_from_me(&mut guard, me, &now)?;
    let input = ProvisioningInput {
        pc_id: pc_id.clone(),
        tenant_id: me.pc.tenant_id.to_string(),
        branch_id: me.pc.branch_id.to_string(),
        pc_name: me.pc.name.clone(),
        api_base_url: config.api_base_url.clone(),
        provisioned_at: now.clone(),
        last_validated_at: now,
    };
    let provisioning = guard.save_provisioning(&input, token, protector)?;
    // A fresh provisioning event clears credential-invalid / retry state.
    guard.save_api_state(&ggclient_agent_storage::ApiState::default())?;
    guard.set_meta("agent_version_seen", env!("CARGO_PKG_VERSION"))?;
    guard.journal(
        "provisioning.saved",
        Some(&pc_id),
        &json!({
            "pc_name": provisioning.pc_name,
            "tenant_id": provisioning.tenant_id,
            "branch_id": provisioning.branch_id,
            "token_fingerprint": provisioning.token_fingerprint,
            "assignments": count,
            "pending_commands": commands.len(),
        }),
    )?;
    guard.journal(
        "workspace.cache_updated",
        Some(&pc_id),
        &json!({
            "tenant_slug": cached_tenant_slug(me),
            "tenant_name": cached_tenant_name(me),
            "branch_name": cached_branch_name(me),
        }),
    )?;
    drop(guard);
    tracing::info!(
        pc_id = %provisioning.pc_id,
        pc_name = %provisioning.pc_name,
        assignments = count,
        pending_commands = commands.len(),
        token_fingerprint = %provisioning.token_fingerprint,
        "provisioning stored"
    );
    Ok(provisioning)
}

fn cached_tenant_slug(me: &DeviceMeResponse) -> Option<&str> {
    me.tenant
        .as_ref()
        .map(|tenant| tenant.slug.trim())
        .filter(|slug| !slug.is_empty())
}

fn cached_tenant_name(me: &DeviceMeResponse) -> Option<&str> {
    me.tenant
        .as_ref()
        .map(|tenant| tenant.name.trim())
        .filter(|name| !name.is_empty())
}

fn cached_branch_name(me: &DeviceMeResponse) -> Option<&str> {
    me.branch
        .as_ref()
        .map(|branch| branch.name.trim())
        .filter(|name| !name.is_empty())
}

/// Updates the cached café/workspace identity from a `/device/me` response.
/// `None` fields preserve the previous cache entry.
pub(crate) fn cache_workspace_from_me(
    guard: &mut ggclient_agent_storage::StateStore,
    me: &DeviceMeResponse,
    at: &str,
) -> Result<(), CoreError> {
    guard.update_workspace_cache(
        cached_tenant_slug(me),
        cached_tenant_name(me),
        cached_branch_name(me),
        Some(me.pc.name.as_str()),
        at,
    )?;
    Ok(())
}

fn mapping_games(me: &DeviceMeResponse) -> Vec<GameAssignmentInput> {
    me.pc
        .games
        .iter()
        .map(|game| GameAssignmentInput {
            pc_id: game.pc_id.to_string(),
            game_id: game.game_id.to_string(),
            name: game.name.clone(),
            artwork_url: game.artwork_url.clone(),
            description: game.description.clone(),
            enabled: game.enabled,
            exe_path: game.exe_path.clone(),
            launch_args: game.launch_args.clone(),
            working_dir: game.working_dir.clone(),
            is_installed: game.is_installed,
        })
        .collect()
}

fn mapping_commands(me: &DeviceMeResponse, received_at: &str) -> Vec<CommandInput> {
    me.pending_commands
        .iter()
        .map(|cmd| CommandInput {
            command_id: cmd.id.to_string(),
            pc_id: cmd.pc_id.to_string(),
            command_type: cmd.command_type.clone(),
            payload_json: serde_json::to_string(&cmd.payload)
                .unwrap_or_else(|_| "null".to_string()),
            received_at: received_at.to_string(),
        })
        .collect()
}

/// Builds an HTTP API client from the protected token in the state store.
/// Returns `None` when not provisioned or the token is missing/unreadable so
/// loops idle and IPC reports `needs_provisioning`.
pub fn try_load_api(
    store: &SharedStore,
    config: &Config,
    protector: &Arc<dyn ggclient_agent_storage::SecretProtector>,
) -> Option<Arc<dyn DeviceApi>> {
    let token = {
        let guard = lock_store(store);
        match guard.provisioning() {
            Ok(Some(_)) => {}
            Ok(None) => return None,
            Err(err) => {
                tracing::warn!(error = %err, "failed to read provisioning state");
                return None;
            }
        }
        match guard.load_token(protector.as_ref()) {
            Ok(token) => token,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "device token unavailable; heartbeat/sync will idle until re-provisioned"
                );
                return None;
            }
        }
    };
    let token_text = match std::str::from_utf8(&token) {
        Ok(text) => text.trim(),
        Err(_) => {
            tracing::warn!("stored device token is not valid UTF-8");
            return None;
        }
    };
    match HttpDeviceApi::new(&config.api_base_url, token_text) {
        Ok(api) => Some(Arc::new(api)),
        Err(err) => {
            tracing::warn!(error = %err, "failed to construct API client from stored token");
            None
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    pub acked: usize,
    pub ack_failed: usize,
    pub stale_removed: usize,
    pub assignments: usize,
    pub executed_commands: usize,
    pub pending_commands: i64,
    pub credential_invalid: bool,
}

/// One sync cycle:
/// 1. Reconcile executed-but-unacked outbox rows before any new execution.
/// 2. Fetch `/device/me`, store snapshot/assignments and queue new commands.
/// 3. Execute not-yet-executed commands exactly once.
/// 4. Send acknowledgements for the outbox (retrying any failures).
pub async fn sync_once(
    api: &dyn DeviceApi,
    store: &SharedStore,
    config: &Config,
    clock: &dyn Clock,
) -> Result<SyncReport, CoreError> {
    let mut report = SyncReport::default();

    let ack_before = ack_pending_outbox(api, store, config, clock).await?;
    report.acked += ack_before.acked;
    report.ack_failed += ack_before.failed;
    report.stale_removed += ack_before.stale_removed;
    if ack_before.credential_invalid {
        report.credential_invalid = true;
        return Ok(report);
    }

    let me = match api.me().await {
        Ok(me) => me,
        Err(err) if err.is_unauthorized() => {
            let mut guard = lock_store(store);
            mark_credential_invalid(&mut guard, config, clock, "sync")?;
            drop(guard);
            tracing::error!("sync rejected device credential; state credential_invalid");
            report.credential_invalid = true;
            return Ok(report);
        }
        Err(err) => return Err(CoreError::Api(err)),
    };

    let now = iso(clock.now());
    let pc_id = me.pc.id.to_string();
    let games = mapping_games(&me);
    let commands = mapping_commands(&me, &now);
    let pc_raw_json = serde_json::to_string(&me.pc)?;
    let active_session_json = me
        .pc
        .active_session
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;

    let assignments = {
        let mut guard = lock_store(store);
        let count = guard.apply_sync(
            &pc_id,
            &pc_raw_json,
            Some(&me.pc.status),
            active_session_json.as_deref(),
            &now,
            &games,
            &commands,
        )?;
        cache_workspace_from_me(&mut guard, &me, &now)?;
        mark_api_success(&mut guard, "sync")?;
        guard.journal(
            "sync.applied",
            Some(&pc_id),
            &json!({
                "assignments": count,
                "pending_commands_received": commands.len(),
                "pc_status": me.pc.status,
            }),
        )?;
        count
    };
    report.assignments = assignments;

    let execution = execute_pending_commands(store, clock)?;
    report.executed_commands = execution.executed;

    let ack_after = ack_pending_outbox(api, store, config, clock).await?;
    report.acked += ack_after.acked;
    report.ack_failed += ack_after.failed;
    report.stale_removed += ack_after.stale_removed;
    report.credential_invalid = ack_after.credential_invalid;
    report.pending_commands = {
        let guard = lock_store(store);
        guard.pending_command_count()?
    };
    Ok(report)
}

fn retry_wait(next_retry_at: Option<&str>, now: DateTime<Utc>) -> Duration {
    match next_retry_at.and_then(parse_iso) {
        Some(due) if due > now => (due - now).to_std().unwrap_or(Duration::ZERO),
        _ => Duration::ZERO,
    }
}

async fn wait_or_shutdown(signal: &mut ShutdownSignal, duration: Duration) -> bool {
    if signal.is_shutdown() {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(duration) => signal.is_shutdown(),
        _ = signal.cancelled() => true,
    }
}

/// Heartbeat loop: ~30s ± jitter when healthy, exponential backoff on
/// failures, long backoff + `credential_invalid` on 401. All scheduling state
/// is persisted in `api_state`.
pub async fn run_heartbeat_loop(runtime: &AgentRuntime, mut shutdown: ShutdownSignal) {
    let machine = HeartbeatMachine::new(
        runtime.config.heartbeat_config(),
        Arc::clone(&runtime.jitter),
    );
    loop {
        if shutdown.is_shutdown() {
            break;
        }
        let Some(api) = runtime.api.as_ref() else {
            if wait_or_shutdown(&mut shutdown, Duration::from_secs(2)).await {
                break;
            }
            continue;
        };
        let (state, provisioned, wait) = {
            let guard = lock_store(&runtime.store);
            let provisioned = matches!(guard.provisioning(), Ok(Some(_)));
            let state = guard.api_state().unwrap_or_default();
            let wait = retry_wait(state.next_retry_at.as_deref(), runtime.clock.now());
            (state, provisioned, wait)
        };
        if !provisioned {
            if wait_or_shutdown(&mut shutdown, Duration::from_secs(2)).await {
                break;
            }
            continue;
        }
        if !wait.is_zero() {
            if wait_or_shutdown(&mut shutdown, wait.min(Duration::from_secs(1))).await {
                break;
            }
            continue;
        }

        let mut working_state = state.clone();
        let request = HeartbeatRequest {
            agent_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            hardware_info: Some(runtime.hardware_info.clone()),
        };
        let step = machine
            .attempt(
                api.as_ref(),
                &mut working_state,
                runtime.clock.as_ref(),
                &request,
            )
            .await;

        let persist = {
            let mut guard = lock_store(&runtime.store);
            let persisted = guard
                .save_api_state(&working_state)
                .map_err(CoreError::from)
                .and_then(|()| {
                    let (event, details) = match step.outcome {
                        AttemptOutcome::Success => (
                            "heartbeat.succeeded",
                            json!({
                                "status": step.status,
                                "next_retry_at": iso(step.next_retry_at),
                                "delay_ms": step.delay.as_millis() as u64,
                            }),
                        ),
                        AttemptOutcome::CredentialInvalid => (
                            "heartbeat.credential_invalid",
                            json!({
                                "error_code": step.error_code,
                                "next_retry_at": iso(step.next_retry_at),
                                "delay_ms": step.delay.as_millis() as u64,
                            }),
                        ),
                        AttemptOutcome::Retry => (
                            "heartbeat.failed",
                            json!({
                                "error_code": step.error_code,
                                "consecutive_failures": working_state.consecutive_failures,
                                "next_retry_at": iso(step.next_retry_at),
                                "delay_ms": step.delay.as_millis() as u64,
                            }),
                        ),
                    };
                    guard
                        .journal(event, working_state.last_status.as_deref(), &details)
                        .map_err(CoreError::from)
                });
            persisted
        };
        if let Err(err) = persist {
            tracing::error!(error = %err, "failed to persist heartbeat state");
        }

        runtime
            .status
            .set_api_reachable(step.outcome == AttemptOutcome::Success);
        match step.outcome {
            AttemptOutcome::Success => {
                tracing::debug!(
                    status = ?step.status,
                    received_at = ?step.server_received_at,
                    next_delay_ms = step.delay.as_millis() as u64,
                    "heartbeat succeeded"
                );
            }
            AttemptOutcome::CredentialInvalid => {
                tracing::error!(
                    error_code = ?step.error_code,
                    retry_in_s = step.delay.as_secs(),
                    "heartbeat rejected: credential_invalid; long backoff"
                );
            }
            AttemptOutcome::Retry => {
                tracing::warn!(
                    error_code = ?step.error_code,
                    error = ?step.error_message,
                    consecutive_failures = working_state.consecutive_failures,
                    retry_in_ms = step.delay.as_millis() as u64,
                    "heartbeat failed; backing off"
                );
            }
        }
        // The next iteration reads persisted `next_retry_at` and waits.
    }
}

/// Sync/command loop: `/device/me` + command execution + ack outbox every
/// `sync_interval_s` when healthy, exponential backoff on failures, and a long
/// pause while credential state is invalid.
pub async fn run_sync_loop(runtime: &AgentRuntime, mut shutdown: ShutdownSignal) {
    let machine = HeartbeatMachine::new(
        runtime.config.heartbeat_config(),
        Arc::clone(&runtime.jitter),
    );
    let mut failures: u32 = {
        let guard = lock_store(&runtime.store);
        guard
            .api_state()
            .map(|state| state.consecutive_failures.clamp(0, 100) as u32)
            .unwrap_or(0)
    };
    let mut next_at = runtime.clock.now();
    loop {
        if shutdown.is_shutdown() {
            break;
        }
        let now = runtime.clock.now();
        if now < next_at {
            let remaining = (next_at - now).to_std().unwrap_or(Duration::ZERO);
            if wait_or_shutdown(&mut shutdown, remaining.min(Duration::from_secs(1))).await {
                break;
            }
            continue;
        }
        let Some(api) = runtime.api.as_ref() else {
            if wait_or_shutdown(&mut shutdown, Duration::from_secs(2)).await {
                break;
            }
            continue;
        };
        let wait = {
            let guard = lock_store(&runtime.store);
            let provisioned = matches!(guard.provisioning(), Ok(Some(_)));
            if !provisioned {
                Duration::from_secs(2)
            } else {
                let state = guard.api_state().unwrap_or_default();
                if state.credential_state == "invalid" {
                    retry_wait(state.next_retry_at.as_deref(), now)
                } else {
                    Duration::ZERO
                }
            }
        };
        if !wait.is_zero() {
            if wait_or_shutdown(&mut shutdown, wait.min(Duration::from_secs(1))).await {
                break;
            }
            continue;
        }

        match sync_once(
            api.as_ref(),
            &runtime.store,
            &runtime.config,
            runtime.clock.as_ref(),
        )
        .await
        {
            Ok(report) => {
                if report.credential_invalid {
                    runtime.status.set_api_reachable(false);
                    failures = failures.saturating_add(1);
                    next_at = runtime.clock.now() + runtime.config.credential_invalid_backoff();
                    tracing::error!("sync cycle stopped: credential_invalid");
                } else {
                    runtime.status.set_api_reachable(true);
                    failures = 0;
                    next_at = runtime.clock.now() + runtime.config.sync_interval();
                    tracing::debug!(
                        assignments = report.assignments,
                        executed_commands = report.executed_commands,
                        acked = report.acked,
                        ack_failed = report.ack_failed,
                        stale_removed = report.stale_removed,
                        "sync cycle completed"
                    );
                }
            }
            Err(err) => {
                failures = failures.saturating_add(1);
                runtime.status.set_api_reachable(false);
                let (delay, credential_invalid) = match &err {
                    CoreError::Api(api_err) if api_err.is_unauthorized() => {
                        let mut guard = lock_store(&runtime.store);
                        let marked = mark_credential_invalid(
                            &mut guard,
                            &runtime.config,
                            runtime.clock.as_ref(),
                            "sync_error",
                        );
                        if let Err(mark_err) = marked {
                            tracing::error!(error = %mark_err, "failed to persist credential_invalid state");
                        }
                        (runtime.config.credential_invalid_backoff(), true)
                    }
                    CoreError::Api(api_err) => (
                        machine.retry_delay(failures as i64, api_err.retry_after()),
                        false,
                    ),
                    _ => (machine.backoff_delay(failures as i64), false),
                };
                next_at = runtime.clock.now() + delay;
                {
                    let mut guard = lock_store(&runtime.store);
                    let details = json!({
                        "error": err.to_string(),
                        "consecutive_failures": failures,
                        "delay_ms": delay.as_millis() as u64,
                        "credential_invalid": credential_invalid,
                    });
                    if let Err(journal_err) = guard.journal("sync.failed", None, &details) {
                        tracing::warn!(error = %journal_err, "failed to write sync failure journal");
                    }
                }
                tracing::warn!(
                    error = %err,
                    consecutive_failures = failures,
                    retry_in_ms = delay.as_millis() as u64,
                    "sync cycle failed; backing off"
                );
            }
        }
    }
}

/// Initial delay before the first automatic update check: about 10 seconds
/// with the configured symmetric jitter, so startup/launch picks up updates quickly.
pub fn initial_update_delay(jitter_fraction: f64, unit: f64) -> Duration {
    apply_jitter(
        Duration::from_secs(INITIAL_UPDATE_DELAY_S),
        jitter_fraction,
        unit,
    )
}

/// Isolated periodic update loop. It waits for the jittered initial delay (or
/// an immediate trigger from kiosk startup), checks/stages (and on Windows
/// swaps + restarts), then waits the configured interval (which a later
/// trigger can also cut short). Every check/apply failure is caught and logged
/// so heartbeat and sync loops are never disrupted.
pub async fn run_update_loop(runtime: &AgentRuntime, shutdown: ShutdownSignal) {
    if !runtime.config.auto_update {
        tracing::info!(
            event = "update.disabled",
            "automatic updates are disabled by configuration"
        );
        return;
    }
    let Some(updater) = runtime.updater.as_ref() else {
        tracing::debug!(
            event = "update.not_configured",
            "no update client configured; automatic update loop idle"
        );
        return;
    };
    let initial = initial_update_delay(runtime.config.jitter_fraction, runtime.jitter.unit());
    let interval = runtime.config.update_interval();
    run_update_loop_with_schedule(
        runtime,
        updater.as_ref(),
        shutdown.clone(),
        initial,
        interval,
    )
    .await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateWait {
    Shutdown,
    Triggered,
    Elapsed,
}

async fn wait_for_update_or_shutdown(
    trigger: &UpdateTrigger,
    signal: &mut ShutdownSignal,
    duration: Duration,
) -> UpdateWait {
    if signal.is_shutdown() {
        return UpdateWait::Shutdown;
    }
    let notified = trigger.notified();
    tokio::pin!(notified);
    tokio::select! {
        _ = tokio::time::sleep(duration) => {
            if signal.is_shutdown() {
                UpdateWait::Shutdown
            } else {
                UpdateWait::Elapsed
            }
        }
        _ = &mut notified => {
            if signal.is_shutdown() {
                UpdateWait::Shutdown
            } else {
                trigger.take_pending();
                UpdateWait::Triggered
            }
        }
        _ = signal.cancelled() => UpdateWait::Shutdown,
    }
}

pub(crate) async fn run_update_loop_with_schedule(
    runtime: &AgentRuntime,
    updater: &UpdateClient,
    mut shutdown: ShutdownSignal,
    initial_delay: Duration,
    interval: Duration,
) {
    let trigger = Arc::clone(&runtime.update_trigger);
    if wait_for_update_or_shutdown(trigger.as_ref(), &mut shutdown, initial_delay).await
        == UpdateWait::Shutdown
    {
        return;
    }
    let current_version = match Version::parse(env!("CARGO_PKG_VERSION")) {
        Ok(version) => version,
        Err(err) => {
            tracing::error!(
                event = "update.version_parse_failed",
                error = %err,
                "running agent version is not valid SemVer; automatic updates disabled"
            );
            return;
        }
    };
    loop {
        if shutdown.is_shutdown() {
            break;
        }
        trigger.take_pending();
        perform_update_check(runtime, updater, &current_version).await;
        // Triggers that arrive while a check is already running are coalesced
        // into that check; a request after this point wakes the interval wait.
        trigger.take_pending();
        if wait_for_update_or_shutdown(trigger.as_ref(), &mut shutdown, interval).await
            == UpdateWait::Shutdown
        {
            break;
        }
    }
}

async fn perform_update_check(
    runtime: &AgentRuntime,
    updater: &UpdateClient,
    current_version: &Version,
) {
    let state_dir = runtime.config.state_dir();
    let report = updater.check_and_stage(current_version, &state_dir).await;
    if let Some(err) = &report.error {
        tracing::warn!(
            event = "update.check_failed",
            source = %report.source,
            current_version = %report.current_version,
            latest_version = ?report.latest_version,
            error = %err,
            "update check failed; heartbeat/sync continue"
        );
    }
    if !report.update_available {
        return;
    }
    let Some(staged_path) = report.staged_path.as_deref() else {
        return;
    };

    #[cfg(windows)]
    {
        let Some(restarter) = runtime.restarter.as_ref() else {
            tracing::warn!(
                event = "update.restarter_missing",
                staged_path = %staged_path,
                "update staged but no service restarter is configured; leaving running version untouched"
            );
            return;
        };
        let current_exe = match std::env::current_exe() {
            Ok(path) => path,
            Err(err) => {
                tracing::error!(
                    event = "update.current_exe_unavailable",
                    error = %err,
                    staged_path = %staged_path,
                    "cannot locate current executable for update apply; heartbeat/sync continue"
                );
                return;
            }
        };
        match ggclient_updater::apply_staged_update(
            std::path::Path::new(staged_path),
            &current_exe,
            current_version,
            restarter.as_ref(),
        )
        .await
        {
            Ok(_) => tracing::info!(
                event = "update.applied",
                latest_version = ?report.latest_version,
                staged_path = %staged_path,
                "update swapped into place and agent service restart requested"
            ),
            Err(err) => tracing::error!(
                event = "update.apply_failed",
                error = %err,
                latest_version = ?report.latest_version,
                staged_path = %staged_path,
                "automatic update apply failed; heartbeat/sync continue"
            ),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = &runtime.restarter;
        tracing::info!(
            event = "update.restart_windows_only",
            source = %report.source,
            latest_version = ?report.latest_version,
            staged_path = %staged_path,
            "update staged; swap/restart is Windows-only and was skipped on this platform"
        );
    }
}

/// Runs heartbeat, sync and update loops concurrently until shutdown is
/// requested. The update loop is isolated: its failures never cancel the
/// heartbeat/sync loops.
pub async fn run_agent(runtime: AgentRuntime, shutdown: ShutdownSignal) {
    let heartbeat_runtime = runtime.clone();
    let sync_runtime = runtime.clone();
    let update_runtime = runtime;
    tokio::join!(
        run_heartbeat_loop(&heartbeat_runtime, shutdown.clone()),
        run_sync_loop(&sync_runtime, shutdown.clone()),
        run_update_loop(&update_runtime, shutdown)
    );
}
