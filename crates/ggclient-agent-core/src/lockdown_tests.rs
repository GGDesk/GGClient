//! Portable tests for the lockdown / staff maintenance state machine.
//!
//! Everything here runs on Linux with a fake clock, fake OS controller and
//! fake API client. The Windows controller itself is only compile-checked.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use ggclient_agent_storage::{
    DevFallbackProtector, LockdownRecord, ProvisioningInput, SecretProtector, StateStore,
};
use ggclient_api::{
    AckRequest, ApiError, DeviceApi, DeviceCommand, DeviceMeResponse, HeartbeatRequest,
    HeartbeatResponse, MaintenanceEventRequest, MaintenanceEventResponse, StaffUnlockRequest,
    StaffUnlockResponse, SuperadminUnlockRequest,
};
use ggclient_ipc::{
    dispatch_request_async, IpcHandler, LockdownApplyParams, Request, ShutdownController,
    StaffUnlockParams, SuperadminUnlockParams,
};
use serde_json::json;
use tempfile::tempdir;
use uuid::Uuid;

use crate::lockdown::{
    admin_lockdown_status, apply_lockdown, begin_end_maintenance, begin_staff_lock,
    begin_staff_unlock, begin_superadmin_unlock, maintenance_tick, reconcile_startup,
    remove_lockdown, run_maintenance_loop, ApplyLockdownOutcome, ApplyLockdownSpec,
    DetectionReport, LockdownController, LockdownError, MaintenanceRuntime, RemoveLockdownOutcome,
};
use crate::status::{AdminIpcHandler, AgentIpcHandler};
use crate::time::{Clock, RuntimeStatus};
use crate::{lock_store, SharedStore};

const PC_ID: &str = "11111111-1111-4111-8111-111111111111";
const TENANT_ID: &str = "22222222-2222-4222-8222-222222222222";
const BRANCH_ID: &str = "33333333-3333-4333-8333-333333333333";
const AUTH_ID: &str = "77777777-7777-4777-8777-777777777777";
const STAFF_USER_ID: &str = "88888888-8888-4888-8888-888888888888";
const TOKEN: &str = "ggdev_super_secret_token_value_0123456789abcdef";
const STAFF_EMAIL: &str = "staff@example.com";
const STAFF_PASSWORD: &str = "correct horse battery staple";
const STAFF_REASON: &str = "replace mouse";
const SUPERADMIN_PASSWORD: &str = "panel-managed-superadmin-secret-42";
const KIOSK_EXE: &str = "C:\\GGKiosk\\kiosk.exe";

fn fixed_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-20T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

struct FakeClock {
    now: Mutex<DateTime<Utc>>,
}

impl FakeClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            now: Mutex::new(fixed_now()),
        })
    }

    fn advance(&self, seconds: i64) {
        let mut guard = self.now.lock().unwrap();
        *guard += chrono::Duration::seconds(seconds);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }

    fn mono_ms(&self) -> u64 {
        0
    }
}

fn open_store(dir: &Path) -> SharedStore {
    Arc::new(Mutex::new(StateStore::open_in_dir(dir).unwrap()))
}

fn provision_store(store: &SharedStore) -> Arc<dyn SecretProtector> {
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let input = ProvisioningInput {
        pc_id: PC_ID.into(),
        tenant_id: TENANT_ID.into(),
        branch_id: BRANCH_ID.into(),
        pc_name: "Real-PC-1".into(),
        api_base_url: "http://127.0.0.1:8000".into(),
        provisioned_at: "2026-12-20T10:00:00Z".into(),
        last_validated_at: "2026-12-20T10:00:00Z".into(),
    };
    let mut guard = lock_store(store);
    guard
        .save_provisioning(&input, TOKEN.as_bytes(), protector.as_ref())
        .unwrap();
    protector
}

fn installed_record(now: &str, maintenance_duration_s: u32) -> LockdownRecord {
    let mut rec = LockdownRecord::inactive(now);
    rec.installed = true;
    rec.lockdown_state = "installed".into();
    rec.kiosk_user = Some("GGKiosk".into());
    rec.kiosk_sid = Some("S-1-5-21-1000".into());
    rec.kiosk_exe = Some(KIOSK_EXE.into());
    rec.maintenance_duration_s = Some(maintenance_duration_s);
    rec
}

fn save_record(store: &SharedStore, rec: &LockdownRecord) {
    let mut guard = lock_store(store);
    guard.save_lockdown_state(rec).unwrap();
}

fn load_record(store: &SharedStore) -> Option<LockdownRecord> {
    let guard = lock_store(store);
    guard.lockdown_state().unwrap()
}

fn journal_rows(store: &SharedStore) -> Vec<(String, String)> {
    let guard = lock_store(store);
    guard
        .journal_rows()
        .unwrap()
        .into_iter()
        .map(|row| (row.event_type, row.details_json))
        .collect()
}

fn journal_events(store: &SharedStore) -> Vec<String> {
    journal_rows(store).into_iter().map(|(t, _)| t).collect()
}

fn assert_no_secrets_anywhere(store: &SharedStore) {
    for (event, details) in journal_rows(store) {
        assert!(
            !details.contains(STAFF_PASSWORD),
            "journal {event} leaked password"
        );
        assert!(
            !details.contains(STAFF_EMAIL),
            "journal {event} leaked email"
        );
        assert!(
            !details.contains(STAFF_REASON),
            "journal {event} leaked reason"
        );
        assert!(
            !details.contains(SUPERADMIN_PASSWORD),
            "journal {event} leaked super admin password"
        );
    }
    let guard = lock_store(store);
    if let Some(rec) = guard.lockdown_state().unwrap() {
        let serialized = format!(
            "{}|{}|{}|{}|{}|{}",
            rec.maintenance_reason.as_deref().unwrap_or(""),
            rec.maintenance_staff_name.as_deref().unwrap_or(""),
            rec.maintenance_staff_user_id.as_deref().unwrap_or(""),
            rec.policy_snapshot_json.as_deref().unwrap_or(""),
            rec.keyboard_filter_snapshot_json.as_deref().unwrap_or(""),
            rec.last_applied_actions_json.as_deref().unwrap_or(""),
        );
        assert!(!serialized.contains(STAFF_PASSWORD));
        assert!(!serialized.contains(STAFF_EMAIL));
        assert!(!serialized.contains(SUPERADMIN_PASSWORD));
    }
}

struct FakeController {
    store: Mutex<Option<SharedStore>>,
    enter_calls: AtomicUsize,
    relock_calls: AtomicUsize,
    apply_calls: AtomicUsize,
    remove_calls: AtomicUsize,
    reconcile_calls: Mutex<Vec<bool>>,
    relock_observed_states: Mutex<Vec<String>>,
}

impl FakeController {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            store: Mutex::new(None),
            enter_calls: AtomicUsize::new(0),
            relock_calls: AtomicUsize::new(0),
            apply_calls: AtomicUsize::new(0),
            remove_calls: AtomicUsize::new(0),
            reconcile_calls: Mutex::new(Vec::new()),
            relock_observed_states: Mutex::new(Vec::new()),
        })
    }

    fn observing(store: &SharedStore) -> Arc<Self> {
        let controller = Self::new();
        *controller.store.lock().unwrap() = Some(Arc::clone(store));
        controller
    }

    fn enter_calls(&self) -> usize {
        self.enter_calls.load(Ordering::SeqCst)
    }

    fn relock_calls(&self) -> usize {
        self.relock_calls.load(Ordering::SeqCst)
    }

    fn apply_calls(&self) -> usize {
        self.apply_calls.load(Ordering::SeqCst)
    }

    fn remove_calls(&self) -> usize {
        self.remove_calls.load(Ordering::SeqCst)
    }

    fn reconcile_calls(&self) -> Vec<bool> {
        self.reconcile_calls.lock().unwrap().clone()
    }

    fn relock_observed_states(&self) -> Vec<String> {
        self.relock_observed_states.lock().unwrap().clone()
    }
}

#[async_trait]
impl LockdownController for FakeController {
    async fn apply(
        &self,
        _spec: &ApplyLockdownSpec,
    ) -> Result<ApplyLockdownOutcome, LockdownError> {
        self.apply_calls.fetch_add(1, Ordering::SeqCst);
        Ok(ApplyLockdownOutcome {
            state: "installed".into(),
            reboot_required: false,
            kiosk_user: "GGKiosk".into(),
            kiosk_sid: "S-1-5-21-1000".into(),
            actions: vec![
                "created_kiosk_account".into(),
                "applied_shell_launcher".into(),
            ],
            policy_snapshot_json: Some(r#"{"version":1,"entries":[]}"#.into()),
            keyboard_filter_snapshot_json: Some(
                r#"{"version":1,"filter_enabled":false,"predefined":[],"custom":[]}"#.into(),
            ),
            keyboard_filter_pending: false,
        })
    }

    async fn remove(
        &self,
        _policy_snapshot_json: Option<&str>,
        _keyboard_filter_snapshot_json: Option<&str>,
    ) -> Result<RemoveLockdownOutcome, LockdownError> {
        self.remove_calls.fetch_add(1, Ordering::SeqCst);
        Ok(RemoveLockdownOutcome {
            actions: vec!["removed_shell_launcher".into(), "disabled_autologon".into()],
            reboot_required: true,
        })
    }

    async fn enter_maintenance(&self) -> Result<Vec<String>, LockdownError> {
        self.enter_calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![
            "disabled_autologon".into(),
            "logged_off_kiosk_sessions:1".into(),
        ])
    }

    async fn relock(&self) -> Result<Vec<String>, LockdownError> {
        self.relock_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(store) = self.store.lock().unwrap().as_ref() {
            let state = load_record(store)
                .map(|rec| rec.maintenance_state)
                .unwrap_or_else(|| "missing".into());
            self.relock_observed_states.lock().unwrap().push(state);
        }
        Ok(vec![
            "enabled_autologon".into(),
            "logged_off_non_kiosk_sessions:0".into(),
            "reboot_scheduled".into(),
        ])
    }

    async fn reconcile_startup(
        &self,
        keyboard_filter_pending: bool,
        _keyboard_filter_snapshot_json: Option<&str>,
    ) -> Result<Vec<String>, LockdownError> {
        self.reconcile_calls
            .lock()
            .unwrap()
            .push(keyboard_filter_pending);
        if keyboard_filter_pending {
            Ok(vec!["reapplied_keyboard_filter_rules".into()])
        } else {
            Ok(Vec::new())
        }
    }

    async fn detect(&self) -> Result<DetectionReport, LockdownError> {
        Ok(DetectionReport {
            supported_platform: true,
            edition: Some("Enterprise".into()),
            keyboard_filter_enabled: Some(true),
            status_text: "windows".into(),
        })
    }
}

#[derive(Default)]
struct StaffApi {
    unlock_queue: Mutex<VecDeque<Result<StaffUnlockResponse, ApiError>>>,
    unlock_requests: Mutex<Vec<StaffUnlockRequest>>,
    superadmin_queue: Mutex<VecDeque<Result<StaffUnlockResponse, ApiError>>>,
    superadmin_requests: Mutex<Vec<SuperadminUnlockRequest>>,
    events: Mutex<Vec<MaintenanceEventRequest>>,
}

impl StaffApi {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn push_unlock(&self, result: Result<StaffUnlockResponse, ApiError>) {
        self.unlock_queue.lock().unwrap().push_back(result);
    }

    fn push_superadmin(&self, result: Result<StaffUnlockResponse, ApiError>) {
        self.superadmin_queue.lock().unwrap().push_back(result);
    }

    fn unlock_requests(&self) -> Vec<StaffUnlockRequest> {
        self.unlock_requests.lock().unwrap().clone()
    }

    fn superadmin_requests(&self) -> Vec<SuperadminUnlockRequest> {
        self.superadmin_requests.lock().unwrap().clone()
    }

    fn events(&self) -> Vec<MaintenanceEventRequest> {
        self.events.lock().unwrap().clone()
    }
}

fn unlock_response(expires_at: &str, duration_s: u32) -> StaffUnlockResponse {
    StaffUnlockResponse {
        authorization_id: Uuid::parse_str(AUTH_ID).unwrap(),
        pc_id: Uuid::parse_str(PC_ID).unwrap(),
        tenant_id: Uuid::parse_str(TENANT_ID).unwrap(),
        branch_id: Uuid::parse_str(BRANCH_ID).unwrap(),
        staff_user_id: Some(Uuid::parse_str(STAFF_USER_ID).unwrap()),
        staff_name: "Jane Staff".into(),
        expires_at: expires_at.into(),
        server_time: "2026-12-20T10:00:00Z".into(),
        duration_s,
    }
}

fn superadmin_response(expires_at: &str, duration_s: u32) -> StaffUnlockResponse {
    StaffUnlockResponse {
        authorization_id: Uuid::parse_str(AUTH_ID).unwrap(),
        pc_id: Uuid::parse_str(PC_ID).unwrap(),
        tenant_id: Uuid::parse_str(TENANT_ID).unwrap(),
        branch_id: Uuid::parse_str(BRANCH_ID).unwrap(),
        // The API returns null when the tenant has no active owner.
        staff_user_id: None,
        staff_name: "Super admin".into(),
        expires_at: expires_at.into(),
        server_time: "2026-12-20T10:00:00Z".into(),
        duration_s,
    }
}

#[async_trait]
impl DeviceApi for StaffApi {
    async fn heartbeat(&self, _request: HeartbeatRequest) -> Result<HeartbeatResponse, ApiError> {
        Err(ApiError::Config {
            message: "unused".into(),
        })
    }

    async fn me(&self) -> Result<DeviceMeResponse, ApiError> {
        Err(ApiError::Config {
            message: "unused".into(),
        })
    }

    async fn ack_command(
        &self,
        _command_id: Uuid,
        _request: AckRequest,
    ) -> Result<DeviceCommand, ApiError> {
        Err(ApiError::Config {
            message: "unused".into(),
        })
    }

    async fn staff_unlock(
        &self,
        request: StaffUnlockRequest,
    ) -> Result<StaffUnlockResponse, ApiError> {
        self.unlock_requests.lock().unwrap().push(request);
        self.unlock_queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Err(ApiError::Network {
                    message: "fake unlock queue is empty".into(),
                })
            })
    }

    async fn superadmin_unlock(
        &self,
        request: SuperadminUnlockRequest,
    ) -> Result<StaffUnlockResponse, ApiError> {
        self.superadmin_requests.lock().unwrap().push(request);
        self.superadmin_queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Err(ApiError::Network {
                    message: "fake superadmin queue is empty".into(),
                })
            })
    }

    async fn maintenance_event(
        &self,
        request: MaintenanceEventRequest,
    ) -> Result<MaintenanceEventResponse, ApiError> {
        self.events.lock().unwrap().push(request);
        Ok(MaintenanceEventResponse {
            received: true,
            server_time: "2026-12-20T10:00:05Z".into(),
        })
    }
}

fn staff_params() -> StaffUnlockParams {
    StaffUnlockParams {
        email: STAFF_EMAIL.into(),
        password: STAFF_PASSWORD.into(),
        reason: Some(STAFF_REASON.into()),
    }
}

fn superadmin_params() -> SuperadminUnlockParams {
    SuperadminUnlockParams {
        password: SUPERADMIN_PASSWORD.into(),
    }
}

async fn wait_until(label: &str, predicate: impl Fn() -> bool) {
    for _ in 0..400 {
        if predicate() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("condition not reached: {label}");
}

fn spawn_worker(
    worker: crate::lockdown::MaintenanceWorker,
) -> (ShutdownController, tokio::task::JoinHandle<()>) {
    let (controller, signal) = ShutdownController::new();
    let task = tokio::spawn(worker.run(signal));
    (controller, task)
}

// ---------------------------------------------------------------------------
// Kiosk staff unlock -> active -> expiry
// ---------------------------------------------------------------------------

#[tokio::test]
async fn staff_unlock_authorizes_before_logoff_then_expiry_relocks_once() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let now = "2026-12-20T10:00:00Z";
    save_record(&store, &installed_record(now, 900));

    let clock = FakeClock::new();
    let controller = FakeController::new();
    let api = StaffApi::new();
    api.push_unlock(Ok(unlock_response("2026-12-20T10:15:00Z", 900)));

    let api_dyn: Arc<dyn DeviceApi> = api.clone();
    let (runtime, worker) = MaintenanceRuntime::new(
        Arc::clone(&store),
        clock.clone(),
        controller.clone(),
        Some(api_dyn),
    );
    let (shutdown, worker_task) = spawn_worker(worker);

    let result = begin_staff_unlock(&runtime, &staff_params()).await.unwrap();
    assert_eq!(result.authorization_id, AUTH_ID);
    assert_eq!(result.staff_name, "Jane Staff");
    assert_eq!(result.expires_at, "2026-12-20T10:15:00Z");
    assert_eq!(result.duration_s, 900);
    assert_eq!(result.state, "maintenance_pending");

    // The response is produced before the OS side effect (Winlogon autologon
    // off + session logoff) runs in the background worker.
    assert_eq!(controller.enter_calls(), 0);
    let rec = load_record(&store).unwrap();
    assert_eq!(rec.maintenance_state, "authorized");
    assert_eq!(rec.maintenance_authorization_id.as_deref(), Some(AUTH_ID));
    assert_eq!(
        rec.maintenance_staff_user_id.as_deref(),
        Some(STAFF_USER_ID)
    );
    assert_eq!(rec.maintenance_staff_name.as_deref(), Some("Jane Staff"));
    assert_eq!(
        rec.maintenance_expires_at.as_deref(),
        Some("2026-12-20T10:15:00Z")
    );
    assert_eq!(
        rec.maintenance_started_at.as_deref(),
        Some("2026-12-20T10:00:00.000Z")
    );
    assert_eq!(rec.maintenance_reason.as_deref(), Some(STAFF_REASON));

    // API received the credentials and the configured duration; no token leak.
    let requests = api.unlock_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].email, STAFF_EMAIL);
    assert_eq!(requests[0].password, STAFF_PASSWORD);
    assert_eq!(requests[0].duration_s, 900);
    assert_eq!(requests[0].reason.as_deref(), Some(STAFF_REASON));

    wait_until("worker enters maintenance", || {
        controller.enter_calls() == 1
    })
    .await;
    wait_until("record becomes active", || {
        load_record(&store).unwrap().maintenance_state == "active"
    })
    .await;

    let events = journal_events(&store);
    assert!(events.contains(&"maintenance.unlock_requested".to_string()));
    assert!(events.contains(&"maintenance.started".to_string()));
    assert_eq!(api.events().len(), 1);
    assert_eq!(api.events()[0].event, "started");

    // Before expiry the tick does nothing and never double-fires the worker.
    assert!(
        !maintenance_tick(
            &store,
            clock.as_ref(),
            controller.as_ref(),
            Some(api.as_ref())
        )
        .await
    );
    assert_eq!(controller.relock_calls(), 0);

    // At/after expiry the tick relocks exactly once.
    clock.advance(900);
    assert!(
        maintenance_tick(
            &store,
            clock.as_ref(),
            controller.as_ref(),
            Some(api.as_ref())
        )
        .await
    );
    assert_eq!(controller.relock_calls(), 1);
    let rec = load_record(&store).unwrap();
    assert_eq!(rec.maintenance_state, "idle");
    assert!(rec.maintenance_authorization_id.is_none());
    assert!(rec.maintenance_expires_at.is_none());
    assert!(rec.maintenance_staff_name.is_none());
    assert!(rec.maintenance_reason.is_none());
    assert!(rec.installed);
    assert_eq!(rec.lockdown_state, "installed");

    // A second tick (and the worker scheduling path) must not relock again.
    assert!(
        !maintenance_tick(
            &store,
            clock.as_ref(),
            controller.as_ref(),
            Some(api.as_ref())
        )
        .await
    );
    assert_eq!(controller.relock_calls(), 1);

    let events = journal_events(&store);
    assert!(events.contains(&"maintenance.expired".to_string()));
    let api_events = api.events();
    assert_eq!(api_events.len(), 2);
    assert_eq!(api_events[1].event, "expired");
    assert_eq!(api_events[1].authorization_id.to_string(), AUTH_ID);
    assert_no_secrets_anywhere(&store);

    shutdown.shutdown();
    let _ = worker_task.await;
}

#[tokio::test]
async fn staff_unlock_rejects_when_not_installed_or_maintenance_active() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let clock = FakeClock::new();
    let controller = FakeController::new();
    let api = StaffApi::new();
    let api_dyn: Arc<dyn DeviceApi> = api.clone();
    let (runtime, _worker) =
        MaintenanceRuntime::new(Arc::clone(&store), clock, controller.clone(), Some(api_dyn));

    // No lockdown record at all.
    let err = begin_staff_unlock(&runtime, &staff_params())
        .await
        .unwrap_err();
    assert_eq!(err.code, "lockdown_not_installed");
    assert!(api.unlock_requests().is_empty());

    // Installed but maintenance already active.
    let mut rec = installed_record("2026-12-20T10:00:00Z", 900);
    rec.maintenance_state = "active".into();
    rec.maintenance_authorization_id = Some(AUTH_ID.into());
    save_record(&store, &rec);
    let err = begin_staff_unlock(&runtime, &staff_params())
        .await
        .unwrap_err();
    assert_eq!(err.code, "maintenance_active");
    assert!(api.unlock_requests().is_empty());
    assert_eq!(controller.enter_calls(), 0);

    // Installed marker missing (state inactive) also reports not installed.
    let mut rec = LockdownRecord::inactive("2026-12-20T10:00:00Z");
    rec.lockdown_state = "inactive".into();
    save_record(&store, &rec);
    let err = begin_staff_unlock(&runtime, &staff_params())
        .await
        .unwrap_err();
    assert_eq!(err.code, "lockdown_not_installed");
}

#[tokio::test]
async fn staff_unlock_denied_api_maps_errors_and_journals_category_only() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let clock = FakeClock::new();
    let controller = FakeController::new();
    let api = StaffApi::new();
    let api_dyn: Arc<dyn DeviceApi> = api.clone();
    let (runtime, _worker) =
        MaintenanceRuntime::new(Arc::clone(&store), clock, controller.clone(), Some(api_dyn));

    let cases: Vec<(ApiError, &str)> = vec![
        (
            ApiError::Unauthorized {
                code: "invalid_credentials".into(),
                message: "Invalid email or password".into(),
            },
            "invalid_credentials",
        ),
        (
            ApiError::Forbidden {
                code: "forbidden".into(),
                message: "forbidden".into(),
            },
            "forbidden",
        ),
        (
            ApiError::RateLimited {
                code: "rate_limited".into(),
                message: "slow down".into(),
                retry_after: Some(Duration::from_secs(30)),
            },
            "rate_limited",
        ),
        (
            ApiError::Unavailable {
                message: "connection refused".into(),
            },
            "api_unreachable",
        ),
        (
            ApiError::Network {
                message: "dns failure".into(),
            },
            "api_unreachable",
        ),
    ];

    for (error, expected_code) in cases {
        save_record(&store, &installed_record("2026-12-20T10:00:00Z", 900));
        api.push_unlock(Err(error));
        let err = begin_staff_unlock(&runtime, &staff_params())
            .await
            .unwrap_err();
        assert_eq!(err.code, expected_code);
        let rec = load_record(&store).unwrap();
        assert_eq!(rec.maintenance_state, "idle");
        assert!(rec.maintenance_authorization_id.is_none());
        assert!(rec.maintenance_expires_at.is_none());
    }

    assert_eq!(controller.enter_calls(), 0);
    let denied: Vec<String> = journal_rows(&store)
        .into_iter()
        .filter(|(event, _)| event == "maintenance.denied")
        .map(|(_, details)| details)
        .collect();
    assert_eq!(denied.len(), 5);
    for (details, expected) in denied.iter().zip([
        "invalid_credentials",
        "forbidden",
        "rate_limited",
        "api_unreachable",
        "api_unreachable",
    ]) {
        let value: serde_json::Value = serde_json::from_str(details).unwrap();
        assert_eq!(value["category"], expected);
        assert_eq!(value.as_object().unwrap().len(), 1);
        assert!(!details.contains(STAFF_PASSWORD));
        assert!(!details.contains(STAFF_EMAIL));
        assert!(!details.contains(STAFF_REASON));
    }
    assert_no_secrets_anywhere(&store);
}

// ---------------------------------------------------------------------------
// Super admin unlock
// ---------------------------------------------------------------------------

fn assert_password_not_on_disk(dir: &Path, password: &str) {
    let needle = password.as_bytes();
    fn walk(path: &Path, needle: &[u8]) {
        let entries = std::fs::read_dir(path).unwrap();
        for entry in entries {
            let entry = entry.unwrap();
            let file_type = entry.file_type().unwrap();
            if file_type.is_dir() {
                walk(&entry.path(), needle);
            } else if file_type.is_file() {
                let bytes = std::fs::read(entry.path()).unwrap();
                assert!(
                    !bytes.windows(needle.len()).any(|window| window == needle),
                    "state file {} contains the super admin password",
                    entry.path().display()
                );
            }
        }
    }
    walk(dir, needle);
}

#[tokio::test]
async fn superadmin_unlock_authorizes_maintenance_with_super_admin_identity() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    save_record(&store, &installed_record("2026-12-20T10:00:00Z", 900));

    let clock = FakeClock::new();
    let controller = FakeController::new();
    let api = StaffApi::new();
    api.push_superadmin(Ok(superadmin_response("2026-12-20T10:15:00Z", 900)));
    let api_dyn: Arc<dyn DeviceApi> = api.clone();
    let (runtime, worker) = MaintenanceRuntime::new(
        Arc::clone(&store),
        clock.clone(),
        controller.clone(),
        Some(api_dyn),
    );
    let (shutdown, worker_task) = spawn_worker(worker);

    let result = begin_superadmin_unlock(&runtime, &superadmin_params())
        .await
        .unwrap();
    assert_eq!(result.authorization_id, AUTH_ID);
    assert_eq!(result.staff_name, "Super admin");
    assert_eq!(result.expires_at, "2026-12-20T10:15:00Z");
    assert_eq!(result.duration_s, 900);
    assert_eq!(result.state, "maintenance_pending");
    assert!(!serde_json::to_string(&result)
        .unwrap()
        .contains(SUPERADMIN_PASSWORD));

    // Authorization is persisted before the background logoff starts.
    assert_eq!(controller.enter_calls(), 0);
    let rec = load_record(&store).unwrap();
    assert_eq!(rec.maintenance_state, "authorized");
    assert_eq!(rec.maintenance_authorization_id.as_deref(), Some(AUTH_ID));
    assert_eq!(rec.maintenance_staff_user_id, None);
    assert_eq!(rec.maintenance_staff_name.as_deref(), Some("Super admin"));
    assert_eq!(
        rec.maintenance_expires_at.as_deref(),
        Some("2026-12-20T10:15:00Z")
    );
    assert_eq!(
        rec.maintenance_started_at.as_deref(),
        Some("2026-12-20T10:00:00.000Z")
    );
    assert_eq!(rec.maintenance_reason, None);

    // The API received the password and configured duration only.
    let requests = api.superadmin_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].password, SUPERADMIN_PASSWORD);
    assert_eq!(requests[0].duration_s, 900);
    let request_debug = format!("{:?}", requests[0]);
    assert!(!request_debug.contains(SUPERADMIN_PASSWORD));

    wait_until("worker enters maintenance", || {
        controller.enter_calls() == 1
    })
    .await;
    wait_until("record becomes active", || {
        load_record(&store).unwrap().maintenance_state == "active"
    })
    .await;

    let events = journal_rows(&store);
    assert!(events
        .iter()
        .any(|(event, _)| event == "maintenance.unlock_requested"));
    assert!(events
        .iter()
        .any(|(event, _)| event == "maintenance.started"));
    for (event, details) in &events {
        assert!(
            !details.contains(SUPERADMIN_PASSWORD),
            "journal {event} leaked the super admin password"
        );
    }
    let api_events = api.events();
    assert_eq!(api_events.len(), 1);
    assert_eq!(api_events[0].event, "started");
    assert_no_secrets_anywhere(&store);
    assert_password_not_on_disk(dir.path(), SUPERADMIN_PASSWORD);

    shutdown.shutdown();
    let _ = worker_task.await;
}

#[tokio::test]
async fn superadmin_unlock_wrong_password_and_api_errors_journal_category_only() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let clock = FakeClock::new();
    let controller = FakeController::new();
    let api = StaffApi::new();
    let api_dyn: Arc<dyn DeviceApi> = api.clone();
    let (runtime, _worker) =
        MaintenanceRuntime::new(Arc::clone(&store), clock, controller.clone(), Some(api_dyn));

    let cases: Vec<(ApiError, &str)> = vec![
        (
            ApiError::Unauthorized {
                code: "invalid_credentials".into(),
                message: "Incorrect super admin password.".into(),
            },
            "invalid_credentials",
        ),
        (
            ApiError::Forbidden {
                code: "forbidden".into(),
                message: "forbidden".into(),
            },
            "forbidden",
        ),
        (
            ApiError::RateLimited {
                code: "rate_limited".into(),
                message: "slow down".into(),
                retry_after: Some(Duration::from_secs(30)),
            },
            "rate_limited",
        ),
        (
            ApiError::Validation {
                status: 422,
                code: "validation_error".into(),
                message: "bad body".into(),
            },
            "invalid_request",
        ),
        (
            ApiError::Unavailable {
                message: "connection refused".into(),
            },
            "api_unreachable",
        ),
        (
            ApiError::Network {
                message: "dns failure".into(),
            },
            "api_unreachable",
        ),
    ];

    for (index, (error, expected_code)) in cases.into_iter().enumerate() {
        save_record(&store, &installed_record("2026-12-20T10:00:00Z", 900));
        api.push_superadmin(Err(error));
        let err = begin_superadmin_unlock(&runtime, &superadmin_params())
            .await
            .unwrap_err();
        assert_eq!(err.code, expected_code, "case {index}");
        if expected_code == "invalid_credentials" {
            assert_eq!(err.message, "Incorrect super admin password.");
        }
        assert!(!err.message.contains(SUPERADMIN_PASSWORD));
        let rec = load_record(&store).unwrap();
        assert_eq!(rec.maintenance_state, "idle");
        assert!(rec.maintenance_authorization_id.is_none());
        assert!(rec.maintenance_expires_at.is_none());
    }

    // Missing API client also denies without touching the record.
    let (no_api_runtime, _no_api_worker) = MaintenanceRuntime::new(
        Arc::clone(&store),
        FakeClock::new(),
        controller.clone(),
        None::<Arc<dyn DeviceApi>>,
    );
    let err = begin_superadmin_unlock(&no_api_runtime, &superadmin_params())
        .await
        .unwrap_err();
    assert_eq!(err.code, "api_unreachable");
    assert_eq!(load_record(&store).unwrap().maintenance_state, "idle");

    assert_eq!(controller.enter_calls(), 0);
    let denied: Vec<String> = journal_rows(&store)
        .into_iter()
        .filter(|(event, _)| event == "maintenance.denied")
        .map(|(_, details)| details)
        .collect();
    assert_eq!(denied.len(), 7);
    for (details, expected) in denied.iter().zip([
        "invalid_credentials",
        "forbidden",
        "rate_limited",
        "invalid_request",
        "api_unreachable",
        "api_unreachable",
        "api_unreachable",
    ]) {
        let value: serde_json::Value = serde_json::from_str(details).unwrap();
        assert_eq!(value["category"], expected);
        assert_eq!(value.as_object().unwrap().len(), 1);
        assert!(!details.contains(SUPERADMIN_PASSWORD));
    }
    // Every failed request reached the fake API with the password (never in
    // journals, errors or persisted state).
    assert_eq!(api.superadmin_requests().len(), 6);
    assert_no_secrets_anywhere(&store);
    assert_password_not_on_disk(dir.path(), SUPERADMIN_PASSWORD);
}

#[tokio::test]
async fn superadmin_handler_requires_provisioning_and_lockdown_and_validates_params() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let clock: Arc<dyn Clock> = FakeClock::new();
    let status = Arc::new(RuntimeStatus::new());
    let controller = FakeController::new();
    let api = StaffApi::new();
    let api_dyn: Arc<dyn DeviceApi> = api.clone();
    let (runtime, _worker) = MaintenanceRuntime::new(
        Arc::clone(&store),
        Arc::clone(&clock),
        controller.clone(),
        Some(api_dyn),
    );
    let handler = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::new(DevFallbackProtector::new()),
        Arc::clone(&status),
        config(dir.path()),
        Arc::clone(&clock),
    )
    .with_maintenance(runtime.clone());

    // Not provisioned yet: rejected before validation/API.
    let response = call(
        &handler,
        "sa0",
        "superadmin_unlock",
        json!({"password": SUPERADMIN_PASSWORD}),
    )
    .await;
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.code, "agent_not_ready");
    assert!(!error.message.contains(SUPERADMIN_PASSWORD));
    assert!(api.superadmin_requests().is_empty());

    let protector = provision_store(&store);
    save_record(&store, &installed_record("2026-12-20T10:00:00Z", 900));

    // Provisioned but no lockdown maintenance runtime wired.
    let bare = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&protector),
        Arc::clone(&status),
        config(dir.path()),
        Arc::clone(&clock),
    );
    let response = call(
        &bare,
        "sa1",
        "superadmin_unlock",
        json!({"password": SUPERADMIN_PASSWORD}),
    )
    .await;
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.code, "lockdown_not_installed");
    assert!(!error.message.contains(SUPERADMIN_PASSWORD));
    assert!(api.superadmin_requests().is_empty());

    // Strict params: empty, too long, control chars, unknown fields, arrays.
    for bad in [
        json!({}),
        json!({"password": ""}),
        json!({"password": "x".repeat(257)}),
        json!({"password": "line\nbreak"}),
        json!({"password": "tab\tchar"}),
        json!({"password": SUPERADMIN_PASSWORD, "extra": true}),
        json!(["password"]),
        json!(SUPERADMIN_PASSWORD),
    ] {
        let response = call(&handler, "sa-bad", "superadmin_unlock", bad.clone()).await;
        assert!(!response.ok, "bad params {bad:?} unexpectedly accepted");
        let error = response.error.unwrap();
        assert_eq!(error.code, "invalid_request", "bad params {bad:?}");
        assert!(!error.message.contains(SUPERADMIN_PASSWORD));
        assert!(api.superadmin_requests().is_empty(), "bad params {bad:?}");
    }

    // Wrong password: mapped code/message, no maintenance state change.
    api.push_superadmin(Err(ApiError::Unauthorized {
        code: "invalid_credentials".into(),
        message: "Incorrect super admin password.".into(),
    }));
    let response = call(
        &handler,
        "sa-wrong",
        "superadmin_unlock",
        json!({"password": SUPERADMIN_PASSWORD}),
    )
    .await;
    assert!(!response.ok);
    let error = response.error.unwrap();
    assert_eq!(error.code, "invalid_credentials");
    assert_eq!(error.message, "Incorrect super admin password.");
    assert!(!error.message.contains(SUPERADMIN_PASSWORD));
    assert_eq!(load_record(&store).unwrap().maintenance_state, "idle");
    assert_eq!(api.superadmin_requests().len(), 1);

    // Success through the IPC dispatcher shares the staff unlock flow.
    api.push_superadmin(Ok(superadmin_response("2026-12-20T10:15:00Z", 900)));
    let response = call(
        &handler,
        "sa-ok",
        "superadmin_unlock",
        json!({"password": SUPERADMIN_PASSWORD}),
    )
    .await;
    assert!(response.ok, "{:?}", response.error);
    let serialized = serde_json::to_string(&response).unwrap();
    assert!(!serialized.contains(SUPERADMIN_PASSWORD));
    let result = response.result.unwrap();
    assert_eq!(result["authorization_id"], AUTH_ID);
    assert_eq!(result["staff_name"], "Super admin");
    assert_eq!(result["expires_at"], "2026-12-20T10:15:00Z");
    assert_eq!(result["duration_s"], 900);
    assert_eq!(result["state"], "maintenance_pending");
    assert_eq!(api.superadmin_requests().len(), 2);
    let rec = load_record(&store).unwrap();
    assert_eq!(rec.maintenance_state, "authorized");
    assert_eq!(rec.maintenance_staff_name.as_deref(), Some("Super admin"));
    assert_no_secrets_anywhere(&store);
    assert_password_not_on_disk(dir.path(), SUPERADMIN_PASSWORD);

    // Malformed raw JSON never reaches the handler or leaks the password.
    let raw = call(
        &handler,
        "sa-raw",
        "superadmin_unlock",
        json!({"password": 42}),
    )
    .await;
    assert!(!raw.ok);
    assert_eq!(raw.error.unwrap().code, "invalid_request");
    assert_eq!(api.superadmin_requests().len(), 2);
}

// ---------------------------------------------------------------------------
// Manual relock / admin end-maintenance
// ---------------------------------------------------------------------------

#[tokio::test]
async fn manual_lock_and_end_maintenance_relock_once_and_reject_when_idle() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    save_record(&store, &installed_record("2026-12-20T10:00:00Z", 900));

    let clock = FakeClock::new();
    let controller = FakeController::observing(&store);
    let api = StaffApi::new();
    api.push_unlock(Ok(unlock_response("2026-12-20T10:15:00Z", 900)));
    let api_dyn: Arc<dyn DeviceApi> = api.clone();
    let (runtime, worker) = MaintenanceRuntime::new(
        Arc::clone(&store),
        clock.clone(),
        controller.clone(),
        Some(api_dyn),
    );
    let (shutdown, worker_task) = spawn_worker(worker);

    // Idle: both kiosk staff_lock and admin end-maintenance are rejected.
    let err = begin_staff_lock(&runtime).unwrap_err();
    assert_eq!(err.code, "no_active_maintenance");
    let err = begin_end_maintenance(&runtime).unwrap_err();
    assert_eq!(err.code, "no_active_maintenance");

    begin_staff_unlock(&runtime, &staff_params()).await.unwrap();
    wait_until("maintenance active", || {
        load_record(&store).unwrap().maintenance_state == "active"
    })
    .await;

    // Kiosk staff_lock transitions to relocking and the worker performs one
    // relock. The relock call observes the state after the marker is set.
    let result = begin_staff_lock(&runtime).unwrap();
    assert_eq!(result.state, "relocking");
    wait_until("relock finished", || {
        load_record(&store).unwrap().maintenance_state == "idle"
    })
    .await;
    assert_eq!(controller.relock_calls(), 1);
    assert_eq!(
        controller.relock_observed_states(),
        vec!["relocking".to_string()]
    );
    assert!(journal_events(&store).contains(&"maintenance.relocked".to_string()));
    let api_events = api.events();
    assert_eq!(api_events.last().unwrap().event, "relocked");

    // Second lock while idle returns no_active_maintenance and does not relock.
    assert_eq!(
        begin_staff_lock(&runtime).unwrap_err().code,
        "no_active_maintenance"
    );
    assert_eq!(controller.relock_calls(), 1);

    // Admin end_maintenance works on an authorized window even before the
    // worker activated it, and is idempotent only while relocking.
    save_record(&store, &installed_record("2026-12-20T10:00:00Z", 900));
    let mut rec = load_record(&store).unwrap();
    rec.maintenance_state = "authorized".into();
    rec.maintenance_authorization_id = Some(AUTH_ID.into());
    rec.maintenance_expires_at = Some("2026-12-20T10:15:00Z".into());
    save_record(&store, &rec);

    let result = begin_end_maintenance(&runtime).unwrap();
    assert_eq!(result.state, "relocking");
    // Idempotent while the worker still owns the relock.
    let again = begin_end_maintenance(&runtime).unwrap();
    assert_eq!(again.state, "relocking");
    wait_until("second relock finished", || {
        load_record(&store).unwrap().maintenance_state == "idle"
    })
    .await;
    assert_eq!(controller.relock_calls(), 2);
    assert_eq!(
        controller.relock_observed_states(),
        vec!["relocking".to_string(), "relocking".to_string()]
    );
    assert_no_secrets_anywhere(&store);

    shutdown.shutdown();
    let _ = worker_task.await;
}

// ---------------------------------------------------------------------------
// Startup reconciliation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn startup_reconciliation_keeps_valid_maintenance_and_relocks_expired_once() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let clock = FakeClock::new();

    // Valid, unexpired maintenance: keep it active (AutoAdminLogon stays off).
    let mut rec = installed_record("2026-12-20T10:00:00Z", 900);
    rec.maintenance_state = "active".into();
    rec.maintenance_authorization_id = Some(AUTH_ID.into());
    rec.maintenance_expires_at = Some("2026-12-20T10:15:00Z".into());
    save_record(&store, &rec);
    let controller = FakeController::observing(&store);
    let api = StaffApi::new();
    let api_dyn: Arc<dyn DeviceApi> = api.clone();

    let report = reconcile_startup(
        &store,
        clock.as_ref(),
        controller.as_ref(),
        Some(api_dyn.as_ref()),
    )
    .await
    .unwrap();
    assert!(report.maintenance_kept_active);
    assert!(!report.expired_relocked);
    assert_eq!(controller.enter_calls(), 1);
    assert_eq!(controller.relock_calls(), 0);
    let after = load_record(&store).unwrap();
    assert_eq!(after.maintenance_state, "active");
    assert_eq!(after.maintenance_authorization_id.as_deref(), Some(AUTH_ID));
    assert!(journal_events(&store).contains(&"maintenance.started".to_string()));

    // Later expiry via the tick relocks once, clearing the marker.
    clock.advance(901);
    assert!(
        maintenance_tick(
            &store,
            clock.as_ref(),
            controller.as_ref(),
            Some(api_dyn.as_ref())
        )
        .await
    );
    assert_eq!(controller.relock_calls(), 1);
    assert_eq!(load_record(&store).unwrap().maintenance_state, "idle");
    assert!(
        !maintenance_tick(
            &store,
            clock.as_ref(),
            controller.as_ref(),
            Some(api_dyn.as_ref())
        )
        .await
    );
    assert_eq!(controller.relock_calls(), 1);

    // Expired maintenance at startup: the marker is cleared BEFORE relock so
    // the post-reboot startup sees idle and does not reboot again.
    let dir2 = tempdir().unwrap();
    let store2 = open_store(dir2.path());
    let mut expired = installed_record("2026-12-20T09:30:00Z", 900);
    expired.maintenance_state = "active".into();
    expired.maintenance_authorization_id = Some(AUTH_ID.into());
    expired.maintenance_expires_at = Some("2026-12-20T09:45:00Z".into());
    save_record(&store2, &expired);
    let controller2 = FakeController::observing(&store2);
    let api2 = StaffApi::new();
    let api2_dyn: Arc<dyn DeviceApi> = api2.clone();

    let report = reconcile_startup(
        &store2,
        clock.as_ref(),
        controller2.as_ref(),
        Some(api2_dyn.as_ref()),
    )
    .await
    .unwrap();
    assert!(report.expired_relocked);
    assert!(!report.maintenance_kept_active);
    assert_eq!(controller2.relock_calls(), 1);
    // Observed state inside relock(): marker already cleared to idle.
    assert_eq!(
        controller2.relock_observed_states(),
        vec!["idle".to_string()]
    );
    let after = load_record(&store2).unwrap();
    assert_eq!(after.maintenance_state, "idle");
    assert!(after.maintenance_authorization_id.is_none());
    assert!(after.installed);
    assert!(journal_events(&store2).contains(&"maintenance.expired".to_string()));
    assert_eq!(api2.events().len(), 1);
    assert_eq!(api2.events()[0].event, "expired");

    // Next boot (reconcile again) must not schedule another reboot.
    let report = reconcile_startup(
        &store2,
        clock.as_ref(),
        controller2.as_ref(),
        Some(api2_dyn.as_ref()),
    )
    .await
    .unwrap();
    assert!(!report.expired_relocked);
    assert_eq!(controller2.relock_calls(), 1);
    assert_eq!(api2.events().len(), 1);
}

#[tokio::test]
async fn startup_reconciliation_recovers_interrupted_relock_and_reapplies_keyboard_filter() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let clock = FakeClock::new();

    // Crash mid-relock: marker cleared before one relock, never loops.
    let mut rec = installed_record("2026-12-20T10:00:00Z", 900);
    rec.maintenance_state = "relocking".into();
    rec.maintenance_authorization_id = Some(AUTH_ID.into());
    rec.maintenance_expires_at = Some("2026-12-20T10:15:00Z".into());
    save_record(&store, &rec);
    let controller = FakeController::observing(&store);
    let api = StaffApi::new();
    let api_dyn: Arc<dyn DeviceApi> = api.clone();

    let _ = reconcile_startup(
        &store,
        clock.as_ref(),
        controller.as_ref(),
        Some(api_dyn.as_ref()),
    )
    .await
    .unwrap();
    assert_eq!(controller.relock_calls(), 1);
    assert_eq!(
        controller.relock_observed_states(),
        vec!["idle".to_string()]
    );
    let after = load_record(&store).unwrap();
    assert_eq!(after.maintenance_state, "idle");
    assert!(after.maintenance_authorization_id.is_none());
    assert!(journal_events(&store).contains(&"maintenance.relocked".to_string()));

    let _ = reconcile_startup(
        &store,
        clock.as_ref(),
        controller.as_ref(),
        Some(api_dyn.as_ref()),
    )
    .await
    .unwrap();
    assert_eq!(controller.relock_calls(), 1);
    // The relocking branch returned before the idle reconciler; the second
    // startup hit idle and reconciled with pending=false.
    assert_eq!(controller.reconcile_calls(), vec![false]);

    // Pending Keyboard Filter rules are re-applied and the pending flag clears.
    let mut rec = after;
    rec.keyboard_filter_pending = true;
    save_record(&store, &rec);
    let report = reconcile_startup(
        &store,
        clock.as_ref(),
        controller.as_ref(),
        Some(api_dyn.as_ref()),
    )
    .await
    .unwrap();
    assert_eq!(
        report.actions,
        vec!["reapplied_keyboard_filter_rules".to_string()]
    );
    assert!(!load_record(&store).unwrap().keyboard_filter_pending);
    assert!(journal_events(&store).contains(&"lockdown.keyboard_filter_reapplied".to_string()));
    assert!(controller.reconcile_calls().ends_with(&[true]));
}

// ---------------------------------------------------------------------------
// Admin apply / remove / status
// ---------------------------------------------------------------------------

#[tokio::test]
async fn admin_apply_remove_and_status_persist_snapshots_without_passwords() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let clock = FakeClock::new();
    let controller = FakeController::new();

    // Invalid params never reach the OS controller.
    for (kiosk_exe, duration_s) in [
        ("relative\\kiosk.exe", 900u32),
        ("C:\\GGKiosk\\kiosk.txt", 900),
        ("C:\\GGKiosk\\kiosk.exe", 299),
        ("C:\\GGKiosk\\kiosk.exe", 3601),
    ] {
        let params = LockdownApplyParams {
            kiosk_exe: kiosk_exe.into(),
            maintenance_duration_s: duration_s,
        };
        let err = apply_lockdown(&store, clock.as_ref(), controller.as_ref(), &params)
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_request");
    }
    assert_eq!(controller.apply_calls(), 0);

    let params = LockdownApplyParams {
        kiosk_exe: KIOSK_EXE.into(),
        maintenance_duration_s: 1200,
    };
    let result = apply_lockdown(&store, clock.as_ref(), controller.as_ref(), &params)
        .await
        .unwrap();
    assert_eq!(result.state, "installed");
    assert!(!result.reboot_required);
    assert_eq!(result.kiosk_user, "GGKiosk");
    assert_eq!(result.kiosk_sid, "S-1-5-21-1000");
    assert_eq!(result.kiosk_exe, KIOSK_EXE);
    assert_eq!(result.maintenance_duration_s, 1200);
    assert_eq!(controller.apply_calls(), 1);

    let rec = load_record(&store).unwrap();
    assert!(rec.installed);
    assert_eq!(rec.lockdown_state, "installed");
    assert_eq!(rec.kiosk_user.as_deref(), Some("GGKiosk"));
    assert_eq!(rec.kiosk_sid.as_deref(), Some("S-1-5-21-1000"));
    assert_eq!(rec.kiosk_exe.as_deref(), Some(KIOSK_EXE));
    assert_eq!(rec.maintenance_duration_s, Some(1200));
    assert!(rec.policy_snapshot_json.is_some());
    assert!(rec.keyboard_filter_snapshot_json.is_some());
    assert_eq!(rec.maintenance_state, "idle");

    let status = admin_lockdown_status(&store, controller.as_ref())
        .await
        .unwrap();
    assert_eq!(status.lockdown_state, "installed");
    assert_eq!(status.platform, "windows");
    assert_eq!(status.kiosk_user.as_deref(), Some("GGKiosk"));
    assert_eq!(status.kiosk_sid.as_deref(), Some("S-1-5-21-1000"));
    assert_eq!(status.kiosk_exe.as_deref(), Some(KIOSK_EXE));
    assert_eq!(status.maintenance_state, "idle");
    assert_eq!(status.maintenance_duration_s, Some(1200));
    assert!(status.policy_snapshot_present);
    assert!(status.keyboard_filter_snapshot_present);
    assert!(!status.keyboard_filter_pending);
    assert!(status.last_error.is_none());

    // Applying while maintenance is active is refused.
    let mut active = rec.clone();
    active.maintenance_state = "active".into();
    active.maintenance_authorization_id = Some(AUTH_ID.into());
    active.maintenance_expires_at = Some("2026-12-20T10:15:00Z".into());
    save_record(&store, &active);
    let err = apply_lockdown(&store, clock.as_ref(), controller.as_ref(), &params)
        .await
        .unwrap_err();
    assert_eq!(err.code, "maintenance_active");
    assert_eq!(controller.apply_calls(), 1);
    save_record(&store, &rec);

    // Remove restores snapshots through the controller and clears state;
    // reboot is always required and a second remove reports not installed.
    let removed = remove_lockdown(&store, clock.as_ref(), controller.as_ref())
        .await
        .unwrap();
    assert_eq!(removed.state, "inactive");
    assert!(removed.reboot_required);
    assert_eq!(controller.remove_calls(), 1);
    let rec = load_record(&store).unwrap();
    assert!(!rec.installed);
    assert_eq!(rec.lockdown_state, "inactive");
    assert!(rec.policy_snapshot_json.is_none());
    assert!(rec.keyboard_filter_snapshot_json.is_none());
    assert!(rec.kiosk_exe.is_none());
    assert_eq!(rec.maintenance_state, "idle");

    let err = remove_lockdown(&store, clock.as_ref(), controller.as_ref())
        .await
        .unwrap_err();
    assert_eq!(err.code, "lockdown_not_installed");
    assert_eq!(controller.remove_calls(), 1);

    let events = journal_events(&store);
    assert!(events.contains(&"lockdown.applied".to_string()));
    assert!(events.contains(&"lockdown.removed".to_string()));
    assert_no_secrets_anywhere(&store);
}

struct UnsupportedController;

#[async_trait]
impl LockdownController for UnsupportedController {
    async fn apply(
        &self,
        _spec: &ApplyLockdownSpec,
    ) -> Result<ApplyLockdownOutcome, LockdownError> {
        Err(LockdownError::UnsupportedPlatform)
    }
    async fn remove(
        &self,
        _policy_snapshot_json: Option<&str>,
        _keyboard_filter_snapshot_json: Option<&str>,
    ) -> Result<RemoveLockdownOutcome, LockdownError> {
        Err(LockdownError::UnsupportedPlatform)
    }
    async fn enter_maintenance(&self) -> Result<Vec<String>, LockdownError> {
        Err(LockdownError::UnsupportedPlatform)
    }
    async fn relock(&self) -> Result<Vec<String>, LockdownError> {
        Err(LockdownError::UnsupportedPlatform)
    }
    async fn reconcile_startup(
        &self,
        _keyboard_filter_pending: bool,
        _keyboard_filter_snapshot_json: Option<&str>,
    ) -> Result<Vec<String>, LockdownError> {
        Err(LockdownError::UnsupportedPlatform)
    }
    async fn detect(&self) -> Result<DetectionReport, LockdownError> {
        Ok(DetectionReport {
            supported_platform: false,
            edition: None,
            keyboard_filter_enabled: None,
            status_text: "non_windows".into(),
        })
    }
}

#[tokio::test]
async fn unsupported_controller_reports_platform_and_persists_error_state() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let clock = FakeClock::new();
    let controller = UnsupportedController;

    let status = admin_lockdown_status(&store, &controller).await.unwrap();
    assert_eq!(status.lockdown_state, "inactive");
    assert_eq!(status.platform, "non_windows");

    let params = LockdownApplyParams {
        kiosk_exe: KIOSK_EXE.into(),
        maintenance_duration_s: 900,
    };
    let err = apply_lockdown(&store, clock.as_ref(), &controller, &params)
        .await
        .unwrap_err();
    assert_eq!(err.code, "unsupported_platform");
    let rec = load_record(&store).unwrap();
    assert_eq!(rec.lockdown_state, "error");
    assert!(!rec.installed);
    assert!(rec.last_error.is_some());
    let failed: Vec<String> = journal_rows(&store)
        .into_iter()
        .filter(|(event, _)| event == "lockdown.apply_failed")
        .map(|(_, details)| details)
        .collect();
    assert_eq!(failed.len(), 1);
    let value: serde_json::Value = serde_json::from_str(&failed[0]).unwrap();
    assert_eq!(value["category"], "unsupported_platform");
    assert_eq!(value.as_object().unwrap().len(), 1);

    let err = remove_lockdown(&store, clock.as_ref(), &controller)
        .await
        .unwrap_err();
    assert_eq!(err.code, "lockdown_not_installed");
}

// ---------------------------------------------------------------------------
// IPC handlers: client-kind isolation, validation and provisioning
// ---------------------------------------------------------------------------

fn config(dir: &Path) -> Arc<crate::config::Config> {
    Arc::new(crate::config::Config::minimal("http://127.0.0.1:8000", dir.to_path_buf()).unwrap())
}

async fn call(
    handler: &dyn IpcHandler,
    id: &str,
    method: &str,
    params: serde_json::Value,
) -> ggclient_ipc::Response {
    dispatch_request_async(
        handler,
        Request {
            id: id.into(),
            method: method.into(),
            params,
        },
    )
    .await
}

#[tokio::test]
async fn kiosk_handler_requires_provisioning_validates_args_and_rejects_admin_methods() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let clock: Arc<dyn Clock> = FakeClock::new();
    let status = Arc::new(RuntimeStatus::new());
    let controller = FakeController::new();

    // Not provisioned yet: staff methods require provisioning before anything.
    let api = StaffApi::new();
    let api_dyn: Arc<dyn DeviceApi> = api.clone();
    let (runtime, _worker) = MaintenanceRuntime::new(
        Arc::clone(&store),
        Arc::clone(&clock),
        controller.clone(),
        Some(api_dyn),
    );
    let handler = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::new(DevFallbackProtector::new()),
        Arc::clone(&status),
        config(dir.path()),
        Arc::clone(&clock),
    )
    .with_maintenance(runtime.clone());

    let response = call(
        &handler,
        "1",
        "staff_unlock",
        json!({"email": STAFF_EMAIL, "password": STAFF_PASSWORD, "reason": "x"}),
    )
    .await;
    assert!(!response.ok);
    assert_eq!(response.error.unwrap().code, "agent_not_ready");

    let response = call(&handler, "2", "staff_lock", json!({})).await;
    assert_eq!(response.error.unwrap().code, "agent_not_ready");
    let response = call(&handler, "3", "get_lockdown_status", json!({})).await;
    assert_eq!(response.error.unwrap().code, "agent_not_ready");

    // Provision the store and install lockdown state.
    let protector = provision_store(&store);
    save_record(&store, &installed_record("2026-12-20T10:00:00Z", 900));

    // A handler without maintenance wired reports not installed for staff ops
    // but still exposes the read-only kiosk-visible status.
    let bare = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&protector),
        Arc::clone(&status),
        config(dir.path()),
        Arc::clone(&clock),
    );
    let response = call(
        &bare,
        "4",
        "staff_unlock",
        json!({"email": STAFF_EMAIL, "password": STAFF_PASSWORD}),
    )
    .await;
    assert_eq!(response.error.unwrap().code, "lockdown_not_installed");
    let response = call(&bare, "5", "staff_lock", json!({})).await;
    assert_eq!(response.error.unwrap().code, "lockdown_not_installed");
    let response = call(&bare, "6", "get_lockdown_status", json!({})).await;
    assert!(response.ok);
    let result = response.result.unwrap();
    assert_eq!(result["lockdown_state"], "installed");
    assert_eq!(result["maintenance_state"], "idle");
    assert_eq!(result["kiosk_user"], "GGKiosk");
    assert_eq!(result.as_object().unwrap().len(), 4);
    assert!(result.get("kiosk_exe").is_none());
    assert!(result.get("kiosk_sid").is_none());

    // Handler with maintenance runtime: strict argument validation.
    for (method, params) in [
        (
            "staff_unlock",
            json!({"email": STAFF_EMAIL, "password": STAFF_PASSWORD, "extra": 1}),
        ),
        (
            "staff_unlock",
            json!({"email": STAFF_EMAIL, "password": ""}),
        ),
        (
            "staff_unlock",
            json!({"email": "", "password": STAFF_PASSWORD}),
        ),
        (
            "staff_unlock",
            json!({"email": STAFF_EMAIL, "password": STAFF_PASSWORD, "reason": "r".repeat(201)}),
        ),
        ("staff_lock", json!({"unexpected": true})),
        ("staff_unlock", json!({})),
    ] {
        let response = call(&handler, "7", method, params).await;
        assert!(!response.ok, "{method} should fail");
        assert_eq!(response.error.unwrap().code, "invalid_request");
    }
    assert!(api.unlock_requests().is_empty());

    // A kiosk handler rejects admin methods.
    for (index, (method, params)) in [
        ("lockdown_status", json!({})),
        (
            "lockdown_apply",
            json!({"kiosk_exe": KIOSK_EXE, "maintenance_duration_s": 900}),
        ),
        ("lockdown_remove", json!({})),
        ("end_maintenance", json!({})),
    ]
    .into_iter()
    .enumerate()
    {
        let response = call(&handler, &format!("admin-{index}"), method, params).await;
        assert!(!response.ok);
        let err = response.error.unwrap();
        assert_eq!(err.code, "unsupported_method");
        assert!(err.message.contains("kiosk channel"));
    }
    assert_eq!(controller.apply_calls(), 0);
    assert_eq!(controller.remove_calls(), 0);
    assert_eq!(controller.relock_calls(), 0);
}

#[tokio::test]
async fn admin_handler_rejects_kiosk_methods_and_dispatches_lockdown_lifecycle() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let _protector = provision_store(&store);
    let clock: Arc<dyn Clock> = FakeClock::new();
    let controller = FakeController::new();
    let api = StaffApi::new();
    let api_dyn: Arc<dyn DeviceApi> = api.clone();
    let (runtime, _worker) = MaintenanceRuntime::new(
        Arc::clone(&store),
        Arc::clone(&clock),
        controller.clone(),
        Some(api_dyn),
    );
    let admin = AdminIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&clock),
        controller.clone(),
        runtime,
    );
    assert_eq!(admin.client_kind(), "admin");

    // Admin pipe rejects kiosk methods (including shared ping payloads with
    // kiosk-only payload shaping for status methods).
    for (index, (method, params)) in [
        (
            "staff_unlock",
            json!({"email": STAFF_EMAIL, "password": STAFF_PASSWORD}),
        ),
        ("staff_lock", json!({})),
        ("get_lockdown_status", json!({})),
        ("get_status", json!({})),
        ("list_games", json!({})),
        (
            "launch_game",
            json!({"game_id": "44444444-4444-4444-8444-000000000001", "installation_id": "66666666-6666-4666-8666-000000000001"}),
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let response = call(&admin, &format!("kiosk-{index}"), method, params).await;
        assert!(!response.ok, "{method} must be rejected on admin pipe");
        let err = response.error.unwrap();
        assert_eq!(err.code, "unsupported_method");
        assert!(err.message.contains("admin channel"));
    }
    assert!(api.unlock_requests().is_empty());

    // Ping works on both pipes; admin reports the admin enrolment.
    let response = call(&admin, "ping", "ping", json!({})).await;
    assert!(response.ok);
    assert_eq!(response.result.unwrap()["enrolment"], "admin");

    // Status before apply.
    let response = call(&admin, "10", "lockdown_status", json!({})).await;
    assert!(response.ok);
    let status = response.result.unwrap();
    assert_eq!(status["lockdown_state"], "inactive");
    assert_eq!(status["platform"], "windows");

    // Invalid apply params are rejected before reaching the controller.
    let response = call(
        &admin,
        "11",
        "lockdown_apply",
        json!({"kiosk_exe": "relative.exe"}),
    )
    .await;
    assert_eq!(response.error.unwrap().code, "invalid_request");
    let response = call(
        &admin,
        "12",
        "lockdown_apply",
        json!({"kiosk_exe": KIOSK_EXE, "maintenance_duration_s": 60}),
    )
    .await;
    assert_eq!(response.error.unwrap().code, "invalid_request");
    assert_eq!(controller.apply_calls(), 0);

    // Apply uses the default 900s maintenance duration when omitted.
    let response = call(
        &admin,
        "13",
        "lockdown_apply",
        json!({"kiosk_exe": KIOSK_EXE}),
    )
    .await;
    assert!(response.ok);
    let applied = response.result.unwrap();
    assert_eq!(applied["state"], "installed");
    assert_eq!(applied["reboot_required"], false);
    assert_eq!(applied["kiosk_user"], "GGKiosk");
    assert_eq!(applied["kiosk_sid"], "S-1-5-21-1000");
    assert_eq!(applied["kiosk_exe"], KIOSK_EXE);
    assert_eq!(applied["maintenance_duration_s"], 900);
    assert!(applied["actions"].as_array().unwrap().len() == 2);

    // End maintenance when idle.
    let response = call(&admin, "14", "end_maintenance", json!({})).await;
    assert_eq!(response.error.unwrap().code, "no_active_maintenance");

    let response = call(&admin, "15", "lockdown_status", json!({})).await;
    assert!(response.ok);
    let status = response.result.unwrap();
    assert_eq!(status["lockdown_state"], "installed");
    assert_eq!(status["kiosk_exe"], KIOSK_EXE);
    assert_eq!(status["policy_snapshot_present"], true);
    assert_eq!(status["keyboard_filter_snapshot_present"], true);

    // Remove and confirm state cleared.
    let response = call(&admin, "16", "lockdown_remove", json!({})).await;
    assert!(response.ok);
    let removed = response.result.unwrap();
    assert_eq!(removed["state"], "inactive");
    assert_eq!(removed["reboot_required"], true);
    let response = call(&admin, "17", "lockdown_status", json!({})).await;
    assert_eq!(response.result.unwrap()["lockdown_state"], "inactive");
    let response = call(&admin, "18", "lockdown_remove", json!({})).await;
    assert_eq!(response.error.unwrap().code, "lockdown_not_installed");

    // Run the expiry loop briefly to prove it exits cleanly on shutdown even
    // when idle (it ticks on a 5s timer, so shutdown must win immediately).
    let (runtime2, _worker2) = MaintenanceRuntime::new(
        Arc::clone(&store),
        Arc::clone(&clock),
        controller.clone(),
        None,
    );
    let (loop_controller, loop_signal) = ShutdownController::new();
    let loop_task = tokio::spawn(run_maintenance_loop(runtime2, loop_signal));
    tokio::time::sleep(Duration::from_millis(10)).await;
    loop_controller.shutdown();
    tokio::time::timeout(Duration::from_secs(2), loop_task)
        .await
        .expect("maintenance loop shuts down promptly")
        .expect("loop join");
    assert_no_secrets_anywhere(&store);
}
