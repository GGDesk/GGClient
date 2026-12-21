//! Portable lockdown / audited maintenance state machine.
//!
//! OS-specific work lives behind [`LockdownController`]. This module owns the
//! persisted state transitions, the async maintenance worker (so kiosk
//! responses are sent before the OS logoff), the ~5s expiry tick and startup
//! reconciliation. All of it is exercised on Linux with fake clocks,
//! controllers and API clients.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use ggclient_agent_storage::{LockdownRecord, StorageError};
use ggclient_api::{
    ApiError, DeviceApi, MaintenanceEventRequest, StaffUnlockRequest, StaffUnlockResponse,
    SuperadminUnlockRequest,
};
use ggclient_ipc::{
    EndMaintenanceResult, GetLockdownStatusResult, IpcError, StaffLockResult, StaffUnlockParams,
    StaffUnlockResult, SuperadminUnlockParams,
};
use serde_json::json;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::time::{iso, parse_iso, Clock};
use crate::{lock_store, SharedStore};

pub const LOCKDOWN_STATE_INACTIVE: &str = "inactive";
pub const LOCKDOWN_STATE_INSTALLED: &str = "installed";
pub const LOCKDOWN_STATE_NEEDS_REBOOT: &str = "needs_reboot";
pub const LOCKDOWN_STATE_ERROR: &str = "error";

pub const MAINTENANCE_STATE_IDLE: &str = "idle";
pub const MAINTENANCE_STATE_AUTHORIZED: &str = "authorized";
pub const MAINTENANCE_STATE_ACTIVE: &str = "active";
pub const MAINTENANCE_STATE_RELOCKING: &str = "relocking";

pub const DEFAULT_KIOSK_USER: &str = "GGKiosk";
pub const MAINTENANCE_TICK_INTERVAL: Duration = Duration::from_secs(5);

/// Typed lockdown failures mapped to stable IPC codes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LockdownError {
    #[error("lockdown is only supported on Windows")]
    UnsupportedPlatform,
    #[error("unsupported Windows edition: {0}")]
    UnsupportedEdition(String),
    #[error("invalid kiosk executable: {0}")]
    InvalidKioskExe(String),
    #[error("lockdown operation failed: {0}")]
    Message(String),
}

impl LockdownError {
    pub fn code(&self) -> &'static str {
        match self {
            LockdownError::UnsupportedPlatform => "unsupported_platform",
            LockdownError::UnsupportedEdition(_) => "unsupported_edition",
            LockdownError::InvalidKioskExe(_) => "invalid_kiosk_exe",
            LockdownError::Message(_) => "lockdown_error",
        }
    }

    pub fn to_ipc(&self) -> IpcError {
        IpcError::new(self.code(), self.to_string())
    }
}

impl From<LockdownError> for IpcError {
    fn from(value: LockdownError) -> Self {
        value.to_ipc()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyLockdownSpec {
    pub kiosk_exe: String,
    pub maintenance_duration_s: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyLockdownOutcome {
    pub state: String,
    pub reboot_required: bool,
    pub kiosk_user: String,
    pub kiosk_sid: String,
    pub actions: Vec<String>,
    pub policy_snapshot_json: Option<String>,
    pub keyboard_filter_snapshot_json: Option<String>,
    pub keyboard_filter_pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveLockdownOutcome {
    pub actions: Vec<String>,
    pub reboot_required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DetectionReport {
    pub supported_platform: bool,
    pub edition: Option<String>,
    pub keyboard_filter_enabled: Option<bool>,
    pub status_text: String,
}

/// OS boundary used by the lockdown state machine. The Windows implementation
/// is in `ggclient-platform-windows`; non-Windows builds use an explicit
/// unsupported implementation.
#[async_trait]
pub trait LockdownController: Send + Sync {
    async fn apply(&self, spec: &ApplyLockdownSpec) -> Result<ApplyLockdownOutcome, LockdownError>;
    async fn remove(
        &self,
        policy_snapshot_json: Option<&str>,
        keyboard_filter_snapshot_json: Option<&str>,
    ) -> Result<RemoveLockdownOutcome, LockdownError>;
    /// Disables Winlogon autologon and logs off kiosk sessions so the staff
    /// member can sign in after the IPC response has been sent.
    async fn enter_maintenance(&self) -> Result<Vec<String>, LockdownError>;
    /// Restores kiosk autologon, logs off non-kiosk sessions and schedules one
    /// reboot.
    async fn relock(&self) -> Result<Vec<String>, LockdownError>;
    /// Startup reconciliation: re-applies pending keyboard filter rules and
    /// verifies lockdown policy. `keyboard_filter_pending` is true when the
    /// previous apply could not reach the WEKF WMI class yet.
    async fn reconcile_startup(
        &self,
        keyboard_filter_pending: bool,
        keyboard_filter_snapshot_json: Option<&str>,
    ) -> Result<Vec<String>, LockdownError>;
    async fn detect(&self) -> Result<DetectionReport, LockdownError>;
}

pub fn storage_error(err: StorageError) -> IpcError {
    tracing::error!(error = %err, "local state unavailable for lockdown request");
    IpcError::agent_not_ready("local state unavailable")
}

fn journal(store: &SharedStore, event: &str, entity_id: Option<&str>, details: &serde_json::Value) {
    let mut guard = lock_store(store);
    if let Err(err) = guard.journal(event, entity_id, details) {
        tracing::warn!(error = %err, event, "failed to persist lockdown journal entry");
    }
}

fn read_record(store: &SharedStore) -> Result<Option<LockdownRecord>, IpcError> {
    let guard = lock_store(store);
    guard.lockdown_state().map_err(storage_error)
}

fn save_record(store: &SharedStore, record: &LockdownRecord) -> Result<(), IpcError> {
    let mut guard = lock_store(store);
    guard.save_lockdown_state(record).map_err(storage_error)
}

pub fn map_api_error(err: &ApiError) -> IpcError {
    match err {
        ApiError::Unauthorized { .. } => {
            IpcError::new("invalid_credentials", "Invalid email or password")
        }
        ApiError::Forbidden { .. } => IpcError::new(
            "forbidden",
            "This staff member cannot unlock kiosk maintenance",
        ),
        ApiError::RateLimited { .. } => IpcError::new(
            "rate_limited",
            "Too many attempts. Try again in a little while.",
        ),
        ApiError::Validation { .. } => IpcError::new(
            "invalid_request",
            "The API rejected the maintenance request",
        ),
        _ => IpcError::new(
            "api_unreachable",
            "The GGDesk API could not be reached. Try again.",
        ),
    }
}

/// Maps API failures for super admin unlocks. The API returns a generic 401
/// for wrong or unconfigured passwords; it is surfaced with the same stable
/// `invalid_credentials` code as staff unlocks but super-admin-specific copy.
pub fn map_superadmin_api_error(err: &ApiError) -> IpcError {
    match err {
        ApiError::Unauthorized { .. } => {
            IpcError::new("invalid_credentials", "Incorrect super admin password.")
        }
        ApiError::Forbidden { .. } => IpcError::new(
            "forbidden",
            "Super admin access is not allowed for this station",
        ),
        _ => map_api_error(err),
    }
}

async fn report_event(
    api: Option<&dyn DeviceApi>,
    event: &str,
    authorization_id: &str,
    detail: Option<&str>,
) {
    let Some(api) = api else { return };
    let Ok(authorization_id) = Uuid::parse_str(authorization_id) else {
        return;
    };
    let request = MaintenanceEventRequest {
        event: event.to_string(),
        authorization_id,
        detail: detail.map(|d| d.chars().take(200).collect::<String>()),
    };
    if let Err(err) = api.maintenance_event(request).await {
        tracing::warn!(
            error = %err,
            event,
            "failed to report maintenance event to API"
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelockReason {
    Manual,
    Expired,
}

impl RelockReason {
    fn journal_event(self) -> &'static str {
        match self {
            RelockReason::Manual => "maintenance.relocked",
            RelockReason::Expired => "maintenance.expired",
        }
    }
    fn api_event(self) -> &'static str {
        match self {
            RelockReason::Manual => "relocked",
            RelockReason::Expired => "expired",
        }
    }
    fn detail(self) -> &'static str {
        match self {
            RelockReason::Manual => "manual",
            RelockReason::Expired => "expired",
        }
    }
}

enum MaintenanceCommand {
    EnterMaintenance {
        authorization_id: String,
    },
    Relock {
        authorization_id: Option<String>,
        reason: RelockReason,
    },
}

/// Cloneable handle used by IPC handlers to schedule asynchronous maintenance
/// side effects after returning their response.
#[derive(Clone)]
pub struct MaintenanceRuntime {
    store: SharedStore,
    clock: Arc<dyn Clock>,
    controller: Arc<dyn LockdownController>,
    api: Option<Arc<dyn DeviceApi>>,
    tx: mpsc::UnboundedSender<MaintenanceCommand>,
}

impl MaintenanceRuntime {
    pub fn new(
        store: SharedStore,
        clock: Arc<dyn Clock>,
        controller: Arc<dyn LockdownController>,
        api: Option<Arc<dyn DeviceApi>>,
    ) -> (Self, MaintenanceWorker) {
        let (tx, rx) = mpsc::unbounded_channel();
        let worker = MaintenanceWorker {
            rx,
            store: store.clone(),
            clock: clock.clone(),
            controller: controller.clone(),
            api: api.clone(),
        };
        let runtime = Self {
            store,
            clock,
            controller,
            api,
            tx,
        };
        (runtime, worker)
    }

    pub fn store(&self) -> &SharedStore {
        &self.store
    }

    pub fn controller(&self) -> &Arc<dyn LockdownController> {
        &self.controller
    }

    pub fn api(&self) -> Option<&Arc<dyn DeviceApi>> {
        self.api.as_ref()
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    pub fn schedule_enter(&self, authorization_id: &str) -> bool {
        self.tx
            .send(MaintenanceCommand::EnterMaintenance {
                authorization_id: authorization_id.to_string(),
            })
            .is_ok()
    }

    pub fn schedule_relock(&self, authorization_id: Option<&str>, reason: RelockReason) -> bool {
        self.tx
            .send(MaintenanceCommand::Relock {
                authorization_id: authorization_id.map(ToString::to_string),
                reason,
            })
            .is_ok()
    }
}

/// Background consumer for scheduled maintenance commands.
pub struct MaintenanceWorker {
    rx: mpsc::UnboundedReceiver<MaintenanceCommand>,
    store: SharedStore,
    clock: Arc<dyn Clock>,
    controller: Arc<dyn LockdownController>,
    api: Option<Arc<dyn DeviceApi>>,
}

impl MaintenanceWorker {
    pub async fn run(mut self, mut shutdown: ggclient_ipc::ShutdownSignal) {
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                cmd = self.rx.recv() => {
                    let Some(cmd) = cmd else { break };
                    self.handle(cmd).await;
                }
            }
        }
    }

    async fn handle(&mut self, cmd: MaintenanceCommand) {
        match cmd {
            MaintenanceCommand::EnterMaintenance { authorization_id } => {
                let Some(record) = load_worker_record(&self.store, self.clock.as_ref()) else {
                    return;
                };
                if record.maintenance_state != MAINTENANCE_STATE_AUTHORIZED
                    || record.maintenance_authorization_id.as_deref() != Some(&authorization_id)
                {
                    return;
                }
                match self.controller.enter_maintenance().await {
                    Ok(actions) => {
                        let mut rec = match load_worker_record(&self.store, self.clock.as_ref()) {
                            Some(rec) => rec,
                            None => return,
                        };
                        if rec.maintenance_authorization_id.as_deref() != Some(&authorization_id) {
                            return;
                        }
                        rec.maintenance_state = MAINTENANCE_STATE_ACTIVE.to_string();
                        rec.last_error = None;
                        rec.updated_at = iso(self.clock.now());
                        save_worker_record(&self.store, &rec);
                        journal(
                            &self.store,
                            "maintenance.started",
                            Some(&authorization_id),
                            &json!({
                                "authorization_id": authorization_id,
                                "staff_name": rec.maintenance_staff_name,
                                "expires_at": rec.maintenance_expires_at,
                                "actions": actions,
                            }),
                        );
                        report_event(
                            self.api.as_deref(),
                            "started",
                            &authorization_id,
                            Some("started"),
                        )
                        .await;
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to enter maintenance mode");
                        journal(
                            &self.store,
                            "maintenance.failed",
                            Some(&authorization_id),
                            &json!({
                                "authorization_id": authorization_id,
                                "category": err.code(),
                            }),
                        );
                        let mut rec = match load_worker_record(&self.store, self.clock.as_ref()) {
                            Some(rec) => rec,
                            None => return,
                        };
                        if rec.maintenance_authorization_id.as_deref() == Some(&authorization_id) {
                            rec.clear_maintenance();
                            rec.last_error = Some(err.to_string());
                            rec.updated_at = iso(self.clock.now());
                            save_worker_record(&self.store, &rec);
                        }
                    }
                }
            }
            MaintenanceCommand::Relock {
                authorization_id,
                reason,
            } => {
                let Some(record) = load_worker_record(&self.store, self.clock.as_ref()) else {
                    return;
                };
                if record.maintenance_state != MAINTENANCE_STATE_RELOCKING {
                    return;
                }
                if let (Some(expected), Some(actual)) = (
                    authorization_id.as_deref(),
                    record.maintenance_authorization_id.as_deref(),
                ) {
                    if expected != actual {
                        return;
                    }
                }
                let auth = record
                    .maintenance_authorization_id
                    .clone()
                    .or_else(|| authorization_id.clone());
                finish_relock(
                    &self.store,
                    self.clock.as_ref(),
                    self.controller.as_ref(),
                    self.api.as_deref(),
                    reason,
                    auth.as_deref(),
                )
                .await;
            }
        }
    }
}

fn load_worker_record(store: &SharedStore, clock: &dyn Clock) -> Option<LockdownRecord> {
    let guard = lock_store(store);
    match guard.lockdown_state() {
        Ok(rec) => rec,
        Err(err) => {
            tracing::error!(error = %err, "failed to read lockdown state");
            let _ = clock.now();
            None
        }
    }
}

fn save_worker_record(store: &SharedStore, rec: &LockdownRecord) {
    let mut guard = lock_store(store);
    if let Err(err) = guard.save_lockdown_state(rec) {
        tracing::error!(error = %err, "failed to persist lockdown state");
    }
}

async fn finish_relock(
    store: &SharedStore,
    clock: &dyn Clock,
    controller: &dyn LockdownController,
    api: Option<&dyn DeviceApi>,
    reason: RelockReason,
    authorization_id: Option<&str>,
) {
    let auth_string = authorization_id.map(ToString::to_string);
    journal(
        store,
        reason.journal_event(),
        authorization_id,
        &json!({
            "authorization_id": authorization_id,
            "reason": reason.detail(),
        }),
    );
    if let Some(auth) = authorization_id {
        report_event(api, reason.api_event(), auth, Some(reason.detail())).await;
    }
    let now = iso(clock.now());
    match controller.relock().await {
        Ok(actions) => {
            let mut rec =
                load_worker_record(store, clock).unwrap_or_else(|| LockdownRecord::inactive(&now));
            rec.clear_maintenance();
            rec.last_error = None;
            rec.last_applied_at = Some(now.clone());
            rec.last_applied_actions_json = serde_json::to_string(&actions).ok();
            rec.updated_at = now;
            save_worker_record(store, &rec);
        }
        Err(err) => {
            tracing::error!(error = %err, "failed to relock kiosk");
            // Clear the marker even on failure so a reboot loop cannot start.
            let mut rec =
                load_worker_record(store, clock).unwrap_or_else(|| LockdownRecord::inactive(&now));
            rec.clear_maintenance();
            rec.last_error = Some(err.to_string());
            rec.updated_at = now;
            save_worker_record(store, &rec);
            journal(
                store,
                "maintenance.failed",
                auth_string.as_deref(),
                &json!({
                    "authorization_id": auth_string,
                    "category": err.code(),
                    "phase": reason.detail(),
                }),
            );
        }
    }
}

/// Public helper used by the periodic expiry loop and tests: relocks once when
/// an authorized/active maintenance window has expired.
pub async fn maintenance_tick(
    store: &SharedStore,
    clock: &dyn Clock,
    controller: &dyn LockdownController,
    api: Option<&dyn DeviceApi>,
) -> bool {
    let record = {
        let guard = lock_store(store);
        match guard.lockdown_state() {
            Ok(Some(rec)) => rec,
            Ok(None) => return false,
            Err(err) => {
                tracing::error!(error = %err, "failed to read lockdown state for expiry tick");
                return false;
            }
        }
    };
    if !matches!(
        record.maintenance_state.as_str(),
        MAINTENANCE_STATE_AUTHORIZED | MAINTENANCE_STATE_ACTIVE
    ) {
        return false;
    }
    let now = clock.now();
    let expires = record.maintenance_expires_at.as_deref().and_then(parse_iso);
    let expired = match expires {
        Some(exp) => now >= exp,
        None => true,
    };
    if !expired {
        return false;
    }
    let auth = record.maintenance_authorization_id.clone();
    // Mark relocking synchronously so a concurrent tick cannot double-fire.
    {
        let mut rec = record.clone();
        rec.maintenance_state = MAINTENANCE_STATE_RELOCKING.to_string();
        rec.updated_at = iso(now);
        let mut guard = lock_store(store);
        if let Err(err) = guard.save_lockdown_state(&rec) {
            tracing::error!(error = %err, "failed to persist relocking state");
            return false;
        }
    }
    finish_relock(
        store,
        clock,
        controller,
        api,
        RelockReason::Expired,
        auth.as_deref(),
    )
    .await;
    true
}

/// ~5s expiry loop. Only active when maintenance has been entered; cheap store
/// read otherwise.
pub async fn run_maintenance_loop(
    runtime: MaintenanceRuntime,
    mut shutdown: ggclient_ipc::ShutdownSignal,
) {
    loop {
        tokio::select! {
            _ = tokio::time::sleep(MAINTENANCE_TICK_INTERVAL) => {
                let _ = maintenance_tick(
                    &runtime.store,
                    runtime.clock.as_ref(),
                    runtime.controller.as_ref(),
                    runtime.api.as_deref(),
                ).await;
            }
            _ = shutdown.cancelled() => break,
        }
    }
}

fn error_code(code: &str, message: &str) -> IpcError {
    IpcError::new(code, message)
}

/// Shared pre-flight for staff and super admin unlocks: locking down state
/// must be installed and idle before any API call is made.
fn prepare_unlock(runtime: &MaintenanceRuntime) -> Result<u32, IpcError> {
    let record = read_record(&runtime.store)?.ok_or_else(|| {
        error_code(
            "lockdown_not_installed",
            "Kiosk lockdown is not installed on this PC",
        )
    })?;
    if !record.installed || record.lockdown_state == LOCKDOWN_STATE_INACTIVE {
        return Err(error_code(
            "lockdown_not_installed",
            "Kiosk lockdown is not installed on this PC",
        ));
    }
    if record.maintenance_state != MAINTENANCE_STATE_IDLE {
        return Err(error_code(
            "maintenance_active",
            "Maintenance mode is already active or being relocked",
        ));
    }
    if matches!(
        record.lockdown_state.as_str(),
        "error" | "unsupported_platform" | "non_windows"
    ) {
        return Err(error_code(
            "lockdown_not_installed",
            "Kiosk lockdown is not installed on this PC",
        ));
    }
    Ok(record.maintenance_duration_s.unwrap_or(900))
}

fn journal_unlock_denied(
    runtime: &MaintenanceRuntime,
    authorization_id: Option<&str>,
    category: &str,
) {
    journal(
        &runtime.store,
        "maintenance.denied",
        authorization_id,
        &json!({"category": category}),
    );
}

/// Applies an authorized API response to the persisted maintenance state,
/// schedules the async enter-maintenance side effect and builds the kiosk
/// result. Never persists secrets.
fn apply_unlock_response(
    runtime: &MaintenanceRuntime,
    response: StaffUnlockResponse,
    reason: Option<&str>,
) -> Result<StaffUnlockResult, IpcError> {
    let now = runtime.clock.now();
    let started_at = iso(now);
    let updated_at = started_at.clone();
    // Re-check state after the await to avoid two concurrent windows.
    let mut rec = read_record(&runtime.store)?
        .ok_or_else(|| error_code("lockdown_not_installed", "Kiosk lockdown is not installed"))?;
    if rec.maintenance_state != MAINTENANCE_STATE_IDLE {
        journal_unlock_denied(
            runtime,
            Some(&response.authorization_id.to_string()),
            "maintenance_active",
        );
        return Err(error_code(
            "maintenance_active",
            "Maintenance mode is already active",
        ));
    }
    rec.maintenance_state = MAINTENANCE_STATE_AUTHORIZED.to_string();
    rec.maintenance_authorization_id = Some(response.authorization_id.to_string());
    rec.maintenance_staff_user_id = response.staff_user_id.map(|id| id.to_string());
    rec.maintenance_staff_name = Some(response.staff_name.clone());
    rec.maintenance_expires_at = Some(response.expires_at.clone());
    rec.maintenance_started_at = Some(started_at);
    rec.maintenance_reason = reason
        .map(|r| r.trim().chars().take(200).collect::<String>())
        .filter(|r| !r.is_empty());
    rec.last_error = None;
    rec.updated_at = updated_at;
    save_record(&runtime.store, &rec)?;
    journal(
        &runtime.store,
        "maintenance.unlock_requested",
        Some(&response.authorization_id.to_string()),
        &json!({
            "authorization_id": response.authorization_id.to_string(),
            "staff_name": response.staff_name,
            "expires_at": response.expires_at,
            "duration_s": response.duration_s,
        }),
    );
    runtime.schedule_enter(&response.authorization_id.to_string());
    Ok(StaffUnlockResult {
        authorization_id: response.authorization_id.to_string(),
        staff_name: response.staff_name,
        expires_at: response.expires_at,
        duration_s: response.duration_s,
        state: "maintenance_pending".to_string(),
    })
}

/// Authorizes a staff maintenance window via the API and schedules the async
/// enter-maintenance side effect. The returned result is sent to the kiosk
/// before the OS logoff runs.
pub async fn begin_staff_unlock(
    runtime: &MaintenanceRuntime,
    params: &StaffUnlockParams,
) -> Result<StaffUnlockResult, IpcError> {
    params.validate()?;
    let duration_s = prepare_unlock(runtime)?;
    let Some(api) = runtime.api.as_ref() else {
        journal_unlock_denied(runtime, None, "api_unreachable");
        return Err(error_code(
            "api_unreachable",
            "The GGDesk API is unavailable. Try again.",
        ));
    };
    let request = StaffUnlockRequest {
        email: params.email.trim().to_string(),
        password: params.password.clone(),
        reason: params.reason.clone(),
        duration_s,
    };
    let response = match api.staff_unlock(request).await {
        Ok(resp) => resp,
        Err(err) => {
            let mapped = map_api_error(&err);
            journal_unlock_denied(runtime, None, &mapped.code);
            return Err(mapped);
        }
    };
    apply_unlock_response(runtime, response, params.reason.as_deref())
}

/// Authorizes a maintenance window with the tenant's Panel-managed super admin
/// password. Mirrors [`begin_staff_unlock`] but never sends or journals the
/// password anywhere except the one API request.
pub async fn begin_superadmin_unlock(
    runtime: &MaintenanceRuntime,
    params: &SuperadminUnlockParams,
) -> Result<StaffUnlockResult, IpcError> {
    params.validate()?;
    let duration_s = prepare_unlock(runtime)?;
    let Some(api) = runtime.api.as_ref() else {
        journal_unlock_denied(runtime, None, "api_unreachable");
        return Err(error_code(
            "api_unreachable",
            "The GGDesk API is unavailable. Try again.",
        ));
    };
    let request = SuperadminUnlockRequest {
        password: params.password.clone(),
        duration_s,
    };
    let response = match api.superadmin_unlock(request).await {
        Ok(resp) => resp,
        Err(err) => {
            let mapped = map_superadmin_api_error(&err);
            journal_unlock_denied(runtime, None, &mapped.code);
            return Err(mapped);
        }
    };
    // The maintenance overlay always identifies this unlock as "Super admin".
    let mut response = response;
    response.staff_name = "Super admin".to_string();
    apply_unlock_response(runtime, response, None)
}

/// Manual kiosk relock request: requires authorized/active maintenance.
pub fn begin_staff_lock(runtime: &MaintenanceRuntime) -> Result<StaffLockResult, IpcError> {
    let now = iso(runtime.clock.now());
    let mut rec = read_record(&runtime.store)?.ok_or_else(|| {
        error_code(
            "lockdown_not_installed",
            "Kiosk lockdown is not installed on this PC",
        )
    })?;
    if !rec.installed {
        return Err(error_code(
            "lockdown_not_installed",
            "Kiosk lockdown is not installed on this PC",
        ));
    }
    match rec.maintenance_state.as_str() {
        MAINTENANCE_STATE_AUTHORIZED | MAINTENANCE_STATE_ACTIVE => {
            let auth = rec.maintenance_authorization_id.clone();
            rec.maintenance_state = MAINTENANCE_STATE_RELOCKING.to_string();
            rec.updated_at = now;
            save_record(&runtime.store, &rec)?;
            runtime.schedule_relock(auth.as_deref(), RelockReason::Manual);
            Ok(StaffLockResult {
                state: "relocking".to_string(),
            })
        }
        MAINTENANCE_STATE_RELOCKING => Ok(StaffLockResult {
            state: "relocking".to_string(),
        }),
        _ => Err(error_code(
            "no_active_maintenance",
            "No maintenance window is active",
        )),
    }
}

/// Admin `end_maintenance`: same transition as staff_lock, idempotent while
/// already relocking, and `no_active_maintenance` when idle.
pub fn begin_end_maintenance(
    runtime: &MaintenanceRuntime,
) -> Result<EndMaintenanceResult, IpcError> {
    let result = begin_staff_lock(runtime)?;
    Ok(EndMaintenanceResult {
        state: result.state,
    })
}

/// Kiosk-visible lockdown status derived from the persisted record.
pub fn lockdown_status_for_kiosk(store: &SharedStore) -> Result<GetLockdownStatusResult, IpcError> {
    let record = read_record(store)?;
    Ok(match record {
        Some(rec) => GetLockdownStatusResult {
            lockdown_state: rec.lockdown_state,
            maintenance_state: rec.maintenance_state,
            maintenance_expires_at: rec.maintenance_expires_at,
            kiosk_user: rec.kiosk_user,
        },
        None => GetLockdownStatusResult {
            lockdown_state: LOCKDOWN_STATE_INACTIVE.to_string(),
            maintenance_state: MAINTENANCE_STATE_IDLE.to_string(),
            maintenance_expires_at: None,
            kiosk_user: None,
        },
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupReport {
    pub actions: Vec<String>,
    pub expired_relocked: bool,
    pub maintenance_kept_active: bool,
}

/// Startup reconciliation. Runs once when the service starts:
/// - valid unexpired maintenance keeps AutoAdminLogon off;
/// - expired maintenance clears its marker BEFORE rebooting so the next boot
///   sees idle and does not reboot again;
/// - relocking left over from a crash clears the marker before one reboot;
/// - pending keyboard filter rules are re-applied.
pub async fn reconcile_startup(
    store: &SharedStore,
    clock: &dyn Clock,
    controller: &dyn LockdownController,
    api: Option<&dyn DeviceApi>,
) -> Result<StartupReport, LockdownError> {
    let mut report = StartupReport::default();
    let record = {
        let guard = lock_store(store);
        match guard.lockdown_state() {
            Ok(Some(rec)) => rec,
            Ok(None) => return Ok(report),
            Err(_) => return Ok(report),
        }
    };
    if !record.installed && record.lockdown_state == LOCKDOWN_STATE_INACTIVE {
        return Ok(report);
    }
    let now: DateTime<Utc> = clock.now();
    match record.maintenance_state.as_str() {
        MAINTENANCE_STATE_AUTHORIZED | MAINTENANCE_STATE_ACTIVE => {
            let expires = record.maintenance_expires_at.as_deref().and_then(parse_iso);
            let valid = expires.is_some_and(|exp| exp > now);
            let auth = record.maintenance_authorization_id.clone();
            if valid {
                match controller.enter_maintenance().await {
                    Ok(actions) => {
                        let mut rec = record.clone();
                        rec.maintenance_state = MAINTENANCE_STATE_ACTIVE.to_string();
                        rec.last_error = None;
                        rec.updated_at = iso(now);
                        {
                            let mut guard = lock_store(store);
                            let _ = guard.save_lockdown_state(&rec);
                        }
                        journal(
                            store,
                            "maintenance.started",
                            auth.as_deref(),
                            &json!({
                                "authorization_id": auth,
                                "source": "startup",
                                "actions": actions,
                            }),
                        );
                        if let Some(a) = auth.as_deref() {
                            report_event(api, "started", a, Some("startup")).await;
                        }
                        report.maintenance_kept_active = true;
                        report.actions.extend(actions);
                    }
                    Err(err) => {
                        journal(
                            store,
                            "maintenance.failed",
                            auth.as_deref(),
                            &json!({"authorization_id": auth, "category": err.code(), "phase": "startup"}),
                        );
                        let mut rec = record.clone();
                        rec.last_error = Some(err.to_string());
                        rec.updated_at = iso(now);
                        let mut guard = lock_store(store);
                        let _ = guard.save_lockdown_state(&rec);
                    }
                }
            } else {
                // Clear the marker BEFORE scheduling the reboot (no boot loop).
                {
                    let mut rec = record.clone();
                    rec.clear_maintenance();
                    rec.updated_at = iso(now);
                    let mut guard = lock_store(store);
                    let _ = guard.save_lockdown_state(&rec);
                }
                journal(
                    store,
                    "maintenance.expired",
                    auth.as_deref(),
                    &json!({"authorization_id": auth, "reason": "expired_at_startup"}),
                );
                if let Some(a) = auth.as_deref() {
                    report_event(api, "expired", a, Some("expired_at_startup")).await;
                }
                match controller.relock().await {
                    Ok(actions) => {
                        let mut rec = load_worker_record(store, clock)
                            .unwrap_or_else(|| LockdownRecord::inactive(&iso(now)));
                        rec.last_error = None;
                        rec.last_applied_at = Some(iso(now));
                        rec.last_applied_actions_json = serde_json::to_string(&actions).ok();
                        rec.updated_at = iso(now);
                        let mut guard = lock_store(store);
                        let _ = guard.save_lockdown_state(&rec);
                        drop(guard);
                        report.actions.extend(actions);
                        report.expired_relocked = true;
                    }
                    Err(err) => {
                        journal(
                            store,
                            "maintenance.failed",
                            auth.as_deref(),
                            &json!({"authorization_id": auth, "category": err.code(), "phase": "expired"}),
                        );
                        let mut rec = load_worker_record(store, clock)
                            .unwrap_or_else(|| LockdownRecord::inactive(&iso(now)));
                        rec.last_error = Some(err.to_string());
                        rec.updated_at = iso(now);
                        let mut guard = lock_store(store);
                        let _ = guard.save_lockdown_state(&rec);
                    }
                }
                return Ok(report);
            }
        }
        MAINTENANCE_STATE_RELOCKING => {
            let auth = record.maintenance_authorization_id.clone();
            {
                let mut rec = record.clone();
                rec.clear_maintenance();
                rec.updated_at = iso(now);
                let mut guard = lock_store(store);
                let _ = guard.save_lockdown_state(&rec);
            }
            journal(
                store,
                "maintenance.relocked",
                auth.as_deref(),
                &json!({"authorization_id": auth, "reason": "interrupted_relock"}),
            );
            if let Some(a) = auth.as_deref() {
                report_event(api, "relocked", a, Some("startup_recovery")).await;
            }
            match controller.relock().await {
                Ok(actions) => {
                    let mut rec = load_worker_record(store, clock)
                        .unwrap_or_else(|| LockdownRecord::inactive(&iso(now)));
                    rec.last_error = None;
                    rec.last_applied_at = Some(iso(now));
                    rec.last_applied_actions_json = serde_json::to_string(&actions).ok();
                    rec.updated_at = iso(now);
                    let mut guard = lock_store(store);
                    let _ = guard.save_lockdown_state(&rec);
                    drop(guard);
                    report.actions.extend(actions);
                }
                Err(err) => {
                    let mut rec = load_worker_record(store, clock)
                        .unwrap_or_else(|| LockdownRecord::inactive(&iso(now)));
                    rec.last_error = Some(err.to_string());
                    rec.updated_at = iso(now);
                    let mut guard = lock_store(store);
                    let _ = guard.save_lockdown_state(&rec);
                }
            }
            return Ok(report);
        }
        _ => {}
    }

    // Idle (or after keeping valid maintenance active): reconcile pending
    // keyboard filter rules / lockdown policy.
    let pending = {
        let guard = lock_store(store);
        guard
            .lockdown_state()
            .ok()
            .flatten()
            .map(|r| r.keyboard_filter_pending)
            .unwrap_or(false)
    };
    let snapshot = {
        let guard = lock_store(store);
        guard
            .lockdown_state()
            .ok()
            .flatten()
            .and_then(|r| r.keyboard_filter_snapshot_json)
    };
    match controller
        .reconcile_startup(pending, snapshot.as_deref())
        .await
    {
        Ok(actions) => {
            report.actions.extend(actions);
            if pending {
                let mut guard = lock_store(store);
                if let Ok(Some(mut rec)) = guard.lockdown_state() {
                    rec.keyboard_filter_pending = false;
                    rec.updated_at = iso(now);
                    let _ = guard.save_lockdown_state(&rec);
                }
                drop(guard);
                journal(
                    store,
                    "lockdown.keyboard_filter_reapplied",
                    None,
                    &json!({"action_count": report.actions.len()}),
                );
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "startup lockdown reconciliation failed");
            report
                .actions
                .push(format!("reconcile_failed:{}", err.code()));
        }
    }
    Ok(report)
}

/// Admin `lockdown_apply`: validates, calls the OS controller, persists the
/// lockdown state + snapshots (schema v2) and journals the action list.
pub async fn apply_lockdown(
    store: &SharedStore,
    clock: &dyn Clock,
    controller: &dyn LockdownController,
    params: &ggclient_ipc::LockdownApplyParams,
) -> Result<ggclient_ipc::LockdownApplyResult, IpcError> {
    params.validate()?;
    let existing = read_record(store)?;
    if let Some(rec) = existing.as_ref() {
        if rec.maintenance_state != MAINTENANCE_STATE_IDLE {
            return Err(error_code(
                "maintenance_active",
                "End active maintenance before changing kiosk lockdown",
            ));
        }
    }
    let spec = ApplyLockdownSpec {
        kiosk_exe: params.kiosk_exe.clone(),
        maintenance_duration_s: params.maintenance_duration_s,
    };
    let outcome = match controller.apply(&spec).await {
        Ok(outcome) => outcome,
        Err(err) => {
            tracing::warn!(error = %err, "lockdown apply failed");
            let mut rec = existing.unwrap_or_else(|| LockdownRecord::inactive(&iso(clock.now())));
            rec.lockdown_state = LOCKDOWN_STATE_ERROR.to_string();
            rec.last_error = Some(err.to_string());
            rec.updated_at = iso(clock.now());
            let _ = save_record(store, &rec);
            journal(
                store,
                "lockdown.apply_failed",
                None,
                &json!({"category": err.code()}),
            );
            return Err(err.to_ipc());
        }
    };
    let now = iso(clock.now());
    let mut rec = existing.unwrap_or_else(|| LockdownRecord::inactive(&now));
    rec.installed = outcome.state != LOCKDOWN_STATE_INACTIVE;
    rec.lockdown_state = outcome.state.clone();
    rec.kiosk_user = Some(outcome.kiosk_user.clone());
    rec.kiosk_sid = Some(outcome.kiosk_sid.clone());
    rec.kiosk_exe = Some(params.kiosk_exe.clone());
    rec.maintenance_duration_s = Some(params.maintenance_duration_s);
    rec.policy_snapshot_json = outcome.policy_snapshot_json.clone();
    rec.keyboard_filter_snapshot_json = outcome.keyboard_filter_snapshot_json.clone();
    rec.reboot_required = outcome.reboot_required;
    rec.keyboard_filter_pending = outcome.keyboard_filter_pending;
    rec.clear_maintenance();
    rec.last_applied_at = Some(now.clone());
    rec.last_applied_actions_json = serde_json::to_string(&outcome.actions).ok();
    rec.last_error = None;
    rec.updated_at = now;
    save_record(store, &rec)?;
    journal(
        store,
        "lockdown.applied",
        None,
        &json!({
            "state": outcome.state,
            "reboot_required": outcome.reboot_required,
            "kiosk_user": outcome.kiosk_user,
            "maintenance_duration_s": params.maintenance_duration_s,
            "actions": outcome.actions,
            "keyboard_filter_pending": outcome.keyboard_filter_pending,
        }),
    );
    Ok(ggclient_ipc::LockdownApplyResult {
        state: outcome.state,
        reboot_required: outcome.reboot_required,
        kiosk_user: outcome.kiosk_user,
        kiosk_sid: outcome.kiosk_sid,
        kiosk_exe: params.kiosk_exe.clone(),
        maintenance_duration_s: params.maintenance_duration_s,
        actions: outcome.actions,
    })
}

/// Admin `lockdown_remove`: restores policy/keyboard filter snapshots and
/// clears the persisted lockdown state. Always reports `reboot_required`.
pub async fn remove_lockdown(
    store: &SharedStore,
    clock: &dyn Clock,
    controller: &dyn LockdownController,
) -> Result<ggclient_ipc::LockdownRemoveResult, IpcError> {
    let existing = read_record(store)?;
    let Some(rec) = existing else {
        return Err(error_code(
            "lockdown_not_installed",
            "Kiosk lockdown is not installed on this PC",
        ));
    };
    if !rec.installed || rec.lockdown_state == LOCKDOWN_STATE_INACTIVE {
        return Err(error_code(
            "lockdown_not_installed",
            "Kiosk lockdown is not installed on this PC",
        ));
    }
    let outcome = match controller
        .remove(
            rec.policy_snapshot_json.as_deref(),
            rec.keyboard_filter_snapshot_json.as_deref(),
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(err) => {
            tracing::warn!(error = %err, "lockdown remove failed");
            let mut rec = rec.clone();
            rec.last_error = Some(err.to_string());
            rec.updated_at = iso(clock.now());
            let _ = save_record(store, &rec);
            journal(
                store,
                "lockdown.remove_failed",
                None,
                &json!({"category": err.code()}),
            );
            return Err(err.to_ipc());
        }
    };
    let now = iso(clock.now());
    let mut next = LockdownRecord::inactive(&now);
    next.reboot_required = true;
    next.last_applied_at = Some(now);
    next.last_applied_actions_json = serde_json::to_string(&outcome.actions).ok();
    save_record(store, &next)?;
    journal(
        store,
        "lockdown.removed",
        None,
        &json!({"reboot_required": true, "actions": outcome.actions}),
    );
    Ok(ggclient_ipc::LockdownRemoveResult {
        state: LOCKDOWN_STATE_INACTIVE.to_string(),
        reboot_required: true,
        actions: outcome.actions,
    })
}

/// Admin-facing full lockdown status derived from the persisted record.
pub async fn admin_lockdown_status(
    store: &SharedStore,
    controller: &dyn LockdownController,
) -> Result<ggclient_ipc::LockdownStatusResult, IpcError> {
    let record = read_record(store)?;
    let platform = match controller.detect().await {
        Ok(report) => {
            if report.status_text.is_empty() {
                "windows".to_string()
            } else {
                report.status_text
            }
        }
        Err(LockdownError::UnsupportedPlatform) => "non_windows".to_string(),
        Err(_) => "unknown".to_string(),
    };
    Ok(match record {
        Some(rec) => ggclient_ipc::LockdownStatusResult {
            lockdown_state: rec.lockdown_state,
            reboot_required: rec.reboot_required,
            kiosk_user: rec.kiosk_user,
            kiosk_sid: rec.kiosk_sid,
            kiosk_exe: rec.kiosk_exe,
            maintenance_state: rec.maintenance_state,
            maintenance_expires_at: rec.maintenance_expires_at,
            maintenance_duration_s: rec.maintenance_duration_s,
            policy_snapshot_present: rec.policy_snapshot_json.is_some(),
            keyboard_filter_snapshot_present: rec.keyboard_filter_snapshot_json.is_some(),
            keyboard_filter_pending: rec.keyboard_filter_pending,
            last_applied_at: rec.last_applied_at,
            last_error: rec.last_error,
            platform,
        },
        None => ggclient_ipc::LockdownStatusResult {
            lockdown_state: LOCKDOWN_STATE_INACTIVE.to_string(),
            reboot_required: false,
            kiosk_user: None,
            kiosk_sid: None,
            kiosk_exe: None,
            maintenance_state: MAINTENANCE_STATE_IDLE.to_string(),
            maintenance_expires_at: None,
            maintenance_duration_s: None,
            policy_snapshot_present: false,
            keyboard_filter_snapshot_present: false,
            keyboard_filter_pending: false,
            last_applied_at: None,
            last_error: None,
            platform,
        },
    })
}
