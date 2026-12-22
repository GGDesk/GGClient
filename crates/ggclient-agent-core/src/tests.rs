use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use ggclient_agent_storage::{ApiState, DevFallbackProtector, SecretProtector, StateStore};
use ggclient_api::{
    AckRequest, ApiError, BranchInfo, DeviceApi, DeviceCommand, DeviceMeResponse, GameAssignment,
    GameInstallationRequest, GameInstallationResponse, HeartbeatRequest, HeartbeatResponse,
    PairRequest, PairResponse, PcSnapshot, TenantInfo, WorkspaceGame, WorkspacePc,
    WorkspaceResponse,
};
use ggclient_ipc::{dispatch_request, IpcHandler, LaunchGameParams, Request, ShutdownController};
use ggclient_updater::{ServiceRestarter, UpdateClient, UpdateSource};
use serde_json::json;
use tempfile::tempdir;
use uuid::Uuid;

use crate::agent::{
    initial_update_delay, provision, run_sync_loop, run_update_loop, run_update_loop_with_schedule,
    sync_once, AgentRuntime,
};
use crate::command::{
    ack_pending_outbox, decide_command, execute_pending_commands, CommandDecision,
    PHASE1_COMMAND_ALLOWLIST, UNSUPPORTED_COMMAND_ERROR,
};
use crate::config::{
    Config, DEFAULT_UPDATE_INTERVAL_S, ENV_API_BASE_URL, ENV_AUTO_UPDATE, ENV_GITHUB_TOKEN,
    ENV_STATE_DIR, ENV_UPDATE_INTERVAL_S, ENV_UPDATE_REPO, ENV_UPDATE_URL, MIN_UPDATE_INTERVAL_S,
};
use crate::error::CoreError;
use crate::heartbeat::{AttemptOutcome, HeartbeatConfig, HeartbeatMachine, MAX_RETRY_AFTER};
use crate::instance::{DevFileInstanceGuard, InstanceGuard};
#[cfg(unix)]
use crate::launch::SystemLauncher;
use crate::launch::{GameLauncher, LaunchError, LaunchReceipt, LaunchSpec};
use crate::status::AgentIpcHandler;
use crate::time::{iso, Clock, FixedJitter, Jitter, RuntimeStatus};
use crate::{lock_store, SharedStore};

const PC_ID: &str = "11111111-1111-4111-8111-111111111111";
const TENANT_ID: &str = "22222222-2222-4222-8222-222222222222";
const BRANCH_ID: &str = "33333333-3333-4333-8333-333333333333";
const GAME_1: &str = "44444444-4444-4444-8444-000000000001";
const GAME_2: &str = "44444444-4444-4444-8444-000000000002";
const CMD_1: &str = "55555555-5555-4555-8555-000000000001";
const CMD_2: &str = "55555555-5555-4555-8555-000000000002";
const CMD_3: &str = "55555555-5555-4555-8555-000000000003";
const TOKEN: &str = "ggdev_super_secret_token_value_0123456789abcdef";

fn uuid(s: &str) -> Uuid {
    Uuid::parse_str(s).expect("valid uuid")
}

fn fixed_now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-12-20T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

struct FakeClock {
    now: Mutex<DateTime<Utc>>,
    mono_ms: AtomicU64,
}

impl FakeClock {
    fn new() -> Self {
        Self {
            now: Mutex::new(fixed_now()),
            mono_ms: AtomicU64::new(1_000),
        }
    }

    fn advance(&self, seconds: i64) {
        let mut guard = self.now.lock().unwrap();
        *guard += chrono::Duration::seconds(seconds);
        self.mono_ms
            .fetch_add((seconds.max(0) as u64) * 1000, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }

    fn mono_ms(&self) -> u64 {
        self.mono_ms.load(Ordering::SeqCst)
    }
}

struct RecordingLauncher {
    calls: Mutex<Vec<LaunchSpec>>,
    fail_kind: Mutex<Option<String>>,
}

impl RecordingLauncher {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            fail_kind: Mutex::new(None),
        })
    }

    fn failing(kind: &str) -> Arc<Self> {
        let launcher = Self::new();
        *launcher.fail_kind.lock().unwrap() = Some(kind.to_string());
        launcher
    }

    fn calls(&self) -> Vec<LaunchSpec> {
        self.calls.lock().unwrap().clone()
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

impl GameLauncher for RecordingLauncher {
    fn launch(&self, spec: &LaunchSpec) -> Result<LaunchReceipt, LaunchError> {
        self.calls.lock().unwrap().push(spec.clone());
        if let Some(kind) = self.fail_kind.lock().unwrap().clone() {
            return Err(LaunchError::Spawn { kind });
        }
        Ok(LaunchReceipt { pid: Some(4242) })
    }
}

#[derive(Default)]
struct FakeApi {
    heartbeat_queue: Mutex<VecDeque<Result<HeartbeatResponse, ApiError>>>,
    heartbeat_requests: Mutex<Vec<HeartbeatRequest>>,
    me_queue: Mutex<VecDeque<Result<DeviceMeResponse, ApiError>>>,
    pair_queue: Mutex<VecDeque<Result<PairResponse, ApiError>>>,
    pair_calls: Mutex<Vec<PairRequest>>,
    ack_queue: Mutex<VecDeque<Result<DeviceCommand, ApiError>>>,
    ack_calls: Mutex<Vec<(Uuid, AckRequest)>>,
    workspace_queue: Mutex<VecDeque<Result<WorkspaceResponse, ApiError>>>,
    install_queue: Mutex<VecDeque<Result<GameInstallationResponse, ApiError>>>,
    install_calls: Mutex<Vec<(String, GameInstallationRequest)>>,
    calls: Mutex<Vec<String>>,
}

impl FakeApi {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn push_heartbeat(&self, result: Result<HeartbeatResponse, ApiError>) {
        self.heartbeat_queue.lock().unwrap().push_back(result);
    }

    fn push_me(&self, result: Result<DeviceMeResponse, ApiError>) {
        self.me_queue.lock().unwrap().push_back(result);
    }

    fn push_pair(&self, result: Result<PairResponse, ApiError>) {
        self.pair_queue.lock().unwrap().push_back(result);
    }

    fn pair_calls(&self) -> Vec<PairRequest> {
        self.pair_calls.lock().unwrap().clone()
    }

    fn push_ack(&self, result: Result<DeviceCommand, ApiError>) {
        self.ack_queue.lock().unwrap().push_back(result);
    }

    fn push_workspace(&self, result: Result<WorkspaceResponse, ApiError>) {
        self.workspace_queue.lock().unwrap().push_back(result);
    }

    fn push_install(&self, result: Result<GameInstallationResponse, ApiError>) {
        self.install_queue.lock().unwrap().push_back(result);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

fn ack_ok(command_id: Uuid) -> DeviceCommand {
    DeviceCommand {
        id: command_id,
        pc_id: uuid(PC_ID),
        command_type: "sync_games".into(),
        payload: json!({}),
        status: "acknowledged".into(),
        created_at: None,
        sent_at: None,
        acknowledged_at: Some(iso(fixed_now())),
        result: None,
    }
}

#[async_trait]
impl DeviceApi for FakeApi {
    async fn heartbeat(&self, request: HeartbeatRequest) -> Result<HeartbeatResponse, ApiError> {
        self.calls.lock().unwrap().push("heartbeat".into());
        self.heartbeat_requests.lock().unwrap().push(request);
        self.heartbeat_queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Err(ApiError::Network {
                    message: "fake heartbeat queue is empty".into(),
                })
            })
    }

    async fn me(&self) -> Result<DeviceMeResponse, ApiError> {
        self.calls.lock().unwrap().push("me".into());
        self.me_queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Err(ApiError::Network {
                    message: "fake me queue is empty".into(),
                })
            })
    }

    async fn pair(&self, request: PairRequest) -> Result<PairResponse, ApiError> {
        self.calls.lock().unwrap().push("pair".into());
        self.pair_calls.lock().unwrap().push(request);
        self.pair_queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Err(ApiError::Config {
                    message: "fake pair queue is empty".into(),
                })
            })
    }

    async fn ack_command(
        &self,
        command_id: Uuid,
        request: AckRequest,
    ) -> Result<DeviceCommand, ApiError> {
        self.calls.lock().unwrap().push(format!("ack:{command_id}"));
        self.ack_calls.lock().unwrap().push((command_id, request));
        self.ack_queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Err(ApiError::Network {
                    message: "fake ack queue is empty".into(),
                })
            })
    }

    async fn workspace(&self) -> Result<WorkspaceResponse, ApiError> {
        self.calls.lock().unwrap().push("workspace".into());
        self.workspace_queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Err(ApiError::Network {
                    message: "fake workspace queue is empty".into(),
                })
            })
    }

    async fn report_game_installation(
        &self,
        game_id: &str,
        request: GameInstallationRequest,
    ) -> Result<GameInstallationResponse, ApiError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("install:{game_id}"));
        self.install_calls
            .lock()
            .unwrap()
            .push((game_id.to_string(), request));
        self.install_queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| {
                Err(ApiError::Config {
                    message: "fake install queue is empty".into(),
                })
            })
    }
}

fn make_me(status: &str, game_count: usize, pending: &[(&str, &str)]) -> DeviceMeResponse {
    let mut games = Vec::new();
    for index in 0..game_count {
        let game_id = if index == 0 {
            uuid(GAME_1)
        } else if index == 1 {
            uuid(GAME_2)
        } else {
            Uuid::from_u128(0x4444_4444_4444_8444_0000_0000_0000_0000 + index as u128 + 1)
        };
        games.push(GameAssignment {
            pc_id: uuid(PC_ID),
            game_id,
            name: format!("Game {}", index + 1),
            artwork_url: Some(format!("/uploads/games/{index}.png")),
            description: None,
            enabled: true,
            exe_path: Some(format!("C:\\Games\\game{index}.exe")),
            launch_args: Some("-windowed".into()),
            working_dir: Some("C:\\Games".into()),
            is_installed: true,
            updated_at: Some("2026-12-20T09:00:00Z".into()),
        });
    }
    let pending_commands = pending
        .iter()
        .map(|(id, command_type)| DeviceCommand {
            id: uuid(id),
            pc_id: uuid(PC_ID),
            command_type: (*command_type).to_string(),
            payload: json!({}),
            status: "pending".into(),
            created_at: Some("2026-12-20T09:59:00Z".into()),
            sent_at: None,
            acknowledged_at: None,
            result: None,
        })
        .collect();
    DeviceMeResponse {
        pc: PcSnapshot {
            id: uuid(PC_ID),
            tenant_id: uuid(TENANT_ID),
            branch_id: uuid(BRANCH_ID),
            name: "Real-PC-1".into(),
            status: status.into(),
            is_simulated: false,
            enrolled: true,
            hardware_info: json!({"cpu": "Ryzen"}),
            agent_version: Some("0.1.0".into()),
            last_heartbeat_at: Some("2026-12-20T09:59:50Z".into()),
            enabled: true,
            maintenance_mode: false,
            active_session: None,
            created_at: Some("2026-12-20T09:00:00Z".into()),
            updated_at: Some("2026-12-20T09:59:00Z".into()),
            games,
        },
        pending_commands,
        tenant: Some(TenantInfo {
            id: TENANT_ID.into(),
            name: "Neon Arcade".into(),
            slug: "neon-arcade".into(),
            currency: Some("USD".into()),
            timezone: Some("UTC".into()),
        }),
        branch: Some(BranchInfo {
            id: BRANCH_ID.into(),
            name: "Downtown".into(),
        }),
    }
}

fn open_store(dir: &std::path::Path) -> SharedStore {
    Arc::new(Mutex::new(StateStore::open_in_dir(dir).unwrap()))
}

fn test_config(dir: &std::path::Path) -> Config {
    Config::minimal("http://127.0.0.1:8000", dir.to_path_buf()).unwrap()
}

fn heartbeat_ok(status: &str, received_at: &str) -> HeartbeatResponse {
    HeartbeatResponse {
        pc_id: uuid(PC_ID),
        status: status.into(),
        received_at: received_at.into(),
    }
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

#[test]
fn config_loads_toml_env_overrides_and_normalizes_api_base_url() {
    let dir = tempdir().unwrap();
    let config_path = dir.path().join("agent.toml");
    std::fs::write(
        &config_path,
        r#"
api_base_url = "http://127.0.0.1:8000/api/v1/"
state_dir = "state-from-file"
heartbeat_interval_s = 30
sync_interval_s = 45
min_backoff_s = 1
max_backoff_s = 60
credential_invalid_backoff_s = 300
jitter_fraction = 0.2
log_max_files = 5
pipe_name = "\\\\.\\pipe\\ggclient-agent"
kiosk_sid = "S-1-5-21-1000"
kiosk_exe = "C:\\Program Files\\GGClient\\Kiosk\\ggclient-kiosk.exe"
"#,
    )
    .unwrap();

    let config = Config::load_with_env(&config_path, |_| None).unwrap();
    assert_eq!(config.api_base_url, "http://127.0.0.1:8000/api/v1");
    assert_eq!(
        config.state_dir,
        Some(std::path::PathBuf::from("state-from-file"))
    );
    assert_eq!(config.sync_interval_s, 45);
    assert_eq!(config.heartbeat_config().interval, Duration::from_secs(30));
    assert_eq!(
        config.heartbeat_config().max_backoff,
        Duration::from_secs(60)
    );

    let env_dir = dir.path().join("env-state");
    let env_dir_string = env_dir.to_string_lossy().to_string();
    let overridden = Config::load_with_env(&config_path, |key| match key {
        ENV_API_BASE_URL => Some("https://api.ggdesk.example/".into()),
        ENV_STATE_DIR => Some(env_dir_string.clone()),
        _ => None,
    })
    .unwrap();
    assert_eq!(overridden.api_base_url, "https://api.ggdesk.example");
    assert_eq!(overridden.state_dir, Some(env_dir.clone()));
    assert_eq!(overridden.state_dir(), env_dir);

    // Missing TOML file = defaults, which are invalid until api_base_url is set.
    let missing = dir.path().join("missing.toml");
    assert!(Config::load_with_env(&missing, |_| None).is_err());
    let from_env = Config::load_with_env(&missing, |key| match key {
        ENV_API_BASE_URL => Some("http://127.0.0.1:9000/api/v1".into()),
        ENV_STATE_DIR => Some(dir.path().join("s").to_string_lossy().to_string()),
        _ => None,
    })
    .unwrap();
    assert_eq!(from_env.api_base_url, "http://127.0.0.1:9000/api/v1");
    assert_eq!(from_env.heartbeat_interval_s, 30);
    assert_eq!(from_env.credential_invalid_backoff_s, 300);
}

#[test]
fn config_rejects_invalid_values() {
    let base = || Config::minimal("http://127.0.0.1:8000", "/tmp/state".into()).unwrap();

    type ConfigMutator = (&'static str, Box<dyn Fn(&mut Config)>);
    let cases: Vec<ConfigMutator> = vec![
        ("empty api url", Box::new(|c| c.api_base_url.clear())),
        (
            "bad scheme",
            Box::new(|c| c.api_base_url = "ftp://example.com".into()),
        ),
        (
            "missing host",
            Box::new(|c| c.api_base_url = "http:///api/v1".into()),
        ),
        (
            "credentials in url",
            Box::new(|c| c.api_base_url = "http://user:pass@example.com".into()),
        ),
        (
            "query in url",
            Box::new(|c| c.api_base_url = "http://example.com?x=1".into()),
        ),
        (
            "wrong path",
            Box::new(|c| c.api_base_url = "http://example.com/foo".into()),
        ),
        ("heartbeat zero", Box::new(|c| c.heartbeat_interval_s = 0)),
        (
            "heartbeat too large",
            Box::new(|c| c.heartbeat_interval_s = 3601),
        ),
        ("sync zero", Box::new(|c| c.sync_interval_s = 0)),
        ("min backoff zero", Box::new(|c| c.min_backoff_s = 0)),
        ("max below min", Box::new(|c| c.max_backoff_s = 0)),
        (
            "credential invalid out of range",
            Box::new(|c| c.credential_invalid_backoff_s = 0),
        ),
        ("jitter negative", Box::new(|c| c.jitter_fraction = -0.1)),
        ("jitter too big", Box::new(|c| c.jitter_fraction = 0.6)),
        ("jitter NaN", Box::new(|c| c.jitter_fraction = f64::NAN)),
        ("log files zero", Box::new(|c| c.log_max_files = 0)),
        (
            "bad pipe name",
            Box::new(|c| c.pipe_name = Some("not-a-pipe".into())),
        ),
        (
            "empty kiosk sid",
            Box::new(|c| c.kiosk_sid = Some("  ".into())),
        ),
        (
            "empty kiosk exe",
            Box::new(|c| c.kiosk_exe = Some("".into())),
        ),
        (
            "empty state dir",
            Box::new(|c| c.state_dir = Some(std::path::PathBuf::new())),
        ),
    ];
    for (name, mutate) in cases {
        let mut config = base();
        mutate(&mut config);
        assert!(
            config.validate().is_err(),
            "expected validation failure for {name}"
        );
    }
    assert!(base().validate().is_ok());
}

#[test]
fn config_rejects_unknown_toml_fields() {
    let result = Config::from_toml_str(
        r#"
api_base_url = "http://127.0.0.1:8000"
device_token = "must-not-be-config"
"#,
    );
    let err = result.unwrap_err();
    assert!(matches!(err, CoreError::Config(_)));

    let token_in_toml = Config::from_toml_str(
        r#"
api_base_url = "http://127.0.0.1:8000"
github_token = "must-not-be-in-config"
"#,
    );
    assert!(
        token_in_toml.is_err(),
        "GitHub token must only come from the environment"
    );
}

#[test]
fn config_update_defaults_clamps_validation_and_debug_redaction() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("missing.toml");
    let defaults = Config::load_with_env(&missing, |key| match key {
        ENV_API_BASE_URL => Some("http://127.0.0.1:8000".into()),
        _ => None,
    })
    .unwrap();
    assert!(defaults.auto_update);
    assert_eq!(defaults.update_interval_s, DEFAULT_UPDATE_INTERVAL_S);
    assert_eq!(defaults.update_interval_s, 86_400);
    assert_eq!(defaults.update_url, None);
    assert_eq!(defaults.update_repo, None);
    assert_eq!(defaults.github_token, None);
    assert_eq!(defaults.update_source().unwrap().kind(), "github_release");

    let overridden = Config::load_with_env(&missing, |key| match key {
        ENV_API_BASE_URL => Some("http://127.0.0.1:8000".into()),
        ENV_AUTO_UPDATE => Some("false".into()),
        ENV_UPDATE_INTERVAL_S => Some("100".into()),
        ENV_UPDATE_URL => Some("https://updates.example.test/manifest.json".into()),
        ENV_UPDATE_REPO => Some("fork/GGClient".into()),
        ENV_GITHUB_TOKEN => Some("ghp_secret_token_value".into()),
        _ => None,
    })
    .unwrap();
    assert!(!overridden.auto_update);
    assert_eq!(overridden.update_interval_s, MIN_UPDATE_INTERVAL_S);
    assert_eq!(overridden.update_interval_s, 3_600);
    assert_eq!(overridden.update_interval().as_secs(), 3_600);
    assert_eq!(
        overridden.update_url.as_deref(),
        Some("https://updates.example.test/manifest.json")
    );
    assert_eq!(overridden.update_repo.as_deref(), Some("fork/GGClient"));
    assert_eq!(
        overridden.github_token.as_deref(),
        Some("ghp_secret_token_value")
    );
    let debug = format!("{overridden:?}");
    assert!(!debug.contains("ghp_secret_token_value"), "{debug}");
    assert!(!debug.contains("updates.example.test"), "{debug}");
    assert!(!debug.contains("fork/GGClient"), "{debug}");
    assert!(debug.contains("<redacted>"), "{debug}");
    assert_eq!(
        overridden.update_source().unwrap().kind(),
        "custom_manifest"
    );

    let high = Config::load_with_env(&missing, |key| match key {
        ENV_API_BASE_URL => Some("http://127.0.0.1:8000".into()),
        ENV_AUTO_UPDATE => Some("true".into()),
        ENV_UPDATE_INTERVAL_S => Some("7200".into()),
        _ => None,
    })
    .unwrap();
    assert!(high.auto_update);
    assert_eq!(high.update_interval_s, 7200);

    for (key, value) in [
        (ENV_AUTO_UPDATE, "maybe"),
        (ENV_UPDATE_INTERVAL_S, "not-a-number"),
        (ENV_UPDATE_URL, "http://example.test/manifest.json"),
        (ENV_UPDATE_REPO, "not-a-repo"),
        (ENV_GITHUB_TOKEN, "bad token with spaces"),
    ] {
        let result = Config::load_with_env(&missing, |k| match k {
            ENV_API_BASE_URL => Some("http://127.0.0.1:8000".into()),
            _ if k == key => Some(value.into()),
            _ => None,
        });
        assert!(
            result.is_err(),
            "expected hard config error for {key}={value:?}"
        );
    }

    let mut github = Config::minimal("http://127.0.0.1:8000", dir.path().to_path_buf()).unwrap();
    github.update_repo = Some("fork/GGClient".into());
    github.github_token = Some("ghp_secret_token_value".into());
    github.normalize_and_validate().unwrap();
    let github_source = github.update_source().unwrap();
    assert_eq!(github_source.kind(), "github_release");
    let source_debug = format!("{github_source:?}");
    assert!(!source_debug.contains("ghp_secret_token_value"));
    assert!(!source_debug.contains("fork/GGClient"));
}

struct NoopRestarter;

#[async_trait]
impl ServiceRestarter for NoopRestarter {
    async fn restart(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Local custom-manifest server for update-loop wake-up tests. Every request
/// receives the current version so the updater stops after metadata (no
/// executable download); each handled request signals a channel.
fn spawn_current_version_manifest_server(
    requests: usize,
) -> (
    String,
    tokio::sync::mpsc::UnboundedReceiver<()>,
    std::thread::JoinHandle<()>,
) {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let addr_for_server = addr.clone();
    let server = std::thread::spawn(move || {
        for _ in 0..requests {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = vec![0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let request = String::from_utf8_lossy(&buf[..n]);
            let path = request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or("");
            assert_eq!(path, "/manifest.json");
            let body = format!(
                r#"{{"version":"{}","exe_url":"http://{addr_for_server}/exe","sha256":"{}"}}"#,
                env!("CARGO_PKG_VERSION"),
                "0".repeat(64)
            );
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(body.as_bytes()).unwrap();
            stream.flush().unwrap();
            let _ = tx.send(());
        }
    });
    (format!("http://{addr}/manifest.json"), rx, server)
}

fn update_loop_runtime(config: Config, updater: Arc<UpdateClient>) -> AgentRuntime {
    let store = open_store(config.state_dir().as_path());
    AgentRuntime::new(
        config,
        store,
        None,
        Arc::new(DevFallbackProtector::new()),
        Arc::new(FakeClock::new()),
        Arc::new(FixedJitter::midpoint()),
        json!({}),
        Arc::new(RuntimeStatus::new()),
    )
    .with_update(updater, Arc::new(NoopRestarter))
}

#[tokio::test]
async fn update_trigger_skips_initial_delay_wait() {
    let dir = tempdir().unwrap();
    let (manifest_url, mut requests, server) = spawn_current_version_manifest_server(1);
    let config = test_config(dir.path());
    let updater =
        Arc::new(UpdateClient::new(UpdateSource::custom(&manifest_url).unwrap()).unwrap());
    let runtime = update_loop_runtime(config, Arc::clone(&updater));
    let trigger = runtime
        .update_trigger()
        .expect("auto-update enabled with updater configured");
    let (controller, signal) = ShutdownController::new();
    let loop_runtime = runtime.clone();
    let loop_updater = Arc::clone(&updater);
    let update_task = tokio::spawn(async move {
        run_update_loop_with_schedule(
            &loop_runtime,
            loop_updater.as_ref(),
            signal,
            Duration::from_secs(60),
            Duration::from_secs(3600),
        )
        .await;
    });

    // The loop is waiting in its long initial delay, so no request arrives.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(requests.try_recv().is_err());

    let started = tokio::time::Instant::now();
    trigger.request();
    tokio::time::timeout(Duration::from_secs(3), requests.recv())
        .await
        .expect("trigger must wake the update loop before the initial delay")
        .expect("manifest server channel open");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "triggered check must run promptly, took {:?}",
        started.elapsed()
    );
    assert!(!trigger.is_pending(), "trigger is cleared for the check");

    controller.shutdown();
    tokio::time::timeout(Duration::from_secs(3), update_task)
        .await
        .expect("update loop stops promptly after trigger")
        .unwrap();
    server.join().unwrap();
}

#[tokio::test]
async fn update_loop_shutdown_interrupts_long_initial_wait() {
    let dir = tempdir().unwrap();
    let updater = Arc::new(
        UpdateClient::new(UpdateSource::custom("http://127.0.0.1:1/manifest.json").unwrap())
            .unwrap(),
    );
    let runtime = update_loop_runtime(test_config(dir.path()), Arc::clone(&updater));
    let (controller, signal) = ShutdownController::new();
    let loop_updater = Arc::clone(&updater);
    let update_task = tokio::spawn(async move {
        run_update_loop_with_schedule(
            &runtime,
            loop_updater.as_ref(),
            signal,
            Duration::from_secs(3600),
            Duration::from_secs(3600),
        )
        .await;
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !update_task.is_finished(),
        "loop should still be waiting in its initial delay"
    );

    let started = tokio::time::Instant::now();
    controller.shutdown();
    tokio::time::timeout(Duration::from_secs(3), update_task)
        .await
        .expect("update loop stops promptly during initial delay")
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown took too long during initial wait: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn update_trigger_wakes_interval_wait() {
    let dir = tempdir().unwrap();
    let (manifest_url, mut requests, server) = spawn_current_version_manifest_server(2);
    let config = test_config(dir.path());
    let updater =
        Arc::new(UpdateClient::new(UpdateSource::custom(&manifest_url).unwrap()).unwrap());
    let runtime = update_loop_runtime(config, Arc::clone(&updater));
    let trigger = runtime
        .update_trigger()
        .expect("auto-update enabled with updater configured");
    let (controller, signal) = ShutdownController::new();
    let loop_runtime = runtime.clone();
    let loop_updater = Arc::clone(&updater);
    let update_task = tokio::spawn(async move {
        run_update_loop_with_schedule(
            &loop_runtime,
            loop_updater.as_ref(),
            signal,
            Duration::from_millis(5),
            Duration::from_secs(3600),
        )
        .await;
    });

    tokio::time::timeout(Duration::from_secs(3), requests.recv())
        .await
        .expect("initial scheduled check must run")
        .expect("manifest server channel open");
    // Let the first check finish and enter the 1 h interval wait.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(requests.try_recv().is_err());

    let started = tokio::time::Instant::now();
    trigger.request();
    tokio::time::timeout(Duration::from_secs(3), requests.recv())
        .await
        .expect("trigger must wake the update loop before the interval elapses")
        .expect("manifest server channel open");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "triggered interval check must run promptly, took {:?}",
        started.elapsed()
    );

    controller.shutdown();
    tokio::time::timeout(Duration::from_secs(3), update_task)
        .await
        .expect("update loop stops promptly after interval trigger")
        .unwrap();
    server.join().unwrap();
}

#[tokio::test]
async fn update_trigger_is_shared_only_when_auto_update_is_configured() {
    let dir = tempdir().unwrap();
    let updater = Arc::new(
        UpdateClient::new(UpdateSource::custom("http://127.0.0.1:1/manifest.json").unwrap())
            .unwrap(),
    );
    let enabled = update_loop_runtime(test_config(dir.path()), Arc::clone(&updater));
    let trigger = enabled
        .update_trigger()
        .expect("enabled runtime exposes trigger");
    trigger.request();
    assert!(trigger.is_pending());
    assert!(trigger.take_pending());
    assert!(!trigger.take_pending());

    let disabled_dir = tempdir().unwrap();
    let mut disabled_config = test_config(disabled_dir.path());
    disabled_config.auto_update = false;
    let disabled = update_loop_runtime(disabled_config, Arc::clone(&updater));
    assert!(
        disabled.update_trigger().is_none(),
        "disabled auto-update must not expose a wake-up handle"
    );

    let unconfigured_dir = tempdir().unwrap();
    let no_updater_store = open_store(unconfigured_dir.path());
    let unconfigured = AgentRuntime::new(
        test_config(unconfigured_dir.path()),
        no_updater_store,
        None,
        Arc::new(DevFallbackProtector::new()),
        Arc::new(FakeClock::new()),
        Arc::new(FixedJitter::midpoint()),
        json!({}),
        Arc::new(RuntimeStatus::new()),
    );
    assert!(
        unconfigured.update_trigger().is_none(),
        "runtime without an updater must not expose a wake-up handle"
    );
}

#[tokio::test]
async fn ipc_check_for_updates_requests_runtime_trigger_only_when_enabled() {
    use ggclient_ipc::{dispatch_request_async, Response};

    async fn request(handler: &AgentIpcHandler, params: serde_json::Value) -> Response {
        dispatch_request_async(
            handler,
            Request {
                id: "update".into(),
                method: "check_for_updates".into(),
                params,
            },
        )
        .await
    }

    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = Arc::new(test_config(dir.path()));
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let updater = Arc::new(
        UpdateClient::new(UpdateSource::custom("http://127.0.0.1:1/manifest.json").unwrap())
            .unwrap(),
    );
    let runtime = AgentRuntime::new(
        (*config).clone(),
        Arc::clone(&store),
        None,
        Arc::clone(&protector),
        Arc::clone(&clock),
        Arc::new(FixedJitter::midpoint()),
        json!({}),
        Arc::new(RuntimeStatus::new()),
    )
    .with_update(Arc::clone(&updater), Arc::new(NoopRestarter));
    let trigger = runtime.update_trigger().expect("configured trigger");

    let handler = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&protector),
        Arc::new(RuntimeStatus::new()),
        Arc::clone(&config),
        Arc::clone(&clock),
    )
    .with_update_trigger(Arc::clone(&trigger));

    let resp = request(&handler, json!({})).await;
    assert!(resp.ok, "{:?}", resp.error);
    assert_eq!(resp.result, Some(json!({ "triggered": true })));
    assert!(trigger.is_pending());

    // A kiosk cannot smuggle params through the update trigger.
    assert!(trigger.take_pending());
    let bad = request(&handler, json!({ "force": true })).await;
    assert!(!bad.ok);
    assert_eq!(bad.error.unwrap().code, "invalid_request");
    assert!(
        !trigger.is_pending(),
        "invalid params must not wake the loop"
    );

    // Without a shared trigger (for example an unwired handler or a runtime
    // with updates disabled), the request is a safe no-op.
    let plain = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&protector),
        Arc::new(RuntimeStatus::new()),
        Arc::clone(&config),
        Arc::clone(&clock),
    );
    let resp = request(&plain, json!({})).await;
    assert!(resp.ok, "{:?}", resp.error);
    assert_eq!(resp.result, Some(json!({ "triggered": false })));

    let mut disabled_config = test_config(dir.path());
    disabled_config.auto_update = false;
    let disabled_handler = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&protector),
        Arc::new(RuntimeStatus::new()),
        Arc::new(disabled_config),
        Arc::clone(&clock),
    )
    .with_update_trigger(Arc::clone(&trigger));
    let resp = request(&disabled_handler, json!({})).await;
    assert!(resp.ok, "{:?}", resp.error);
    assert_eq!(resp.result, Some(json!({ "triggered": false })));
    assert!(
        !trigger.is_pending(),
        "disabled auto-update must not wake the loop"
    );
}

#[test]
fn update_initial_delay_is_short_with_jitter() {
    assert_eq!(initial_update_delay(0.0, 0.0), Duration::from_secs(10));
    assert_eq!(initial_update_delay(0.2, 0.0), Duration::from_secs(8));
    assert_eq!(initial_update_delay(0.2, 0.5), Duration::from_secs(10));
    assert_eq!(initial_update_delay(0.2, 1.0), Duration::from_secs(12));
}

// ---------------------------------------------------------------------------
// Single-instance guard
// ---------------------------------------------------------------------------

#[test]
fn dev_instance_guard_is_exclusive_and_reusable_after_drop() {
    let dir = tempdir().unwrap();
    let guard = DevFileInstanceGuard::new(dir.path());
    let first = guard.acquire().unwrap();
    let err = match guard.acquire() {
        Ok(_) => panic!("second instance must be rejected"),
        Err(err) => err,
    };
    assert!(matches!(err, CoreError::Instance(_)), "got {err:?}");
    assert!(!guard.lock_path().as_os_str().is_empty());
    drop(first);
    let second = guard.acquire().unwrap();
    drop(second);
}

// ---------------------------------------------------------------------------
// Heartbeat / backoff state machine (fake clock + fake transport)
// ---------------------------------------------------------------------------

fn heartbeat_config(jitter_fraction: f64) -> HeartbeatConfig {
    HeartbeatConfig {
        interval: Duration::from_secs(30),
        min_backoff: Duration::from_secs(1),
        max_backoff: Duration::from_secs(60),
        credential_invalid_backoff: Duration::from_secs(300),
        jitter_fraction,
    }
}

#[tokio::test]
async fn heartbeat_success_resets_state_and_schedules_30s_with_jitter() {
    let clock = FakeClock::new();
    let api = FakeApi::new();
    api.push_heartbeat(Ok(heartbeat_ok("available", "2026-12-20T10:00:01Z")));
    let machine = HeartbeatMachine::new(
        heartbeat_config(0.2),
        Arc::new(FixedJitter::midpoint()) as Arc<dyn Jitter>,
    );
    let mut state = ApiState {
        consecutive_failures: 5,
        credential_state: "unknown".into(),
        ..ApiState::default()
    };
    let request = HeartbeatRequest {
        agent_version: Some("0.1.0".into()),
        hardware_info: Some(json!({"os": "linux"})),
    };
    let step = machine
        .attempt(api.as_ref(), &mut state, &clock, &request)
        .await;
    assert_eq!(step.outcome, AttemptOutcome::Success);
    // Midpoint jitter (unit 0.5) yields exactly the configured interval.
    assert_eq!(step.delay, Duration::from_secs(30));
    assert_eq!(state.consecutive_failures, 0);
    assert_eq!(state.credential_state, "ok");
    assert_eq!(state.last_status.as_deref(), Some("available"));
    assert_eq!(
        state.last_heartbeat_server_received_at.as_deref(),
        Some("2026-12-20T10:00:01Z")
    );
    assert_eq!(
        state.last_heartbeat_request_at.as_deref(),
        Some(iso(fixed_now()).as_str())
    );
    assert_eq!(
        state.next_retry_at.as_deref(),
        Some(iso(step.next_retry_at).as_str())
    );
    assert_eq!(
        step.next_retry_at,
        fixed_now() + chrono::Duration::seconds(30)
    );
    let requests = api.heartbeat_requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].agent_version.as_deref(), Some("0.1.0"));
    assert_eq!(requests[0].hardware_info, Some(json!({"os": "linux"})));
}

#[test]
fn heartbeat_cadence_jitter_stays_within_configured_band() {
    let lowest = HeartbeatMachine::new(
        heartbeat_config(0.2),
        Arc::new(FixedJitter(0.0)) as Arc<dyn Jitter>,
    );
    let highest = HeartbeatMachine::new(
        heartbeat_config(0.2),
        Arc::new(FixedJitter(1.0)) as Arc<dyn Jitter>,
    );
    assert_eq!(lowest.next_heartbeat_delay(), Duration::from_secs(24));
    assert_eq!(highest.next_heartbeat_delay(), Duration::from_secs(36));
}

#[tokio::test]
async fn heartbeat_exponential_backoff_1s_to_60s_with_fake_transport() {
    let clock = FakeClock::new();
    let api = FakeApi::new();
    for _ in 0..8 {
        api.push_heartbeat(Err(ApiError::Server {
            status: 500,
            code: "internal_error".into(),
            message: "Oops".into(),
            retry_after: None,
        }));
    }
    api.push_heartbeat(Ok(heartbeat_ok("available", "2026-12-20T10:05:00Z")));
    // jitter_fraction = 0 and midpoint unit keep delays deterministic.
    let machine = HeartbeatMachine::new(
        heartbeat_config(0.0),
        Arc::new(FixedJitter::midpoint()) as Arc<dyn Jitter>,
    );
    let mut state = ApiState::default();
    let request = HeartbeatRequest {
        agent_version: Some("0.1.0".into()),
        hardware_info: None,
    };
    let expected = [1_u64, 2, 4, 8, 16, 32, 60, 60];
    for (index, expected_secs) in expected.iter().enumerate() {
        let step = machine
            .attempt(api.as_ref(), &mut state, &clock, &request)
            .await;
        assert_eq!(step.outcome, AttemptOutcome::Retry);
        assert_eq!(step.error_code.as_deref(), Some("internal_error"));
        assert_eq!(step.delay, Duration::from_secs(*expected_secs));
        assert_eq!(state.consecutive_failures as usize, index + 1);
        assert_eq!(
            state.next_retry_at.as_deref(),
            Some(iso(fixed_now() + chrono::Duration::seconds(*expected_secs as i64)).as_str())
        );
        assert_eq!(
            state.last_heartbeat_request_at.as_deref(),
            Some(iso(fixed_now()).as_str())
        );
        // Non-401 failures before any success leave credential state unknown.
        assert_eq!(state.credential_state, "unknown");
    }
    let step = machine
        .attempt(api.as_ref(), &mut state, &clock, &request)
        .await;
    assert_eq!(step.outcome, AttemptOutcome::Success);
    assert_eq!(state.consecutive_failures, 0);
    assert_eq!(state.credential_state, "ok");
    assert_eq!(state.last_status.as_deref(), Some("available"));
    assert_eq!(step.delay, Duration::from_secs(30));
    assert_eq!(api.calls().len(), 9);
}

#[test]
fn heartbeat_backoff_jitter_never_exceeds_cap() {
    let high = HeartbeatMachine::new(
        heartbeat_config(0.2),
        Arc::new(FixedJitter(1.0)) as Arc<dyn Jitter>,
    );
    // 2^6 * 1s = 64s raw is capped at 60s; jitter is capped by max_backoff too.
    assert_eq!(high.backoff_delay(7), Duration::from_secs(60));
    assert_eq!(high.backoff_delay(60), Duration::from_secs(60));
    let low = HeartbeatMachine::new(
        heartbeat_config(0.2),
        Arc::new(FixedJitter(0.0)) as Arc<dyn Jitter>,
    );
    assert_eq!(low.backoff_delay(1), Duration::from_millis(800));
    assert_eq!(low.backoff_delay(7), Duration::from_secs(48));
}

#[tokio::test]
async fn heartbeat_honours_retry_after_and_clamps_absurd_values() {
    let clock = FakeClock::new();
    let api = FakeApi::new();
    api.push_heartbeat(Err(ApiError::RateLimited {
        code: "rate_limited".into(),
        message: "Slow down".into(),
        retry_after: Some(Duration::from_secs(7)),
    }));
    api.push_heartbeat(Err(ApiError::Server {
        status: 503,
        code: "unavailable".into(),
        message: "Maintenance".into(),
        retry_after: Some(Duration::from_secs(120)),
    }));
    api.push_heartbeat(Err(ApiError::Server {
        status: 502,
        code: "bad_gateway".into(),
        message: "Proxy".into(),
        retry_after: Some(Duration::from_secs(1_000_000)),
    }));
    let machine = HeartbeatMachine::new(
        heartbeat_config(0.0),
        Arc::new(FixedJitter::midpoint()) as Arc<dyn Jitter>,
    );
    let mut state = ApiState::default();
    let request = HeartbeatRequest {
        agent_version: None,
        hardware_info: None,
    };

    let first = machine
        .attempt(api.as_ref(), &mut state, &clock, &request)
        .await;
    assert_eq!(first.outcome, AttemptOutcome::Retry);
    assert_eq!(first.delay, Duration::from_secs(7));
    assert_eq!(first.retry_after, Some(Duration::from_secs(7)));

    let second = machine
        .attempt(api.as_ref(), &mut state, &clock, &request)
        .await;
    assert_eq!(second.delay, Duration::from_secs(120));
    assert_eq!(state.consecutive_failures, 2);

    let third = machine
        .attempt(api.as_ref(), &mut state, &clock, &request)
        .await;
    assert_eq!(third.delay, MAX_RETRY_AFTER);
    assert_eq!(state.consecutive_failures, 3);
}

#[tokio::test]
async fn heartbeat_401_sets_credential_invalid_with_5_minute_backoff() {
    let clock = FakeClock::new();
    let api = FakeApi::new();
    api.push_heartbeat(Err(ApiError::Unauthorized {
        code: "unauthorized".into(),
        message: "Invalid device token".into(),
    }));
    api.push_heartbeat(Ok(heartbeat_ok("maintenance", "2026-12-20T10:05:01Z")));
    let machine = HeartbeatMachine::new(
        heartbeat_config(0.0),
        Arc::new(FixedJitter::midpoint()) as Arc<dyn Jitter>,
    );
    let mut state = ApiState::default();
    let request = HeartbeatRequest {
        agent_version: Some("0.1.0".into()),
        hardware_info: None,
    };
    let step = machine
        .attempt(api.as_ref(), &mut state, &clock, &request)
        .await;
    assert_eq!(step.outcome, AttemptOutcome::CredentialInvalid);
    assert_eq!(step.delay, Duration::from_secs(300));
    assert_eq!(state.credential_state, "invalid");
    assert_eq!(state.consecutive_failures, 1);
    assert_eq!(
        state.next_retry_at.as_deref(),
        Some(iso(fixed_now() + chrono::Duration::seconds(300)).as_str())
    );
    assert_eq!(
        step.next_retry_at,
        fixed_now() + chrono::Duration::seconds(300)
    );

    // Not retried before the long backoff elapses; fake transport untouched.
    clock.advance(300);
    let second = machine
        .attempt(api.as_ref(), &mut state, &clock, &request)
        .await;
    assert_eq!(second.outcome, AttemptOutcome::Success);
    assert_eq!(state.credential_state, "ok");
    assert_eq!(state.consecutive_failures, 0);
    assert_eq!(state.last_status.as_deref(), Some("maintenance"));
    assert_eq!(
        state.last_heartbeat_server_received_at.as_deref(),
        Some("2026-12-20T10:05:01Z")
    );
}

// ---------------------------------------------------------------------------
// Provisioning / IPC status wiring
// ---------------------------------------------------------------------------

#[tokio::test]
async fn provision_validates_persists_snapshot_and_never_stores_plaintext_token() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = test_config(dir.path());
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock = FakeClock::new();
    let api = FakeApi::new();
    api.push_me(Ok(make_me(
        "available",
        1,
        &[(CMD_1, "sync_games"), (CMD_2, "launch_game")],
    )));
    let token_with_newline = format!("{TOKEN}\n");
    let provisioning = provision(
        &store,
        api.as_ref(),
        &config,
        token_with_newline.as_bytes(),
        protector.as_ref(),
        &clock,
    )
    .await
    .unwrap();

    assert_eq!(provisioning.pc_id, PC_ID);
    assert_eq!(provisioning.pc_name, "Real-PC-1");
    assert_eq!(provisioning.tenant_id, TENANT_ID);
    assert_eq!(provisioning.branch_id, BRANCH_ID);
    assert_eq!(provisioning.api_base_url, config.api_base_url);
    assert_eq!(provisioning.token_fingerprint.len(), 16);
    assert!(provisioning
        .token_fingerprint
        .chars()
        .all(|c| c.is_ascii_hexdigit()));

    {
        let guard = lock_store(&store);
        assert_eq!(
            guard.load_token(protector.as_ref()).unwrap(),
            TOKEN.trim().as_bytes()
        );
        let snapshot = guard.snapshot().unwrap().unwrap();
        assert_eq!(snapshot.status.as_deref(), Some("available"));
        assert!(snapshot.raw_json.contains("Real-PC-1"));
        let assignments = guard.game_assignments(PC_ID).unwrap();
        assert_eq!(assignments.len(), 1);
        assert_eq!(assignments[0].name, "Game 1");
        assert_eq!(assignments[0].health_status, "unknown");
        assert!(Uuid::parse_str(&assignments[0].installation_id).is_ok());
        let pending = guard.pending_commands().unwrap();
        assert_eq!(pending.len(), 2);
        assert!(pending.iter().all(|p| p.executed_at.is_none()));
        let state = guard.api_state().unwrap();
        assert_eq!(state.credential_state, "unknown");
        assert_eq!(state.consecutive_failures, 0);
        assert!(state.next_retry_at.is_none());
        assert_eq!(
            guard.get_meta("agent_version_seen").unwrap().as_deref(),
            Some(env!("CARGO_PKG_VERSION"))
        );
        let journal = guard.journal_rows().unwrap();
        assert!(journal.iter().any(|j| j.event_type == "provisioning.saved"));
        // No journal text contains the token.
        assert!(journal
            .iter()
            .all(|j| !j.details_json.contains(TOKEN) && !j.details_json.contains("ggdev_")));
    }

    // Plaintext token must not appear in any file under the state dir.
    let needle = TOKEN.trim().as_bytes();
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                !bytes.windows(needle.len()).any(|window| window == needle),
                "plaintext token leaked into {}",
                path.display()
            );
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(lock_store(&store).token_path())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[tokio::test]
async fn provision_rejects_revoked_token_without_persisting_anything() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = test_config(dir.path());
    let protector = DevFallbackProtector::new();
    let clock = FakeClock::new();
    let api = FakeApi::new();
    api.push_me(Err(ApiError::Unauthorized {
        code: "unauthorized".into(),
        message: "Invalid device token".into(),
    }));
    let err = provision(
        &store,
        api.as_ref(),
        &config,
        TOKEN.as_bytes(),
        &protector,
        &clock,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, CoreError::Api(ApiError::Unauthorized { .. })));
    let guard = lock_store(&store);
    assert!(guard.provisioning().unwrap().is_none());
    assert!(!guard.token_path().exists());
    assert!(guard.snapshot().unwrap().is_none());
    assert!(guard.journal_rows().unwrap().is_empty());
}

#[tokio::test]
async fn ipc_handler_reports_ping_and_status_from_live_state() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = Arc::new(test_config(dir.path()));
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let status = Arc::new(RuntimeStatus::new());
    let handler = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&protector),
        Arc::clone(&status),
        Arc::clone(&config),
        Arc::clone(&clock),
    );

    // Before provisioning: ping says needs_provisioning, get_status is not ready.
    let ping = handler.ping();
    assert_eq!(ping.enrolment, "needs_provisioning");
    assert_eq!(ping.pc_id, None);
    assert!(!ping.api_reachable);
    let err = handler.get_status().unwrap_err();
    assert_eq!(err.code, "agent_not_ready");

    // Provision through the fake API.
    let api = FakeApi::new();
    api.push_me(Ok(make_me("available", 1, &[(CMD_1, "sync_games")])));
    provision(
        &store,
        api.as_ref(),
        config.as_ref(),
        TOKEN.as_bytes(),
        protector.as_ref(),
        clock.as_ref(),
    )
    .await
    .unwrap();

    status.set_api_reachable(true);
    let ping = handler.ping();
    assert_eq!(ping.enrolment, "provisioned");
    assert_eq!(ping.pc_id.as_deref(), Some(PC_ID));
    assert!(ping.api_reachable);
    let status_result = handler.get_status().unwrap();
    assert_eq!(status_result.pc_id, PC_ID);
    assert_eq!(status_result.pc_name, "Real-PC-1");
    assert_eq!(status_result.pc_status.as_deref(), Some("available"));
    assert_eq!(status_result.last_heartbeat_server_time, None);
    assert_eq!(status_result.next_heartbeat_in_s, 30);
    assert!(status_result.api_reachable);
    assert_eq!(status_result.games_cached, 1);
    assert_eq!(status_result.pending_commands, 1);

    // Simulate a 401-driven credential_invalid state and persisted retry time.
    {
        let mut guard = lock_store(&store);
        let mut state = guard.api_state().unwrap();
        state.credential_state = "invalid".into();
        state.consecutive_failures = 1;
        state.next_retry_at = Some(iso(fixed_now() + chrono::Duration::seconds(300)));
        state.last_heartbeat_server_received_at = Some("2026-12-20T09:59:50Z".into());
        guard.save_api_state(&state).unwrap();
    }
    status.set_api_reachable(false);
    let ping = handler.ping();
    assert_eq!(ping.enrolment, "credential_invalid");
    let status_result = handler.get_status().unwrap();
    assert_eq!(status_result.next_heartbeat_in_s, 300);
    assert_eq!(
        status_result.last_heartbeat_server_time.as_deref(),
        Some("2026-12-20T09:59:50Z")
    );
    assert!(!status_result.api_reachable);

    // Missing token file -> needs_provisioning; status returns agent_not_ready.
    let token_path = {
        let guard = lock_store(&store);
        guard.token_path().to_path_buf()
    };
    std::fs::remove_file(token_path).unwrap();
    let ping = handler.ping();
    assert_eq!(ping.enrolment, "needs_provisioning");
    let err = handler.get_status().unwrap_err();
    assert_eq!(err.code, "agent_not_ready");

    // Ensure the IPC error messages do not leak local paths.
    assert!(!err.message.contains(dir.path().to_string_lossy().as_ref()));
    assert_eq!(
        IpcHandler::agent_version(&handler),
        env!("CARGO_PKG_VERSION")
    );
}

async fn provision_empty_cache_for_list_games_tests(
    store: &SharedStore,
    config: &Arc<Config>,
    protector: &Arc<dyn SecretProtector>,
    clock: &Arc<dyn Clock>,
) {
    let api = FakeApi::new();
    api.push_me(Ok(make_me("available", 0, &[])));
    provision(
        store,
        api.as_ref(),
        config.as_ref(),
        TOKEN.as_bytes(),
        protector.as_ref(),
        clock.as_ref(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn ipc_list_games_returns_empty_without_provisioning_or_cache_and_rejects_bad_params() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = Arc::new(test_config(dir.path()));
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let status = Arc::new(RuntimeStatus::new());
    let handler = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&protector),
        Arc::clone(&status),
        Arc::clone(&config),
        Arc::clone(&clock),
    );

    let call = |id: &str, params: serde_json::Value| {
        dispatch_request(
            &handler,
            Request {
                id: id.into(),
                method: "list_games".into(),
                params,
            },
        )
    };

    // No provisioning yet: empty list, no agent_not_ready error.
    let resp = call("1", json!({}));
    assert!(resp.ok);
    assert_eq!(resp.result, Some(json!({"games": []})));

    // Only a literal empty object is accepted; extra keys/null/arrays fail.
    for params in [
        json!({"game_id": GAME_1}),
        json!({"unexpected": true}),
        json!(null),
        json!([]),
    ] {
        let resp = call("2", params);
        assert!(!resp.ok);
        assert_eq!(resp.error.unwrap().code, "invalid_request");
    }

    // Provisioned but with no cached games: still empty, no error.
    provision_empty_cache_for_list_games_tests(&store, &config, &protector, &clock).await;
    let resp = call("3", json!({}));
    assert!(resp.ok);
    assert_eq!(resp.result, Some(json!({"games": []})));
}

#[tokio::test]
async fn ipc_list_games_returns_safe_sorted_cached_assignments() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = Arc::new(test_config(dir.path()));
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let status = Arc::new(RuntimeStatus::new());
    let handler = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&protector),
        Arc::clone(&status),
        Arc::clone(&config),
        Arc::clone(&clock),
    );
    provision_empty_cache_for_list_games_tests(&store, &config, &protector, &clock).await;

    let game = |game_id: &str,
                name: &str,
                artwork_url: Option<&str>,
                description: Option<&str>,
                enabled: bool,
                exe: &str,
                args: &str,
                workdir: &str| ggclient_agent_storage::GameAssignmentInput {
        pc_id: PC_ID.into(),
        game_id: game_id.into(),
        name: name.into(),
        artwork_url: artwork_url.map(ToString::to_string),
        description: description.map(ToString::to_string),
        enabled,
        exe_path: Some(exe.into()),
        launch_args: Some(args.into()),
        working_dir: Some(workdir.into()),
        is_installed: enabled,
    };
    let games = vec![
        game(
            "44444444-4444-4444-8444-000000000030",
            "Zulu",
            Some("https://cdn.example/zulu.png"),
            Some("Zulu description"),
            true,
            "C:\\Games\\Secret\\zulu.exe",
            "--zulu-secret-arg",
            "C:\\Games\\Secret\\Zulu",
        ),
        game(
            "44444444-4444-4444-8444-000000000011",
            "alpha title",
            Some("https://cdn.example/alpha.png"),
            Some("Alpha description"),
            true,
            "C:\\Games\\Secret\\alpha.exe",
            "--alpha-secret-arg",
            "C:\\Games\\Secret\\Alpha",
        ),
        game(
            "44444444-4444-4444-8444-000000000020",
            "bravo",
            None,
            None,
            false,
            "C:\\Games\\Secret\\bravo.exe",
            "--bravo-secret-arg",
            "C:\\Games\\Secret\\Bravo",
        ),
        game(
            "44444444-4444-4444-8444-000000000010",
            "Alpha Title",
            None,
            None,
            false,
            "C:\\Games\\Secret\\upper.exe",
            "--upper-secret-arg",
            "C:\\Games\\Secret\\Upper",
        ),
    ];
    {
        let mut guard = lock_store(&store);
        guard
            .apply_sync(
                PC_ID,
                &json!({"id": PC_ID}).to_string(),
                Some("available"),
                None,
                &iso(fixed_now()),
                &games,
                &[],
            )
            .unwrap();
    }
    let stored = {
        let guard = lock_store(&store);
        guard.game_assignments(PC_ID).unwrap()
    };
    let installation_id = |game_id: &str| {
        stored
            .iter()
            .find(|record| record.game_id == game_id)
            .unwrap()
            .installation_id
            .clone()
    };

    let resp = dispatch_request(
        &handler,
        Request {
            id: "list-games".into(),
            method: "list_games".into(),
            params: json!({}),
        },
    );
    assert!(resp.ok, "unexpected error: {:?}", resp.error);
    let result = resp.result.unwrap();

    // Case-insensitive name sort, then game_id tie-break.
    assert_eq!(
        result,
        json!({
            "games": [
                {
                    "game_id": "44444444-4444-4444-8444-000000000010",
                    "installation_id": installation_id("44444444-4444-4444-8444-000000000010"),
                    "name": "Alpha Title",
                    "artwork_url": null,
                    "description": null,
                    "enabled": false,
                    "health": "unknown"
                },
                {
                    "game_id": "44444444-4444-4444-8444-000000000011",
                    "installation_id": installation_id("44444444-4444-4444-8444-000000000011"),
                    "name": "alpha title",
                    "artwork_url": "https://cdn.example/alpha.png",
                    "description": "Alpha description",
                    "enabled": true,
                    "health": "unknown"
                },
                {
                    "game_id": "44444444-4444-4444-8444-000000000020",
                    "installation_id": installation_id("44444444-4444-4444-8444-000000000020"),
                    "name": "bravo",
                    "artwork_url": null,
                    "description": null,
                    "enabled": false,
                    "health": "unknown"
                },
                {
                    "game_id": "44444444-4444-4444-8444-000000000030",
                    "installation_id": installation_id("44444444-4444-4444-8444-000000000030"),
                    "name": "Zulu",
                    "artwork_url": "https://cdn.example/zulu.png",
                    "description": "Zulu description",
                    "enabled": true,
                    "health": "unknown"
                }
            ]
        })
    );

    // Exactly the seven safe fields per game, and no path/secret leakage.
    for item in result["games"].as_array().unwrap() {
        let mut keys: Vec<&str> = item
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "artwork_url",
                "description",
                "enabled",
                "game_id",
                "health",
                "installation_id",
                "name"
            ]
        );
    }
    let serialized = serde_json::to_string(&result).unwrap();
    let state_dir = dir.path().to_string_lossy().to_string();
    for needle in [
        "exe_path",
        "launch_args",
        "working_dir",
        "C:",
        "Secret",
        "--alpha-secret-arg",
        "--upper-secret-arg",
        "--bravo-secret-arg",
        "--zulu-secret-arg",
    ] {
        assert!(
            !serialized.contains(needle),
            "list_games leaked {needle:?}: {serialized}"
        );
    }
    assert!(
        !serialized.contains(&state_dir),
        "list_games leaked state path: {serialized}"
    );
}

#[tokio::test]
async fn ipc_list_games_caps_at_200_after_sorting() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = Arc::new(test_config(dir.path()));
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let status = Arc::new(RuntimeStatus::new());
    let handler = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&protector),
        Arc::clone(&status),
        Arc::clone(&config),
        Arc::clone(&clock),
    );
    provision_empty_cache_for_list_games_tests(&store, &config, &protector, &clock).await;

    let inputs: Vec<ggclient_agent_storage::GameAssignmentInput> = (0..205)
        .map(|index| ggclient_agent_storage::GameAssignmentInput {
            pc_id: PC_ID.into(),
            game_id: format!("44444444-4444-4444-8444-{index:012}"),
            name: format!("Game {index:03}"),
            artwork_url: None,
            description: None,
            enabled: true,
            exe_path: Some(format!("C:\\Games\\Cap\\game{index}.exe")),
            launch_args: None,
            working_dir: None,
            is_installed: true,
        })
        .collect();
    {
        let mut guard = lock_store(&store);
        guard
            .apply_sync(
                PC_ID,
                &json!({"id": PC_ID}).to_string(),
                Some("available"),
                None,
                &iso(fixed_now()),
                &inputs,
                &[],
            )
            .unwrap();
    }

    let resp = dispatch_request(
        &handler,
        Request {
            id: "cap".into(),
            method: "list_games".into(),
            params: json!({}),
        },
    );
    assert!(resp.ok);
    let result = resp.result.unwrap();
    let games = result["games"].as_array().unwrap();
    assert_eq!(games.len(), 200);
    assert_eq!(games.first().unwrap()["name"], "Game 000");
    assert_eq!(games.last().unwrap()["name"], "Game 199");
    assert!(!result.to_string().contains("Game 200"));
}

// ---------------------------------------------------------------------------
// launch_game IPC + launcher safety
// ---------------------------------------------------------------------------

fn launch_request(
    handler: &AgentIpcHandler,
    id: &str,
    game_id: &str,
    installation_id: &str,
) -> ggclient_ipc::Response {
    dispatch_request(
        handler,
        Request {
            id: id.into(),
            method: "launch_game".into(),
            params: json!({
                "game_id": game_id,
                "installation_id": installation_id
            }),
        },
    )
}

fn launch_test_handler(
    store: &SharedStore,
    protector: &Arc<dyn SecretProtector>,
    status: &Arc<RuntimeStatus>,
    config: &Arc<Config>,
    clock: &Arc<dyn Clock>,
    launcher: Arc<RecordingLauncher>,
) -> AgentIpcHandler {
    let launcher: Arc<dyn GameLauncher> = launcher;
    AgentIpcHandler::new(
        Arc::clone(store),
        Arc::clone(protector),
        Arc::clone(status),
        Arc::clone(config),
        Arc::clone(clock),
    )
    .with_launcher(launcher)
}

fn launch_game_input(
    game_id: &str,
    exe_path: Option<String>,
    launch_args: Option<&str>,
    working_dir: Option<String>,
    enabled: bool,
) -> ggclient_agent_storage::GameAssignmentInput {
    ggclient_agent_storage::GameAssignmentInput {
        pc_id: PC_ID.into(),
        game_id: game_id.into(),
        name: format!("Game {game_id}"),
        artwork_url: None,
        description: None,
        enabled,
        exe_path,
        launch_args: launch_args.map(ToString::to_string),
        working_dir,
        is_installed: true,
    }
}

fn seed_launch_assignments(
    store: &SharedStore,
    games: Vec<ggclient_agent_storage::GameAssignmentInput>,
) -> Vec<ggclient_agent_storage::GameAssignmentRecord> {
    let mut guard = lock_store(store);
    guard
        .apply_sync(
            PC_ID,
            &json!({"id": PC_ID}).to_string(),
            Some("available"),
            None,
            &iso(fixed_now()),
            &games,
            &[],
        )
        .unwrap();
    guard.game_assignments(PC_ID).unwrap()
}

fn installation_id_for(
    records: &[ggclient_agent_storage::GameAssignmentRecord],
    game_id: &str,
) -> String {
    records
        .iter()
        .find(|record| record.game_id == game_id)
        .unwrap()
        .installation_id
        .clone()
}

#[test]
fn ipc_launch_game_unprovisioned_and_malformed_params_never_call_launcher() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = Arc::new(test_config(dir.path()));
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let status = Arc::new(RuntimeStatus::new());
    let launcher = RecordingLauncher::new();
    let handler = launch_test_handler(
        &store,
        &protector,
        &status,
        &config,
        &clock,
        Arc::clone(&launcher),
    );

    let err = handler
        .launch_game(&LaunchGameParams {
            game_id: GAME_1.into(),
            installation_id: "66666666-6666-4666-8666-000000000001".into(),
        })
        .unwrap_err();
    assert_eq!(err.code, "agent_not_ready");
    assert_eq!(err.message, "PC is not provisioned");

    let resp = launch_request(
        &handler,
        "unprovisioned",
        GAME_1,
        "66666666-6666-4666-8666-000000000001",
    );
    assert!(!resp.ok);
    assert_eq!(resp.error.unwrap().code, "agent_not_ready");

    let malformed = [
        json!({}),
        json!({"game_id": GAME_1}),
        json!({
            "game_id": GAME_1,
            "installation_id": "66666666-6666-4666-8666-000000000001",
            "exe_path": "C:\\Games\\game.exe"
        }),
        json!({"game_id": GAME_1, "installation_id": 42}),
        json!({"game_id": "", "installation_id": "66666666-6666-4666-8666-000000000001"}),
        json!({"game_id": GAME_1, "installation_id": ""}),
        json!({"game_id": "../x", "installation_id": "66666666-6666-4666-8666-000000000001"}),
        json!({"game_id": "bad id", "installation_id": "66666666-6666-4666-8666-000000000001"}),
    ];
    for params in malformed {
        let resp = dispatch_request(
            &handler,
            Request {
                id: "malformed".into(),
                method: "launch_game".into(),
                params,
            },
        );
        assert!(!resp.ok);
        assert_eq!(resp.error.unwrap().code, "invalid_request");
    }
    assert_eq!(launcher.call_count(), 0);
}

#[tokio::test]
async fn ipc_launch_game_success_updates_health_journals_and_redacts() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = Arc::new(test_config(dir.path()));
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let status = Arc::new(RuntimeStatus::new());
    provision_empty_cache_for_list_games_tests(&store, &config, &protector, &clock).await;

    let bin_dir = dir.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let exe = bin_dir.join("game.exe");
    std::fs::write(&exe, b"stub").unwrap();
    let workdir = dir.path().join("data dir");
    std::fs::create_dir_all(&workdir).unwrap();
    let exe_str = exe.to_string_lossy().into_owned();
    let workdir_str = workdir.to_string_lossy().into_owned();
    let launch_args = "--fullscreen --name=\"two words\" 'third arg'";

    let records = seed_launch_assignments(
        &store,
        vec![launch_game_input(
            GAME_1,
            Some(exe_str.clone()),
            Some(launch_args),
            Some(workdir_str.clone()),
            true,
        )],
    );
    let installation_id = installation_id_for(&records, GAME_1);

    let launcher = RecordingLauncher::new();
    let handler = launch_test_handler(
        &store,
        &protector,
        &status,
        &config,
        &clock,
        Arc::clone(&launcher),
    );
    let resp = launch_request(&handler, "launch-ok", GAME_1, &installation_id);
    assert!(resp.ok, "unexpected error: {:?}", resp.error);
    let result = resp.result.unwrap();
    assert_eq!(result, json!({"launched": true, "game_id": GAME_1}));
    let mut keys: Vec<&str> = result
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, vec!["game_id", "launched"]);

    let serialized = serde_json::to_string(&result).unwrap();
    let state_dir = dir.path().to_string_lossy().into_owned();
    for needle in [
        "exe_path",
        "launch_args",
        "working_dir",
        "game.exe",
        "bin",
        "data dir",
        launch_args,
        &state_dir,
    ] {
        assert!(
            !serialized.contains(needle),
            "launch result leaked {needle:?}: {serialized}"
        );
    }

    let calls = launcher.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].game_id, GAME_1);
    assert_eq!(calls[0].exe_path, exe);
    assert_eq!(calls[0].working_dir.as_deref(), Some(workdir.as_path()));
    assert_eq!(
        calls[0].args,
        vec!["--fullscreen", "--name=two words", "third arg"]
    );

    let records = {
        let guard = lock_store(&store);
        guard.game_assignments(PC_ID).unwrap()
    };
    let stored = records.iter().find(|r| r.game_id == GAME_1).unwrap();
    assert_eq!(stored.health_status, "valid");
    assert_eq!(
        stored.health_checked_at.as_deref(),
        Some(iso(fixed_now()).as_str())
    );

    let list_resp = dispatch_request(
        &handler,
        Request {
            id: "list-after-launch".into(),
            method: "list_games".into(),
            params: json!({}),
        },
    );
    assert!(list_resp.ok);
    assert_eq!(list_resp.result.unwrap()["games"][0]["health"], "valid");

    let rows = {
        let guard = lock_store(&store);
        guard.journal_rows().unwrap()
    };
    let launched = rows
        .iter()
        .find(|row| row.event_type == "game.launched")
        .expect("game.launched journal entry");
    assert_eq!(launched.entity_id.as_deref(), Some(GAME_1));
    let details: serde_json::Value = serde_json::from_str(&launched.details_json).unwrap();
    assert_eq!(
        details,
        json!({
            "game_id": GAME_1,
            "installation_id": installation_id,
            "pid": 4242,
            "success": true
        })
    );
    for needle in [
        "exe_path",
        "launch_args",
        "working_dir",
        "game.exe",
        "bin",
        "data dir",
        launch_args,
        &state_dir,
    ] {
        assert!(
            !launched.details_json.contains(needle),
            "journal leaked {needle:?}: {}",
            launched.details_json
        );
    }
}

#[tokio::test]
async fn ipc_launch_game_failure_matrix_maps_errors_and_health() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = Arc::new(test_config(dir.path()));
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let status = Arc::new(RuntimeStatus::new());
    provision_empty_cache_for_list_games_tests(&store, &config, &protector, &clock).await;

    let exe = dir.path().join("game.exe");
    std::fs::write(&exe, b"stub").unwrap();
    let workdir = dir.path().join("data");
    std::fs::create_dir_all(&workdir).unwrap();
    let exe_str = exe.to_string_lossy().into_owned();
    let workdir_str = workdir.to_string_lossy().into_owned();
    let missing_exe = dir
        .path()
        .join("missing")
        .join("game.exe")
        .to_string_lossy()
        .into_owned();
    let state_dir = dir.path().to_string_lossy().into_owned();

    let game_id = |n: u32| format!("44444444-4444-4444-8444-{n:012}");
    let g3 = game_id(3);
    let g4 = game_id(4);
    let g5 = game_id(5);
    let g6 = game_id(6);
    let g7 = game_id(7);
    let games = vec![
        launch_game_input(
            GAME_1,
            Some(exe_str.clone()),
            None,
            Some(workdir_str.clone()),
            true,
        ),
        launch_game_input(
            GAME_2,
            Some(exe_str.clone()),
            None,
            Some(workdir_str.clone()),
            false,
        ),
        launch_game_input(
            &g3,
            Some(missing_exe.clone()),
            None,
            Some(workdir_str.clone()),
            true,
        ),
        launch_game_input(
            &g4,
            Some("relative/game.exe".into()),
            None,
            Some(workdir_str.clone()),
            true,
        ),
        launch_game_input(
            &g5,
            Some(workdir_str.clone()),
            None,
            Some(workdir_str.clone()),
            true,
        ),
        launch_game_input(
            &g6,
            Some(exe_str.clone()),
            None,
            Some(workdir_str.clone()),
            true,
        ),
        launch_game_input(
            &g7,
            Some(exe_str.clone()),
            Some("'unterminated"),
            Some(workdir_str.clone()),
            true,
        ),
    ];
    let records = seed_launch_assignments(&store, games);
    let iid = |gid: &str| installation_id_for(&records, gid);
    {
        let guard = lock_store(&store);
        assert!(guard
            .set_game_health(PC_ID, &g6, "missing", "2026-12-20T09:00:00Z")
            .unwrap());
    }

    let launcher = RecordingLauncher::new();
    let handler = launch_test_handler(
        &store,
        &protector,
        &status,
        &config,
        &clock,
        Arc::clone(&launcher),
    );
    let iid_1 = iid(GAME_1);
    let iid_2 = iid(GAME_2);
    let iid_3 = iid(&g3);
    let iid_4 = iid(&g4);
    let iid_5 = iid(&g5);
    let iid_6 = iid(&g6);
    let iid_7 = iid(&g7);

    let err = launch_request(
        &handler,
        "unknown-game",
        "44444444-4444-4444-8444-000000000099",
        &iid_1,
    )
    .error
    .unwrap();
    assert_eq!(err.code, "game_not_found");
    assert_eq!(err.message, "That game isn't assigned to this station.");

    let err = launch_request(&handler, "wrong-install", GAME_1, &iid_2)
        .error
        .unwrap();
    assert_eq!(err.code, "installation_not_found");
    assert_eq!(
        err.message,
        "The game library on this station changed. Refresh the library and try again."
    );

    let err = launch_request(&handler, "disabled", GAME_2, &iid_2)
        .error
        .unwrap();
    assert_eq!(err.code, "game_disabled");
    assert_eq!(
        err.message,
        "This game is turned off on this station. Ask staff for help."
    );

    let err = launch_request(&handler, "missing-exe", &g3, &iid_3)
        .error
        .unwrap();
    assert_eq!(err.code, "game_not_installed");
    assert_eq!(
        err.message,
        "This game isn't installed on this station. Ask staff for help."
    );
    assert!(!err.message.contains(&state_dir));
    assert!(!err.message.contains("game.exe"));

    let err = launch_request(&handler, "relative-exe", &g4, &iid_4)
        .error
        .unwrap();
    assert_eq!(err.code, "game_not_installed");
    assert!(!err.message.contains("relative/game.exe"));

    let err = launch_request(&handler, "dir-exe", &g5, &iid_5)
        .error
        .unwrap();
    assert_eq!(err.code, "game_not_installed");
    assert!(!err.message.contains(&state_dir));

    let err = launch_request(&handler, "pre-missing", &g6, &iid_6)
        .error
        .unwrap();
    assert_eq!(err.code, "game_not_installed");

    let err = launch_request(&handler, "bad-args", &g7, &iid_7)
        .error
        .unwrap();
    assert_eq!(err.code, "launch_failed");
    assert_eq!(
        err.message,
        "The game's launch settings are invalid. Ask staff to check them."
    );

    assert_eq!(launcher.call_count(), 0);

    let records = {
        let guard = lock_store(&store);
        guard.game_assignments(PC_ID).unwrap()
    };
    let stored = |gid: &str| records.iter().find(|r| r.game_id == gid).unwrap();
    assert_eq!(stored(&g3).health_status, "missing");
    assert_eq!(
        stored(&g3).health_checked_at.as_deref(),
        Some(iso(fixed_now()).as_str())
    );
    assert_eq!(stored(&g4).health_status, "invalid");
    assert_eq!(
        stored(&g4).health_checked_at.as_deref(),
        Some(iso(fixed_now()).as_str())
    );
    assert_eq!(stored(&g5).health_status, "invalid");
    assert_eq!(stored(&g6).health_status, "missing");
    assert_eq!(
        stored(&g6).health_checked_at.as_deref(),
        Some("2026-12-20T09:00:00Z")
    );
    assert_eq!(stored(&g7).health_status, "unknown");
    assert_eq!(stored(GAME_1).health_status, "unknown");
    assert_eq!(stored(GAME_2).health_status, "unknown");

    let rows = {
        let guard = lock_store(&store);
        guard.journal_rows().unwrap()
    };
    let failed = |gid: &str| {
        rows.iter()
            .filter(|row| {
                row.event_type == "game.launch_failed" && row.entity_id.as_deref() == Some(gid)
            })
            .collect::<Vec<_>>()
    };
    for (gid, installation_id, reason) in [
        (g3.as_str(), iid_3.as_str(), "missing"),
        (g4.as_str(), iid_4.as_str(), "invalid"),
        (g5.as_str(), iid_5.as_str(), "invalid"),
        (g6.as_str(), iid_6.as_str(), "missing"),
    ] {
        let entries = failed(gid);
        assert_eq!(entries.len(), 1, "expected one launch failure for {gid}");
        let details: serde_json::Value = serde_json::from_str(&entries[0].details_json).unwrap();
        assert_eq!(
            details,
            json!({
                "game_id": gid,
                "installation_id": installation_id,
                "reason": reason,
                "success": false
            })
        );
        assert!(!entries[0].details_json.contains(&state_dir));
    }
    assert!(failed(GAME_1).is_empty());
    assert!(failed(GAME_2).is_empty());
    assert!(failed(&g7).is_empty());
}

#[tokio::test]
async fn ipc_launch_game_launcher_error_is_sanitized_and_health_stays_valid() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = Arc::new(test_config(dir.path()));
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let status = Arc::new(RuntimeStatus::new());
    provision_empty_cache_for_list_games_tests(&store, &config, &protector, &clock).await;

    let exe = dir.path().join("game.exe");
    std::fs::write(&exe, b"stub").unwrap();
    let workdir = dir.path().join("data");
    std::fs::create_dir_all(&workdir).unwrap();
    let launch_args = "--secret-flag value";
    let records = seed_launch_assignments(
        &store,
        vec![launch_game_input(
            GAME_1,
            Some(exe.to_string_lossy().into_owned()),
            Some(launch_args),
            Some(workdir.to_string_lossy().into_owned()),
            true,
        )],
    );
    let installation_id = installation_id_for(&records, GAME_1);
    let state_dir = dir.path().to_string_lossy().into_owned();

    let launcher = RecordingLauncher::failing("PermissionDenied");
    let handler = launch_test_handler(
        &store,
        &protector,
        &status,
        &config,
        &clock,
        Arc::clone(&launcher),
    );
    let resp = launch_request(&handler, "launch-fail", GAME_1, &installation_id);
    assert!(!resp.ok);
    assert!(resp.result.is_none());
    let err = resp.error.unwrap();
    assert_eq!(err.code, "launch_failed");
    assert_eq!(
        err.message,
        "The game couldn't start. Ask staff to check the installation."
    );
    for needle in [
        "game.exe",
        "PermissionDenied", // kind belongs in the journal, not the kiosk error.
        "data",
        launch_args,
        "exe_path",
        "launch_args",
        "working_dir",
        &state_dir,
    ] {
        assert!(
            !err.message.contains(needle),
            "launch error leaked {needle:?}: {}",
            err.message
        );
    }

    assert_eq!(launcher.call_count(), 1);
    let records = {
        let guard = lock_store(&store);
        guard.game_assignments(PC_ID).unwrap()
    };
    let stored = records.iter().find(|r| r.game_id == GAME_1).unwrap();
    assert_eq!(stored.health_status, "valid");
    assert_eq!(
        stored.health_checked_at.as_deref(),
        Some(iso(fixed_now()).as_str())
    );

    let list_resp = dispatch_request(
        &handler,
        Request {
            id: "list-failed-launch".into(),
            method: "list_games".into(),
            params: json!({}),
        },
    );
    assert!(list_resp.ok);
    assert_eq!(list_resp.result.unwrap()["games"][0]["health"], "valid");

    let rows = {
        let guard = lock_store(&store);
        guard.journal_rows().unwrap()
    };
    assert!(rows.iter().all(|row| row.event_type != "game.launched"));
    let failed = rows
        .iter()
        .find(|row| row.event_type == "game.launch_failed")
        .expect("game.launch_failed journal entry");
    assert_eq!(failed.entity_id.as_deref(), Some(GAME_1));
    let details: serde_json::Value = serde_json::from_str(&failed.details_json).unwrap();
    assert_eq!(
        details,
        json!({
            "game_id": GAME_1,
            "installation_id": installation_id,
            "success": false,
            "error_kind": "PermissionDenied"
        })
    );
    for needle in [
        "game.exe",
        "data",
        "secret-flag",
        "exe_path",
        "launch_args",
        "working_dir",
        &state_dir,
    ] {
        assert!(
            !failed.details_json.contains(needle),
            "journal leaked {needle:?}: {}",
            failed.details_json
        );
    }
}

#[cfg(unix)]
#[test]
fn system_launcher_starts_real_detached_process_with_working_dir() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let script = dir.path().join("launch-test.sh");
    let output = dir.path().join("pwd.txt");
    let workdir = dir.path().join("work dir");
    std::fs::create_dir_all(&workdir).unwrap();
    std::fs::write(&script, "#!/bin/sh\npwd -P > \"$1\"\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let spec = LaunchSpec {
        game_id: GAME_1.into(),
        exe_path: script,
        args: vec![output.to_string_lossy().into_owned()],
        working_dir: Some(workdir.clone()),
    };
    let receipt = SystemLauncher
        .launch(&spec)
        .expect("system launcher spawns");
    assert!(receipt.pid.is_some_and(|pid| pid > 0));

    let expected = std::fs::canonicalize(&workdir).unwrap();
    let expected = expected.to_string_lossy().into_owned();
    let mut last = None;
    for _ in 0..60 {
        if let Ok(content) = std::fs::read_to_string(&output) {
            let trimmed = content.trim().to_string();
            if trimmed == expected {
                return;
            }
            last = Some(trimmed);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("script did not report expected working dir {expected:?}; last={last:?}");
}

// ---------------------------------------------------------------------------
// Commands: allowlist, execute-once, ack outbox
// ---------------------------------------------------------------------------

fn seed_command(store: &SharedStore, command_id: &str, command_type: &str) {
    let mut guard = lock_store(store);
    guard
        .apply_sync(
            PC_ID,
            &json!({"id": PC_ID}).to_string(),
            Some("available"),
            None,
            &iso(fixed_now()),
            &[ggclient_agent_storage::GameAssignmentInput {
                pc_id: PC_ID.into(),
                game_id: GAME_1.into(),
                name: "Game 1".into(),
                artwork_url: None,
                description: None,
                enabled: true,
                exe_path: None,
                launch_args: None,
                working_dir: None,
                is_installed: true,
            }],
            &[ggclient_agent_storage::CommandInput {
                command_id: command_id.into(),
                pc_id: PC_ID.into(),
                command_type: command_type.into(),
                payload_json: "{}".into(),
                received_at: iso(fixed_now()),
            }],
        )
        .unwrap();
}

#[test]
fn allowlist_only_contains_sync_games() {
    assert_eq!(PHASE1_COMMAND_ALLOWLIST, &["sync_games"]);
    assert_eq!(decide_command("sync_games"), CommandDecision::SyncGames);
    for other in [
        "launch_game",
        "close_game",
        "lock",
        "unlock",
        "topup_prompt",
        "end_session",
        "rm -rf /",
        "",
    ] {
        assert_eq!(decide_command(other), CommandDecision::Unsupported);
    }
}

#[test]
fn command_pipeline_executes_once_and_queues_expected_ack_results() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let clock = FakeClock::new();
    {
        let mut guard = lock_store(&store);
        let game_inputs: Vec<ggclient_agent_storage::GameAssignmentInput> = [GAME_1, GAME_2]
            .iter()
            .enumerate()
            .map(|(i, id)| ggclient_agent_storage::GameAssignmentInput {
                pc_id: PC_ID.into(),
                game_id: (*id).into(),
                name: format!("Game {}", i + 1),
                artwork_url: None,
                description: None,
                enabled: true,
                exe_path: None,
                launch_args: None,
                working_dir: None,
                is_installed: true,
            })
            .collect();
        let commands: Vec<ggclient_agent_storage::CommandInput> = [
            (CMD_1, "sync_games"),
            (CMD_2, "launch_game"),
            (CMD_3, "totally_unknown"),
        ]
        .iter()
        .map(|(id, ty)| ggclient_agent_storage::CommandInput {
            command_id: (*id).into(),
            pc_id: PC_ID.into(),
            command_type: (*ty).into(),
            payload_json: "{}".into(),
            received_at: iso(fixed_now()),
        })
        .collect();
        guard
            .apply_sync(
                PC_ID,
                &json!({"id": PC_ID}).to_string(),
                Some("available"),
                None,
                &iso(fixed_now()),
                &game_inputs,
                &commands,
            )
            .unwrap();
    }

    let report = execute_pending_commands(&store, &clock).unwrap();
    assert_eq!(report.attempted, 3);
    assert_eq!(report.executed, 3);
    assert_eq!(report.already_executed, 0);

    let second = execute_pending_commands(&store, &clock).unwrap();
    assert_eq!(second.attempted, 0);
    assert_eq!(second.executed, 0);
    assert_eq!(second.already_executed, 3);

    let outbox = { lock_store(&store).outbox_rows().unwrap() };
    assert_eq!(outbox.len(), 3);

    let sync_row = outbox.iter().find(|r| r.command_id == CMD_1).unwrap();
    assert!(sync_row.success);
    let sync_result: serde_json::Value =
        serde_json::from_str(sync_row.result_json.as_deref().unwrap()).unwrap();
    assert_eq!(sync_result["assignments"], 2);
    assert_eq!(sync_result["command_type"], "sync_games");

    for unsupported in [CMD_2, CMD_3] {
        let row = outbox.iter().find(|r| r.command_id == unsupported).unwrap();
        assert!(!row.success);
        let result: serde_json::Value =
            serde_json::from_str(row.result_json.as_deref().unwrap()).unwrap();
        assert_eq!(result["error"], UNSUPPORTED_COMMAND_ERROR);
    }
    let launch_result: serde_json::Value = serde_json::from_str(
        outbox
            .iter()
            .find(|r| r.command_id == CMD_2)
            .unwrap()
            .result_json
            .as_deref()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(launch_result["command_type"], "launch_game");

    {
        let guard = lock_store(&store);
        for id in [CMD_1, CMD_2, CMD_3] {
            let record = guard.pending_command(id).unwrap().unwrap();
            assert_eq!(
                record.executed_at.as_deref(),
                Some(iso(fixed_now()).as_str())
            );
        }
        let journal = guard.journal_rows().unwrap();
        assert_eq!(
            journal
                .iter()
                .filter(|j| j.event_type == "command.executed")
                .count(),
            3
        );
    }
}

#[tokio::test]
async fn ack_outbox_success_retries_network_failure_and_handles_404_and_401() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = test_config(dir.path());
    let clock = FakeClock::new();

    // Seed three commands and execute them once.
    seed_command(&store, CMD_1, "sync_games");
    seed_command(&store, CMD_2, "launch_game");
    seed_command(&store, CMD_3, "lock");
    let executed = execute_pending_commands(&store, &clock).unwrap();
    assert_eq!(executed.executed, 3);
    let outbox_before = { lock_store(&store).outbox_rows().unwrap() };
    assert!(outbox_before.iter().all(|r| r.ack_attempts == 0));

    // First ack succeeds, second hits a network error, third returns 404.
    let api = FakeApi::new();
    api.push_ack(Ok(ack_ok(uuid(CMD_1))));
    api.push_ack(Err(ApiError::Network {
        message: "connection reset".into(),
    }));
    api.push_ack(Err(ApiError::NotFound {
        code: "command_not_found".into(),
        message: "Command not found".into(),
    }));
    let report = ack_pending_outbox(api.as_ref(), &store, &config, &clock)
        .await
        .unwrap();
    assert_eq!(report.acked, 1);
    assert_eq!(report.failed, 1);
    assert_eq!(report.stale_removed, 1);
    assert!(!report.credential_invalid);

    {
        let guard = lock_store(&store);
        assert!(guard.outbox_row(CMD_1).unwrap().unwrap().acked_at.is_some());
        assert_eq!(guard.outbox_row(CMD_1).unwrap().unwrap().ack_attempts, 1);
        let cmd2 = guard.outbox_row(CMD_2).unwrap().unwrap();
        assert!(cmd2.acked_at.is_none());
        assert_eq!(cmd2.ack_attempts, 1);
        assert_eq!(cmd2.last_ack_at.as_deref(), Some(iso(fixed_now()).as_str()));
        // 404 dropped the outbox row, but the execution record remains.
        assert!(guard.outbox_row(CMD_3).unwrap().is_none());
        assert!(guard
            .pending_command(CMD_3)
            .unwrap()
            .unwrap()
            .executed_at
            .is_some());
        let journal = guard.journal_rows().unwrap();
        assert!(journal
            .iter()
            .any(|j| j.event_type == "command.acknowledged"));
        assert!(journal.iter().any(|j| j.event_type == "command.ack_failed"));
        assert!(journal.iter().any(|j| j.event_type == "command.ack_stale"));
    }

    {
        let ack_calls = api.ack_calls.lock().unwrap();
        assert_eq!(ack_calls.len(), 3);
        assert_eq!(ack_calls[0].0, uuid(CMD_1));
        assert!(ack_calls[0].1.success);
        assert_eq!(ack_calls[0].1.result.as_ref().unwrap()["assignments"], 1);
        assert_eq!(ack_calls[1].0, uuid(CMD_2));
        assert!(!ack_calls[1].1.success);
        assert_eq!(
            ack_calls[1].1.result.as_ref().unwrap()["error"],
            UNSUPPORTED_COMMAND_ERROR
        );
    }

    // Retry the remaining CMD_2 ack: first 401 marks credential_invalid.
    let api2 = FakeApi::new();
    api2.push_ack(Err(ApiError::Unauthorized {
        code: "unauthorized".into(),
        message: "Invalid device token".into(),
    }));
    let report = ack_pending_outbox(api2.as_ref(), &store, &config, &clock)
        .await
        .unwrap();
    assert!(report.credential_invalid);
    assert_eq!(report.acked, 0);
    assert_eq!(report.failed, 0);
    {
        let guard = lock_store(&store);
        let row = guard.outbox_row(CMD_2).unwrap().unwrap();
        assert_eq!(row.ack_attempts, 2);
        assert!(row.acked_at.is_none());
        let state = guard.api_state().unwrap();
        assert_eq!(state.credential_state, "invalid");
        assert_eq!(state.consecutive_failures, 1);
        assert_eq!(
            state.next_retry_at.as_deref(),
            Some(iso(fixed_now() + chrono::Duration::seconds(300)).as_str())
        );
        let journal = guard.journal_rows().unwrap();
        assert!(journal
            .iter()
            .any(|j| j.event_type == "api.credential_invalid"));
    }

    // After the long backoff and a successful ack, the outbox drains.
    clock.advance(300);
    let api3 = FakeApi::new();
    api3.push_ack(Ok(ack_ok(uuid(CMD_2))));
    let report = ack_pending_outbox(api3.as_ref(), &store, &config, &clock)
        .await
        .unwrap();
    assert_eq!(report.acked, 1);
    assert!(!report.credential_invalid);
    let guard = lock_store(&store);
    assert!(guard.outbox_rows().unwrap().is_empty());
    assert_eq!(guard.outbox_row(CMD_2).unwrap().unwrap().ack_attempts, 3);
    // Retried ack still carries the original failed result.
    let calls = api3.ack_calls.lock().unwrap();
    assert!(!calls[0].1.success);
    assert_eq!(
        calls[0].1.result.as_ref().unwrap()["error"],
        UNSUPPORTED_COMMAND_ERROR
    );
}

// ---------------------------------------------------------------------------
// Sync + execute-once + ack retry across simulated restart
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sync_and_ack_retry_survive_restart_without_reexecuting_command() {
    let dir = tempdir().unwrap();
    let config = test_config(dir.path());
    let clock = FakeClock::new();

    // First process: sync delivers sync_games, command executes, ack fails.
    let store1 = open_store(dir.path());
    let api1 = FakeApi::new();
    api1.push_me(Ok(make_me("available", 1, &[(CMD_1, "sync_games")])));
    api1.push_ack(Err(ApiError::Network {
        message: "ack response lost".into(),
    }));
    let report1 = sync_once(api1.as_ref(), &store1, &config, &clock)
        .await
        .unwrap();
    assert_eq!(report1.assignments, 1);
    assert_eq!(report1.executed_commands, 1);
    assert_eq!(report1.acked, 0);
    assert_eq!(report1.ack_failed, 1);
    assert_eq!(report1.pending_commands, 1);
    assert!(!report1.credential_invalid);
    assert_eq!(
        api1.calls(),
        vec!["me".to_string(), format!("ack:{}", uuid(CMD_1))]
    );
    let first_executed_at = {
        let guard = lock_store(&store1);
        let record = guard.pending_command(CMD_1).unwrap().unwrap();
        assert_eq!(
            record.executed_at.as_deref(),
            Some(iso(fixed_now()).as_str())
        );
        let call = guard.outbox_row(CMD_1).unwrap().expect("outbox row queued");
        assert!(call.acked_at.is_none());
        assert_eq!(call.ack_attempts, 1);
        call.last_ack_at.clone().unwrap()
    };
    drop(api1);
    drop(store1);

    // Simulated restart: reopen the same state dir and advance the clock.
    clock.advance(12);
    let store2 = open_store(dir.path());
    let api2 = FakeApi::new();
    // Server still reports the command pending because the ack was lost.
    api2.push_me(Ok(make_me("available", 1, &[(CMD_1, "sync_games")])));
    api2.push_ack(Ok(ack_ok(uuid(CMD_1))));
    let report2 = sync_once(api2.as_ref(), &store2, &config, &clock)
        .await
        .unwrap();
    // Startup reconciliation retried the ack first, before calling /device/me.
    assert_eq!(
        api2.calls(),
        vec![format!("ack:{}", uuid(CMD_1)), "me".to_string()]
    );
    // No second execution happened: the re-delivered command was already executed.
    assert_eq!(report2.executed_commands, 0);
    assert_eq!(report2.acked, 1);
    assert_eq!(report2.ack_failed, 0);
    assert_eq!(report2.pending_commands, 0);
    assert_eq!(report2.assignments, 1);

    let ack_calls = api2.ack_calls.lock().unwrap();
    assert_eq!(ack_calls.len(), 1);
    assert_eq!(ack_calls[0].0, uuid(CMD_1));
    assert!(ack_calls[0].1.success);
    assert_eq!(ack_calls[0].1.result.as_ref().unwrap()["assignments"], 1);
    drop(ack_calls);

    let guard = lock_store(&store2);
    let record = guard.pending_command(CMD_1).unwrap().unwrap();
    assert_eq!(
        record.executed_at.as_deref(),
        Some(iso(fixed_now()).as_str())
    );
    assert_eq!(first_executed_at, iso(fixed_now()));
    let outbox = guard.outbox_row(CMD_1).unwrap().unwrap();
    assert_eq!(outbox.ack_attempts, 2);
    assert!(outbox.acked_at.is_some());
    assert!(guard.outbox_rows().unwrap().is_empty());
    let executions = guard
        .journal_rows()
        .unwrap()
        .into_iter()
        .filter(|j| j.event_type == "command.executed" && j.entity_id.as_deref() == Some(CMD_1))
        .count();
    assert_eq!(executions, 1, "command must be recorded as executed once");
    // Token was never stored in plaintext by this flow.
    let token_path = guard.token_path().to_path_buf();
    assert!(!token_path.exists());
}

#[tokio::test]
async fn sync_401_marks_credential_invalid_retains_snapshot_and_recovers() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = test_config(dir.path());
    let clock = FakeClock::new();
    {
        let mut guard = lock_store(&store);
        guard
            .apply_sync(
                PC_ID,
                &json!({"id": PC_ID, "name": "Real-PC-1"}).to_string(),
                Some("available"),
                None,
                &iso(fixed_now()),
                &[ggclient_agent_storage::GameAssignmentInput {
                    pc_id: PC_ID.into(),
                    game_id: GAME_1.into(),
                    name: "Game 1".into(),
                    artwork_url: None,
                    description: None,
                    enabled: true,
                    exe_path: None,
                    launch_args: None,
                    working_dir: None,
                    is_installed: true,
                }],
                &[ggclient_agent_storage::CommandInput {
                    command_id: CMD_1.into(),
                    pc_id: PC_ID.into(),
                    command_type: "sync_games".into(),
                    payload_json: "{}".into(),
                    received_at: iso(fixed_now()),
                }],
            )
            .unwrap();
    }

    let api = FakeApi::new();
    api.push_me(Err(ApiError::Unauthorized {
        code: "unauthorized".into(),
        message: "Invalid device token".into(),
    }));
    let report = sync_once(api.as_ref(), &store, &config, &clock)
        .await
        .unwrap();
    assert!(report.credential_invalid);
    assert_eq!(report.executed_commands, 0);
    assert_eq!(api.calls(), vec!["me".to_string()]);
    {
        let guard = lock_store(&store);
        let state = guard.api_state().unwrap();
        assert_eq!(state.credential_state, "invalid");
        assert_eq!(state.consecutive_failures, 1);
        assert_eq!(
            state.next_retry_at.as_deref(),
            Some(iso(fixed_now() + chrono::Duration::seconds(300)).as_str())
        );
        // Snapshot/assignments retained for diagnosis; command not executed.
        assert_eq!(guard.assignment_count(PC_ID).unwrap(), 1);
        assert!(guard.snapshot().unwrap().is_some());
        assert!(guard
            .pending_command(CMD_1)
            .unwrap()
            .unwrap()
            .executed_at
            .is_none());
    }

    // After the long backoff, a successful /device/me clears credential_invalid.
    clock.advance(300);
    let api2 = FakeApi::new();
    api2.push_me(Ok(make_me("available", 1, &[(CMD_1, "sync_games")])));
    api2.push_ack(Ok(ack_ok(uuid(CMD_1))));
    let report = sync_once(api2.as_ref(), &store, &config, &clock)
        .await
        .unwrap();
    assert!(!report.credential_invalid);
    assert_eq!(report.executed_commands, 1);
    assert_eq!(report.acked, 1);
    let guard = lock_store(&store);
    let state = guard.api_state().unwrap();
    assert_eq!(state.credential_state, "ok");
    assert_eq!(state.consecutive_failures, 0);
    assert!(state.next_retry_at.is_none());
}

#[tokio::test]
async fn sync_network_failure_returns_api_error_without_executing_pending_commands() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = test_config(dir.path());
    let clock = FakeClock::new();
    seed_command(&store, CMD_2, "launch_game");
    let api = FakeApi::new();
    api.push_me(Err(ApiError::Network {
        message: "connection refused".into(),
    }));
    let err = sync_once(api.as_ref(), &store, &config, &clock)
        .await
        .unwrap_err();
    assert!(matches!(err, CoreError::Api(ApiError::Network { .. })));
    let guard = lock_store(&store);
    assert!(guard
        .pending_command(CMD_2)
        .unwrap()
        .unwrap()
        .executed_at
        .is_none());
    assert!(guard.outbox_rows().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// Loop wiring / graceful cancellation
// ---------------------------------------------------------------------------

#[tokio::test]
async fn heartbeat_loop_attempts_once_then_cancels_gracefully() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = test_config(dir.path());
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let setup_api = FakeApi::new();
    setup_api.push_me(Ok(make_me("available", 1, &[])));
    provision(
        &store,
        setup_api.as_ref(),
        &config,
        TOKEN.as_bytes(),
        protector.as_ref(),
        clock.as_ref(),
    )
    .await
    .unwrap();

    let api = FakeApi::new();
    api.push_heartbeat(Ok(heartbeat_ok("available", "2026-12-20T10:00:01Z")));
    api.push_me(Ok(make_me("available", 1, &[])));
    let status = Arc::new(RuntimeStatus::new());
    let runtime = AgentRuntime::new(
        config,
        Arc::clone(&store),
        Some(Arc::clone(&api) as Arc<dyn DeviceApi>),
        Arc::clone(&protector),
        Arc::clone(&clock),
        Arc::new(FixedJitter::midpoint()),
        json!({"os": "linux"}),
        Arc::clone(&status),
    );
    let (controller, signal) = ShutdownController::new();
    let task = tokio::spawn(async move {
        crate::agent::run_agent(runtime, signal).await;
    });

    // Wait until the first heartbeat attempt is persisted.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let state = { lock_store(&store).api_state().unwrap() };
        if state.last_heartbeat_server_received_at.is_some() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "heartbeat loop did not persist a heartbeat in time"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Sync loop also runs /device/me immediately; it has no queued response and
    // backs off, which must not stop the heartbeat loop.
    assert!(status.api_reachable());

    controller.shutdown();
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("loops should stop promptly on shutdown")
        .unwrap();

    assert_eq!(api.calls().iter().filter(|c| *c == "heartbeat").count(), 1);
    let guard = lock_store(&store);
    let state = guard.api_state().unwrap();
    assert_eq!(state.credential_state, "ok");
    assert_eq!(
        state.last_heartbeat_server_received_at.as_deref(),
        Some("2026-12-20T10:00:01Z")
    );
    assert!(guard
        .journal_rows()
        .unwrap()
        .iter()
        .any(|j| j.event_type == "heartbeat.succeeded"));
}

#[tokio::test]
async fn shutdown_before_start_exits_loops_immediately() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = test_config(dir.path());
    let runtime = AgentRuntime::new(
        config,
        store,
        None,
        Arc::new(DevFallbackProtector::new()),
        Arc::new(FakeClock::new()),
        Arc::new(FixedJitter::midpoint()),
        json!({}),
        Arc::new(RuntimeStatus::new()),
    );
    let (controller, signal) = ShutdownController::new();
    controller.shutdown();
    tokio::time::timeout(
        Duration::from_secs(1),
        crate::agent::run_agent(runtime, signal),
    )
    .await
    .expect("already-cancelled loops must not wait for backoff");
}

#[tokio::test]
async fn failed_update_checks_do_not_disturb_heartbeat_or_sync_loops() {
    use std::net::TcpListener;

    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let config = test_config(dir.path());
    assert!(config.auto_update);
    let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let setup_api = FakeApi::new();
    setup_api.push_me(Ok(make_me("available", 1, &[])));
    provision(
        &store,
        setup_api.as_ref(),
        &config,
        TOKEN.as_bytes(),
        protector.as_ref(),
        clock.as_ref(),
    )
    .await
    .unwrap();

    let closed_port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let updater = Arc::new(
        UpdateClient::new(
            UpdateSource::custom(&format!("http://{closed_port}/manifest.json")).unwrap(),
        )
        .unwrap(),
    );

    let api = FakeApi::new();
    api.push_heartbeat(Ok(heartbeat_ok("available", "2026-12-20T10:00:01Z")));
    api.push_me(Ok(make_me("available", 1, &[])));
    let status = Arc::new(RuntimeStatus::new());
    let runtime = AgentRuntime::new(
        config,
        Arc::clone(&store),
        Some(Arc::clone(&api) as Arc<dyn DeviceApi>),
        Arc::clone(&protector),
        Arc::clone(&clock),
        Arc::new(FixedJitter::midpoint()),
        json!({"os": "linux"}),
        Arc::clone(&status),
    )
    .with_update(Arc::clone(&updater), Arc::new(NoopRestarter));

    let (controller, signal) = ShutdownController::new();
    let heartbeat_runtime = runtime.clone();
    let sync_runtime = runtime.clone();
    let update_runtime = runtime.clone();
    let heartbeat_signal = signal.clone();
    let sync_signal = signal.clone();
    let update_signal = signal.clone();
    let heartbeat_task = tokio::spawn(async move {
        crate::agent::run_heartbeat_loop(&heartbeat_runtime, heartbeat_signal).await;
    });
    let sync_task = tokio::spawn(async move {
        run_sync_loop(&sync_runtime, sync_signal).await;
    });
    let update_updater = Arc::clone(&updater);
    let update_task = tokio::spawn(async move {
        run_update_loop_with_schedule(
            &update_runtime,
            update_updater.as_ref(),
            update_signal,
            Duration::from_millis(5),
            Duration::from_millis(15),
        )
        .await;
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let state = { lock_store(&store).api_state().unwrap() };
        if state.last_heartbeat_server_received_at.is_some() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "heartbeat loop did not persist a heartbeat in time"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !update_task.is_finished(),
        "failed update checks must keep the update loop alive"
    );
    assert!(status.api_reachable());
    assert_eq!(api.calls().iter().filter(|c| *c == "heartbeat").count(), 1);

    controller.shutdown();
    tokio::time::timeout(Duration::from_secs(3), async {
        heartbeat_task.await.unwrap();
        sync_task.await.unwrap();
        update_task.await.unwrap();
    })
    .await
    .expect("all loops should stop promptly on shutdown");
}

#[tokio::test]
async fn disabled_auto_update_loop_returns_without_waiting() {
    let dir = tempdir().unwrap();
    let store = open_store(dir.path());
    let mut config = test_config(dir.path());
    config.auto_update = false;
    let updater = Arc::new(
        UpdateClient::new(UpdateSource::custom("http://127.0.0.1:1/manifest.json").unwrap())
            .unwrap(),
    );
    let runtime = AgentRuntime::new(
        config,
        store,
        None,
        Arc::new(DevFallbackProtector::new()),
        Arc::new(FakeClock::new()),
        Arc::new(FixedJitter::midpoint()),
        json!({}),
        Arc::new(RuntimeStatus::new()),
    )
    .with_update(updater, Arc::new(NoopRestarter));
    let (_controller, signal) = ShutdownController::new();
    tokio::time::timeout(
        Duration::from_millis(200),
        run_update_loop(&runtime, signal),
    )
    .await
    .expect("disabled update loop must return immediately");
}

// ---------------------------------------------------------------------------
// First-run setup wizard: storage, API, IPC and handler integration
// ---------------------------------------------------------------------------

mod setup_tests {
    use super::*;
    use crate::setup::FixedPathExistence;
    use ggclient_api::WorkspaceResponse;
    use ggclient_ipc::{IpcError, SetupCompleteParams, SetupConnectParams, SetupSetGamePathParams};

    fn setup_handler(
        store: &SharedStore,
        config: &Arc<Config>,
        protector: &Arc<dyn SecretProtector>,
        clock: &Arc<dyn Clock>,
        api: Option<Arc<FakeApi>>,
        present: bool,
    ) -> AgentIpcHandler {
        let handler = AgentIpcHandler::new(
            Arc::clone(store),
            Arc::clone(protector),
            Arc::new(RuntimeStatus::new()),
            Arc::clone(config),
            Arc::clone(clock),
        )
        .with_path_checker(if present {
            FixedPathExistence::all_present()
        } else {
            FixedPathExistence::none_present()
        });
        match api {
            Some(fake) => handler.with_api(fake),
            None => handler,
        }
    }

    fn workspace_response(games: Vec<WorkspaceGame>) -> WorkspaceResponse {
        WorkspaceResponse {
            tenant: TenantInfo {
                id: TENANT_ID.into(),
                name: "Neon Arcade".into(),
                slug: "neon-arcade".into(),
                currency: Some("USD".into()),
                timezone: Some("UTC".into()),
            },
            branch: BranchInfo {
                id: BRANCH_ID.into(),
                name: "Downtown".into(),
            },
            pc: Some(WorkspacePc {
                id: PC_ID.into(),
                name: "Station 04".into(),
            }),
            games,
        }
    }

    fn ws_game(
        game_id: &str,
        name: &str,
        enabled: bool,
        exe_path: Option<&str>,
        path_source: Option<&str>,
    ) -> WorkspaceGame {
        WorkspaceGame {
            game_id: game_id.into(),
            installation_id: format!("inst-{game_id}"),
            name: name.into(),
            artwork_url: Some("https://cdn.example/art.png".into()),
            description: Some(format!("{name} description")),
            enabled,
            exe_path: exe_path.map(ToString::to_string),
            working_dir: None,
            launch_args: Some("--panel-arg".into()),
            path_source: path_source.map(ToString::to_string),
        }
    }

    fn no_tenant_me() -> DeviceMeResponse {
        let mut me = make_me("available", 0, &[]);
        me.tenant = None;
        me.branch = None;
        me
    }

    async fn connect(
        handler: &AgentIpcHandler,
        slug: &str,
    ) -> Result<ggclient_ipc::SetupConnectResult, IpcError> {
        handler
            .setup_connect_workspace(&SetupConnectParams {
                workspace_slug: slug.into(),
                device_token: Some(TOKEN.into()),
                pairing_code: None,
            })
            .await
    }

    async fn connect_with_pairing_code(
        handler: &AgentIpcHandler,
        slug: &str,
        code: &str,
    ) -> Result<ggclient_ipc::SetupConnectResult, IpcError> {
        handler
            .setup_connect_workspace(&SetupConnectParams {
                workspace_slug: slug.into(),
                device_token: None,
                pairing_code: Some(code.into()),
            })
            .await
    }

    #[tokio::test]
    async fn setup_connect_validates_workspace_token_and_rejects_mismatch_without_storing() {
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let api = FakeApi::new();
        let handler = setup_handler(&store, &config, &protector, &clock, Some(api.clone()), true);

        // Fresh station: setup needed, no workspace cached, no games.
        let state = handler.get_setup_state().await.unwrap();
        assert!(state.needs_setup);
        assert!(state.workspace.is_none());
        assert!(state.games.is_empty());

        // Mismatched workspace slug is rejected generically and stores nothing.
        api.push_me(Ok(make_me("available", 0, &[])));
        let err = connect(&handler, "other-cafe").await.unwrap_err();
        assert_eq!(err.code, "workspace_connect_failed");
        assert_eq!(err.message, "Workspace or device token is invalid.");
        {
            let guard = lock_store(&store);
            assert!(guard.provisioning().unwrap().is_none());
            assert!(!guard.token_path().exists());
            assert!(guard.workspace_cache().unwrap().is_none());
            assert!(guard.journal_rows().unwrap().is_empty());
        }

        // Unauthorized token maps to the same generic error with no persistence.
        api.push_me(Err(ApiError::Unauthorized {
            code: "unauthorized".into(),
            message: "Invalid device token".into(),
        }));
        let err = connect(&handler, "neon-arcade").await.unwrap_err();
        assert_eq!(err.code, "workspace_connect_failed");
        assert_eq!(err.message, "Workspace or device token is invalid.");
        assert!(lock_store(&store).provisioning().unwrap().is_none());

        // Case-insensitive slug match connects and caches café identity.
        api.push_me(Ok(make_me("available", 0, &[])));
        let result = connect(&handler, "Neon-Arcade").await.unwrap();
        assert!(result.connected);
        assert_eq!(result.workspace.name, "Neon Arcade");
        assert_eq!(result.workspace.slug, "neon-arcade");
        assert_eq!(result.station_name, "Real-PC-1");
        {
            let guard = lock_store(&store);
            assert!(guard.provisioning().unwrap().is_some());
            assert_eq!(
                guard.load_token(protector.as_ref()).unwrap(),
                TOKEN.as_bytes()
            );
            let cache = guard.workspace_cache().unwrap().unwrap();
            assert_eq!(cache.tenant_slug.as_deref(), Some("neon-arcade"));
            assert_eq!(cache.tenant_name.as_deref(), Some("Neon Arcade"));
            assert!(guard
                .journal_rows()
                .unwrap()
                .iter()
                .any(|j| j.event_type == "setup.workspace_connected"
                    && j.entity_id.as_deref() == Some(PC_ID)));
            // Audit journal never contains the token.
            assert!(guard
                .journal_rows()
                .unwrap()
                .iter()
                .all(|j| !j.details_json.contains(TOKEN)));
        }

        // Still needs setup until game paths are added and setup completes.
        let state = handler.get_setup_state().await.unwrap();
        assert!(state.needs_setup);
        let workspace = state.workspace.unwrap();
        assert_eq!(workspace.slug.as_deref(), Some("neon-arcade"));
        assert_eq!(workspace.name.as_deref(), Some("Neon Arcade"));
        // Default cards are exposed even before fetching /device/workspace.
        assert_eq!(state.games.len(), 6);
        assert!(state.games.iter().all(|g| !g.path_added));

        // get_status carries the café name and setup status.
        let status = handler.get_status().unwrap();
        assert_eq!(status.workspace_name, "Neon Arcade");
        assert!(status.needs_setup);
        assert!(!status.setup_completed);

        // Invalid params are rejected by the handler directly as well.
        let err = handler
            .setup_connect_workspace(&SetupConnectParams {
                workspace_slug: "neon arcade".into(),
                device_token: Some(TOKEN.into()),
                pairing_code: None,
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_request");
        let err = handler
            .setup_connect_workspace(&SetupConnectParams {
                workspace_slug: "neon-arcade".into(),
                device_token: Some("  ".into()),
                pairing_code: None,
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_request");
        let err = handler
            .setup_connect_workspace(&SetupConnectParams {
                workspace_slug: "neon-arcade".into(),
                device_token: Some("ggdev_leaky".into()),
                pairing_code: Some("123456".into()),
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_request");
        for params in [
            SetupConnectParams {
                workspace_slug: "neon-arcade".into(),
                device_token: Some("ggdev_leaky".into()),
                pairing_code: None,
            },
            SetupConnectParams {
                workspace_slug: "neon-arcade".into(),
                device_token: None,
                pairing_code: Some("654321".into()),
            },
        ] {
            let debug = format!("{params:?}");
            assert!(!debug.contains("ggdev_leaky"));
            assert!(!debug.contains("654321"));
        }
    }

    #[tokio::test]
    async fn setup_connect_pairing_code_exchanges_for_token_then_validates_and_persists() {
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let api = FakeApi::new();
        let handler = setup_handler(&store, &config, &protector, &clock, Some(api.clone()), true);

        api.push_pair(Ok(PairResponse {
            token: TOKEN.into(),
        }));
        api.push_me(Ok(make_me("available", 0, &[])));
        let result = connect_with_pairing_code(&handler, "Neon-Arcade", "012345")
            .await
            .unwrap();
        assert!(result.connected);
        assert_eq!(result.workspace.name, "Neon Arcade");
        assert_eq!(result.workspace.slug, "neon-arcade");
        assert_eq!(result.station_name, "Real-PC-1");
        assert_eq!(api.calls(), vec!["pair", "me"]);
        let pair_calls = api.pair_calls();
        assert_eq!(pair_calls.len(), 1);
        assert_eq!(pair_calls[0].workspace_slug, "Neon-Arcade");
        assert_eq!(pair_calls[0].code, "012345");
        assert!(!format!("{:?}", pair_calls[0]).contains("012345"));
        {
            let guard = lock_store(&store);
            assert!(guard.provisioning().unwrap().is_some());
            assert_eq!(
                guard.load_token(protector.as_ref()).unwrap(),
                TOKEN.as_bytes()
            );
            let cache = guard.workspace_cache().unwrap().unwrap();
            assert_eq!(cache.tenant_slug.as_deref(), Some("neon-arcade"));
            assert_eq!(cache.tenant_name.as_deref(), Some("Neon Arcade"));
            let journal = guard.journal_rows().unwrap();
            assert!(journal
                .iter()
                .any(|j| j.event_type == "setup.workspace_connected"));
            assert!(journal
                .iter()
                .all(|j| !j.details_json.contains(TOKEN) && !j.details_json.contains("012345")));
        }
    }

    #[tokio::test]
    async fn setup_connect_pairing_failures_are_generic_and_never_persist() {
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let api = FakeApi::new();
        let handler = setup_handler(&store, &config, &protector, &clock, Some(api.clone()), true);

        // Malformed pairing code is rejected before any API call.
        for bad in ["12345", "12345a", " 123456", "1234567"] {
            let err = connect_with_pairing_code(&handler, "neon-arcade", bad)
                .await
                .unwrap_err();
            assert_eq!(err.code, "invalid_request");
            assert!(!err.message.contains(bad.trim()));
        }
        assert!(api.calls().is_empty());
        assert!(api.pair_calls().is_empty());

        // API rejection details are replaced with generic copy; the code,
        // raw token and server message never leak or persist.
        api.push_pair(Err(ApiError::Validation {
            status: 422,
            code: "invalid_pairing_code".into(),
            message: "pairing code 012345 is expired for ggdev_top_secret".into(),
        }));
        let err = connect_with_pairing_code(&handler, "neon-arcade", "012345")
            .await
            .unwrap_err();
        assert_eq!(err.code, "workspace_connect_failed");
        assert_eq!(err.message, "Workspace or device token is invalid.");
        assert!(!err.message.contains("012345"));
        assert!(!err.message.contains("ggdev_top_secret"));
        assert!(!err.message.contains("expired"));
        assert_eq!(api.calls(), vec!["pair"]);

        // Invalid returned tokens are rejected without calling /device/me.
        for bad_token in ["", "   ", "bad\ntoken"] {
            api.push_pair(Ok(PairResponse {
                token: bad_token.into(),
            }));
            let err = connect_with_pairing_code(&handler, "neon-arcade", "123456")
                .await
                .unwrap_err();
            assert_eq!(err.code, "workspace_connect_failed");
            assert!(!err.message.contains("bad"));
        }
        assert_eq!(api.calls(), vec!["pair", "pair", "pair", "pair"]);

        // A paired token still goes through /device/me and workspace matching;
        // mismatch stores nothing.
        let mut wrong_tenant = make_me("available", 0, &[]);
        wrong_tenant.tenant.as_mut().unwrap().slug = "other-cafe".into();
        api.push_pair(Ok(PairResponse {
            token: TOKEN.into(),
        }));
        api.push_me(Ok(wrong_tenant));
        let err = connect_with_pairing_code(&handler, "neon-arcade", "123456")
            .await
            .unwrap_err();
        assert_eq!(err.code, "workspace_connect_failed");
        {
            let guard = lock_store(&store);
            assert!(guard.provisioning().unwrap().is_none());
            assert!(!guard.token_path().exists());
            assert!(guard.workspace_cache().unwrap().is_none());
            assert!(guard.journal_rows().unwrap().is_empty());
        }

        // Rate limits stay retryable; forbidden pairing requests stay generic.
        api.push_pair(Ok(PairResponse {
            token: TOKEN.into(),
        }));
        api.push_me(Err(ApiError::RateLimited {
            code: "rate_limited".into(),
            message: "slow down for ggdev_top_secret".into(),
            retry_after: None,
        }));
        let err = connect_with_pairing_code(&handler, "neon-arcade", "123456")
            .await
            .unwrap_err();
        assert_eq!(err.code, "rate_limited");
        assert!(!err.message.contains("ggdev_top_secret"));
        api.push_pair(Err(ApiError::Forbidden {
            code: "forbidden".into(),
            message: "code 123456 forbidden".into(),
        }));
        let err = connect_with_pairing_code(&handler, "neon-arcade", "123456")
            .await
            .unwrap_err();
        assert_eq!(err.code, "workspace_connect_failed");
        assert!(!err.message.contains("123456"));
        assert!(lock_store(&store).provisioning().unwrap().is_none());
    }

    #[tokio::test]
    async fn setup_connect_maps_network_rate_limit_and_missing_tenant_safely() {
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let api = FakeApi::new();
        let handler = setup_handler(&store, &config, &protector, &clock, Some(api.clone()), true);

        api.push_me(Err(ApiError::Network {
            message: "connection refused to http://127.0.0.1".into(),
        }));
        let err = connect(&handler, "neon-arcade").await.unwrap_err();
        assert_eq!(err.code, "api_unreachable");
        assert!(!err.message.contains("127.0.0.1"));

        api.push_me(Err(ApiError::RateLimited {
            code: "rate_limited".into(),
            message: "slow down".into(),
            retry_after: None,
        }));
        let err = connect(&handler, "neon-arcade").await.unwrap_err();
        assert_eq!(err.code, "rate_limited");

        // A device response without tenant metadata cannot prove workspace match.
        api.push_me(Ok(no_tenant_me()));
        let err = connect(&handler, "neon-arcade").await.unwrap_err();
        assert_eq!(err.code, "workspace_connect_failed");
        assert!(lock_store(&store).provisioning().unwrap().is_none());
    }

    #[tokio::test]
    async fn get_setup_games_returns_defaults_when_panel_empty_and_marks_local_paths() {
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let api = FakeApi::new();
        let handler = setup_handler(&store, &config, &protector, &clock, Some(api.clone()), true);

        // Not connected yet -> get_setup_games refuses.
        let err = handler.get_setup_games().await.unwrap_err();
        assert_eq!(err.code, "workspace_not_connected");

        api.push_me(Ok(make_me("available", 0, &[])));
        connect(&handler, "neon-arcade").await.unwrap();

        api.push_workspace(Ok(workspace_response(vec![])));
        let games = handler.get_setup_games().await.unwrap().games;
        let names: Vec<&str> = games.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Valorant",
                "Counter-Strike 2",
                "GTA V",
                "Fortnite",
                "Apex Legends",
                "Dota 2"
            ]
        );
        assert_eq!(games.len(), 6);
        for game in &games {
            assert!(!game.path_added);
            assert!(game.path_source.is_none());
            assert!(game.description.is_some());
            // Fortnite has no stable direct artwork URL and falls back to the
            // generated local cover; the other templates carry verified URLs.
            if game.game_id == "default-fortnite" {
                assert!(game.artwork_url.is_none());
            } else {
                assert!(game.artwork_url.is_some(), "{} needs artwork", game.game_id);
            }
        }
        assert_eq!(games[0].game_id, "default-valorant");
        assert_eq!(games[0].installation_id, "inst-default-valorant");
        assert_eq!(
            games[0].artwork_url.as_deref(),
            Some("https://media.valorant-api.com/maps/7eaecc1b-4337-bbf6-6ab9-04b8f06b3319/splash.png")
        );
        let fortnite = games
            .iter()
            .find(|g| g.game_id == "default-fortnite")
            .unwrap();
        assert_eq!(fortnite.artwork_url, None);

        // Add a local path for a default template.
        let params = SetupSetGamePathParams {
            game_id: "default-valorant".into(),
            exe_path: "C:\\Secret\\Riot Games\\VALORANT\\valorant.exe".into(),
            working_dir: Some("C:\\Secret\\Riot Games\\VALORANT".into()),
            launch_args: Some("-fullscreen".into()),
        };
        let saved = handler.setup_set_game_path(&params).await.unwrap();
        assert_eq!(saved.game_id, "default-valorant");
        assert!(saved.saved);
        assert_eq!(saved.path_source, "local");
        let serialized = serde_json::to_string(&saved).unwrap();
        assert!(!serialized.contains("Secret"));
        assert!(!serialized.contains("valorant.exe"));

        // Next fetch shows path_added on the configured template only.
        api.push_workspace(Ok(workspace_response(vec![])));
        let games = handler.get_setup_games().await.unwrap().games;
        let valorant = games
            .iter()
            .find(|g| g.game_id == "default-valorant")
            .unwrap();
        assert!(valorant.path_added);
        assert_eq!(valorant.path_source.as_deref(), Some("local"));
        assert!(games
            .iter()
            .filter(|g| g.game_id != "default-valorant")
            .all(|g| !g.path_added && g.path_source.is_none()));
        // Setup state games expose the same safe fields.
        let state = handler.get_setup_state().await.unwrap();
        assert!(state
            .games
            .iter()
            .any(|g| g.game_id == "default-valorant" && g.path_added));
        let serialized_state = serde_json::to_string(&state).unwrap();
        for needle in ["Secret", "valorant.exe", "-fullscreen", "Riot Games"] {
            assert!(!serialized_state.contains(needle), "leaked {needle}");
        }

        // Offline (API failure) with cached local games falls back to local data.
        api.push_workspace(Err(ApiError::Network {
            message: "down".into(),
        }));
        let games = handler.get_setup_games().await.unwrap().games;
        assert!(games
            .iter()
            .any(|g| g.game_id == "default-valorant" && g.path_added));
    }

    #[tokio::test]
    async fn get_setup_games_filters_disabled_panel_games_and_reports_path_sources() {
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let api = FakeApi::new();
        let handler = setup_handler(&store, &config, &protector, &clock, Some(api.clone()), true);
        api.push_me(Ok(make_me("available", 0, &[])));
        connect(&handler, "neon-arcade").await.unwrap();

        let g1 = "44444444-4444-4444-8444-000000000101";
        let g2 = "44444444-4444-4444-8444-000000000102";
        let g3 = "44444444-4444-4444-8444-000000000103";
        let g4 = "44444444-4444-4444-8444-000000000104";
        api.push_workspace(Ok(workspace_response(vec![
            ws_game(
                g1,
                "Panel Ready",
                true,
                Some("C:\\Panel\\ready.exe"),
                Some("panel"),
            ),
            ws_game(g2, "Panel Missing", true, None, None),
            ws_game(
                g3,
                "Panel Disabled",
                false,
                Some("C:\\Panel\\off.exe"),
                Some("panel"),
            ),
            ws_game(
                g4,
                "Device Saved",
                true,
                Some("D:\\Device\\saved.exe"),
                Some("device"),
            ),
        ])));
        let games = handler.get_setup_games().await.unwrap().games;
        // Cards are sorted by name (case-insensitive) and disabled games are hidden.
        let ids: Vec<&str> = games.iter().map(|g| g.game_id.as_str()).collect();
        assert_eq!(ids, vec![g4, g2, g1]);
        assert!(games[0].path_added);
        assert_eq!(games[0].path_source.as_deref(), Some("device"));
        assert!(!games[1].path_added);
        assert_eq!(games[1].path_source, None);
        assert!(games[2].path_added);
        assert_eq!(games[2].path_source.as_deref(), Some("panel"));
        let serialized = serde_json::to_string(&games).unwrap();
        for needle in ["C:\\\\Panel", "D:\\\\Device", "ready.exe", "--panel-arg"] {
            assert!(!serialized.contains(needle), "leaked {needle}");
        }

        // No cache at all + API failure returns a friendly unreachable error.
        let fresh_dir = tempdir().unwrap();
        let fresh_store = open_store(fresh_dir.path());
        let fresh_config = Arc::new(test_config(fresh_dir.path()));
        let fresh_api = FakeApi::new();
        let fresh_handler = setup_handler(
            &fresh_store,
            &fresh_config,
            &protector,
            &clock,
            Some(fresh_api.clone()),
            true,
        );
        fresh_api.push_me(Ok(make_me("available", 0, &[])));
        connect(&fresh_handler, "neon-arcade").await.unwrap();
        fresh_api.push_workspace(Err(ApiError::Network {
            message: "http://127.0.0.1 unreachable".into(),
        }));
        let err = fresh_handler.get_setup_games().await.unwrap_err();
        assert_eq!(err.code, "api_unreachable");
        assert!(!err.message.contains("127.0.0.1"));
    }

    #[tokio::test]
    async fn setup_set_game_path_reports_panel_games_and_local_fallback_rules() {
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());

        // Offline/not connected: local template saves without any API call.
        let offline_handler = setup_handler(&store, &config, &protector, &clock, None, true);
        let saved = offline_handler
            .setup_set_game_path(&SetupSetGamePathParams {
                game_id: "default-cs2".into(),
                exe_path: "/opt/steam/steamapps/common/Counter-Strike 2/game.exe".into(),
                working_dir: None,
                launch_args: None,
            })
            .await
            .unwrap();
        assert_eq!(saved.path_source, "local");
        // OP list_games returns the configured local template even before provisioning.
        let list = offline_handler.list_games().unwrap();
        assert_eq!(list.games.len(), 1);
        assert_eq!(list.games[0].game_id, "default-cs2");

        // Unknown game ids are rejected.
        let err = offline_handler
            .setup_set_game_path(&SetupSetGamePathParams {
                game_id: "not-a-template".into(),
                exe_path: "/opt/game.exe".into(),
                working_dir: None,
                launch_args: None,
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "game_not_found");

        // Connected station with a panel-assigned game.
        let store2_dir = tempdir().unwrap();
        let store2 = open_store(store2_dir.path());
        let config2 = Arc::new(test_config(store2_dir.path()));
        let api2 = FakeApi::new();
        let handler = setup_handler(
            &store2,
            &config2,
            &protector,
            &clock,
            Some(api2.clone()),
            true,
        );
        let panel_game = "44444444-4444-4444-8444-000000000201";
        let mut me = make_me("available", 0, &[]);
        me.pc.games.push(GameAssignment {
            pc_id: uuid(PC_ID),
            game_id: uuid(panel_game),
            name: "Panel Shooter".into(),
            artwork_url: Some("https://cdn.example/shooter.png".into()),
            description: Some("Shoot things".into()),
            enabled: true,
            exe_path: None,
            launch_args: None,
            working_dir: None,
            is_installed: false,
            updated_at: None,
        });
        api2.push_me(Ok(me));
        connect(&handler, "neon-arcade").await.unwrap();

        // Panel PUT failure surfaces a friendly error and does not save a path.
        api2.push_install(Err(ApiError::NotFound {
            code: "not_found".into(),
            message: "Game installation not found".into(),
        }));
        let err = handler
            .setup_set_game_path(&SetupSetGamePathParams {
                game_id: panel_game.into(),
                exe_path: "D:\\Games\\Panel Shooter\\game.exe".into(),
                working_dir: None,
                launch_args: None,
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "game_not_assigned");
        assert!(handler
            .list_games()
            .unwrap()
            .games
            .iter()
            .all(|g| g.game_id != panel_game));

        // Successful PUT: sent exact path/args, stores locally as device source,
        // returns path_source "panel" and never returns the path.
        api2.push_install(Ok(GameInstallationResponse {
            game_id: panel_game.into(),
            installation_id: "inst-panel".into(),
            accepted: true,
            path_source: Some("device".into()),
        }));
        let saved = handler
            .setup_set_game_path(&SetupSetGamePathParams {
                game_id: panel_game.into(),
                exe_path: "D:\\Games\\Panel Shooter\\game.exe".into(),
                working_dir: Some("D:\\Games\\Panel Shooter".into()),
                launch_args: Some("-windowed".into()),
            })
            .await
            .unwrap();
        assert!(saved.saved);
        assert_eq!(saved.path_source, "panel");
        assert!(!serde_json::to_string(&saved)
            .unwrap()
            .contains("Panel Shooter"));
        {
            let calls = api2.install_calls.lock().unwrap();
            // Two attempts were recorded: the rejected one and this success.
            assert_eq!(calls.len(), 2);
            let (game_id, request) = &calls[1];
            assert_eq!(game_id, panel_game);
            assert_eq!(request.exe_path, "D:\\Games\\Panel Shooter\\game.exe");
            assert_eq!(
                request.working_dir.as_deref(),
                Some("D:\\Games\\Panel Shooter")
            );
            assert_eq!(request.launch_args.as_deref(), Some("-windowed"));
            assert!(!format!("{request:?}").contains("Panel Shooter"));
        }
        let list = handler.list_games().unwrap();
        assert_eq!(list.games.len(), 1);
        assert_eq!(list.games[0].game_id, panel_game);
        assert_eq!(list.games[0].name, "Panel Shooter");
        let stored_path = lock_store(&store2).game_path(panel_game).unwrap().unwrap();
        assert_eq!(stored_path.path_source, "device");
        assert_eq!(stored_path.exe_path, "D:\\Games\\Panel Shooter\\game.exe");

        // Workspace refresh now reports path_added true from the device path.
        api2.push_workspace(Ok(workspace_response(vec![ws_game(
            panel_game,
            "Panel Shooter",
            true,
            None,
            None,
        )])));
        let games = handler.get_setup_games().await.unwrap().games;
        assert_eq!(games.len(), 1);
        assert!(games[0].path_added);
        assert_eq!(games[0].path_source.as_deref(), Some("device"));

        // Rejected PUT response (accepted: false) is an error.
        api2.push_install(Ok(GameInstallationResponse {
            game_id: panel_game.into(),
            installation_id: "inst-panel".into(),
            accepted: false,
            path_source: None,
        }));
        let err = handler
            .setup_set_game_path(&SetupSetGamePathParams {
                game_id: panel_game.into(),
                exe_path: "D:\\Other\\game.exe".into(),
                working_dir: None,
                launch_args: None,
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "setup_save_failed");
    }

    #[tokio::test]
    async fn setup_set_game_path_existence_check_and_portable_validation() {
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let handler = setup_handler(&store, &config, &protector, &clock, None, false);

        let missing = handler
            .setup_set_game_path(&SetupSetGamePathParams {
                game_id: "default-dota-2".into(),
                exe_path: "C:\\VerySecret\\Dota 2\\game\\bin\\win64\\dota2.exe".into(),
                working_dir: None,
                launch_args: None,
            })
            .await
            .unwrap_err();
        assert_eq!(missing.code, "path_not_found");
        for needle in ["VerySecret", "dota2.exe", "C:\\\\"] {
            assert!(!missing.message.contains(needle));
        }
        assert!(lock_store(&store)
            .game_path("default-dota-2")
            .unwrap()
            .is_none());

        for bad in [
            "",
            "relative.exe",
            "C:relative.exe",
            "/",
            "C:\\Games\\..\\escape.exe",
            "C:\\Games\\bad\u{0001}.exe",
            "/opt/games/game.exe/",
        ] {
            let err = handler
                .setup_set_game_path(&SetupSetGamePathParams {
                    game_id: "default-dota-2".into(),
                    exe_path: bad.into(),
                    working_dir: None,
                    launch_args: None,
                })
                .await
                .unwrap_err();
            assert_eq!(err.code, "invalid_request", "path {bad:?}");
            if !bad.is_empty() {
                assert!(!err.message.contains(bad));
            }
        }
        // Valid POSIX/dev and Windows paths pass validation; existence checker
        // then decides (always true in this injected instance).
        let handler_present = setup_handler(&store, &config, &protector, &clock, None, true);
        for path in [
            "/opt/games/dota.exe",
            "C:\\Games\\dota.exe",
            "\\\\server\\share\\dota.exe",
        ] {
            let result = handler_present
                .setup_set_game_path(&SetupSetGamePathParams {
                    game_id: "default-dota-2".into(),
                    exe_path: path.into(),
                    working_dir: None,
                    launch_args: None,
                })
                .await
                .unwrap();
            assert!(result.saved, "path {path}");
        }
        // Bad working_dir / launch args / game id are rejected.
        for params in [
            SetupSetGamePathParams {
                game_id: "default-dota-2".into(),
                exe_path: "/opt/dota.exe".into(),
                working_dir: Some("relative".into()),
                launch_args: None,
            },
            SetupSetGamePathParams {
                game_id: "default-dota-2".into(),
                exe_path: "/opt/dota.exe".into(),
                working_dir: None,
                launch_args: Some("-a\nb".into()),
            },
            SetupSetGamePathParams {
                game_id: "../dota".into(),
                exe_path: "/opt/dota.exe".into(),
                working_dir: None,
                launch_args: None,
            },
        ] {
            let err = handler_present
                .setup_set_game_path(&params)
                .await
                .unwrap_err();
            assert_eq!(err.code, "invalid_request");
        }
    }

    #[tokio::test]
    async fn setup_complete_gates_on_connected_workspace_and_added_paths_and_is_idempotent() {
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let api = FakeApi::new();
        let handler = setup_handler(&store, &config, &protector, &clock, Some(api.clone()), true);

        // Not connected -> gated.
        let err = handler
            .setup_complete(&SetupCompleteParams::default())
            .await
            .unwrap_err();
        assert_eq!(err.code, "workspace_not_connected");
        assert!(!lock_store(&store).setup_completed().unwrap());

        api.push_me(Ok(make_me("available", 0, &[])));
        connect(&handler, "neon-arcade").await.unwrap();
        // Connected but no path added -> gated.
        let err = handler
            .setup_complete(&SetupCompleteParams::default())
            .await
            .unwrap_err();
        assert_eq!(err.code, "setup_incomplete");
        let err = handler
            .setup_complete(&SetupCompleteParams {
                game_ids: Some(vec!["default-valorant".into()]),
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "setup_incomplete");
        assert!(!lock_store(&store).setup_completed().unwrap());

        handler
            .setup_set_game_path(&SetupSetGamePathParams {
                game_id: "default-valorant".into(),
                exe_path: "/opt/valorant/game.exe".into(),
                working_dir: None,
                launch_args: None,
            })
            .await
            .unwrap();
        // Unknown/unconfigured selected game id still blocks completion.
        let err = handler
            .setup_complete(&SetupCompleteParams {
                game_ids: Some(vec!["default-valorant".into(), "default-cs2".into()]),
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "setup_incomplete");
        // Invalid ids are rejected as invalid_request.
        let err = handler
            .setup_complete(&SetupCompleteParams {
                game_ids: Some(vec!["bad id".into()]),
            })
            .await
            .unwrap_err();
        assert_eq!(err.code, "invalid_request");

        let completed = handler
            .setup_complete(&SetupCompleteParams {
                game_ids: Some(vec!["default-valorant".into()]),
            })
            .await
            .unwrap();
        assert!(completed.completed);
        assert!(lock_store(&store).setup_completed().unwrap());
        assert!(!handler.get_setup_state().await.unwrap().needs_setup);
        let status = handler.get_status().unwrap();
        assert!(status.setup_completed);
        assert!(!status.needs_setup);
        // Idempotent re-run.
        let again = handler
            .setup_complete(&SetupCompleteParams::default())
            .await
            .unwrap();
        assert!(again.completed);
        {
            let guard = lock_store(&store);
            assert!(guard.setup_completed().unwrap());
            let completed_events = guard
                .journal_rows()
                .unwrap()
                .into_iter()
                .filter(|j| j.event_type == "setup.completed")
                .count();
            assert!(completed_events >= 1);
            assert!(guard
                .journal_rows()
                .unwrap()
                .iter()
                .all(|j| !j.details_json.contains("/opt/valorant")));
        }
    }

    #[tokio::test]
    async fn list_games_filters_to_added_paths_and_sync_preserves_local_paths_and_updates_cafe_name(
    ) {
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let api = FakeApi::new();
        let handler = setup_handler(&store, &config, &protector, &clock, Some(api.clone()), true);

        let with_path = GAME_1;
        let without_path = GAME_2;
        let mut me = make_me("available", 0, &[]);
        me.pc.games.push(GameAssignment {
            pc_id: uuid(PC_ID),
            game_id: uuid(with_path),
            name: "With Path".into(),
            artwork_url: None,
            description: None,
            enabled: true,
            exe_path: Some("C:\\Server\\with.exe".into()),
            launch_args: None,
            working_dir: None,
            is_installed: true,
            updated_at: None,
        });
        me.pc.games.push(GameAssignment {
            pc_id: uuid(PC_ID),
            game_id: uuid(without_path),
            name: "No Path".into(),
            artwork_url: None,
            description: None,
            enabled: true,
            exe_path: None,
            launch_args: None,
            working_dir: None,
            is_installed: false,
            updated_at: None,
        });
        api.push_me(Ok(me.clone()));
        connect(&handler, "neon-arcade").await.unwrap();

        // Only the panel game with an effective exe path is listed.
        let list = handler.list_games().unwrap();
        assert_eq!(list.games.len(), 1);
        assert_eq!(list.games[0].game_id, with_path);
        assert_eq!(list.games[0].health, ggclient_ipc::GameHealth::Unknown);
        let serialized = serde_json::to_string(&list).unwrap();
        assert!(!serialized.contains("with.exe"));
        assert!(!serialized.contains("C:\\\\Server"));

        // Setup saves a device path locally for this panel game.
        api.push_install(Ok(GameInstallationResponse {
            game_id: with_path.into(),
            installation_id: "inst-with".into(),
            accepted: true,
            path_source: Some("device".into()),
        }));
        handler
            .setup_set_game_path(&SetupSetGamePathParams {
                game_id: with_path.into(),
                exe_path: "D:\\Local\\Override\\with.exe".into(),
                working_dir: Some("D:\\Local\\Override".into()),
                launch_args: Some("--keep".into()),
            })
            .await
            .unwrap();

        // Sync returns the same games with exe_path null and a renamed café.
        let mut renamed = me;
        renamed.tenant.as_mut().unwrap().name = "Neon Arcade Renamed".into();
        for game in &mut renamed.pc.games {
            game.exe_path = None;
            game.launch_args = None;
            game.working_dir = None;
        }
        api.push_me(Ok(renamed));
        let report = sync_once(api.as_ref(), &store, &config, clock.as_ref())
            .await
            .unwrap();
        assert_eq!(report.assignments, 2);
        {
            let guard = lock_store(&store);
            let assignments = guard.game_assignments(PC_ID).unwrap();
            let row = assignments.iter().find(|g| g.game_id == with_path).unwrap();
            assert_eq!(
                row.exe_path.as_deref(),
                Some("D:\\Local\\Override\\with.exe")
            );
            assert_eq!(row.launch_args.as_deref(), Some("--keep"));
            assert_eq!(row.working_dir.as_deref(), Some("D:\\Local\\Override"));
            let no_path = assignments
                .iter()
                .find(|g| g.game_id == without_path)
                .unwrap();
            assert!(no_path.exe_path.is_none());
            let cache = guard.workspace_cache().unwrap().unwrap();
            assert_eq!(cache.tenant_name.as_deref(), Some("Neon Arcade Renamed"));
            let journal = guard.journal_rows().unwrap();
            assert!(journal
                .iter()
                .any(|j| j.event_type == "sync.applied" && j.details_json.contains("assignments")));
            assert!(journal
                .iter()
                .all(|j| !j.details_json.contains("Override")
                    && !j.details_json.contains("with.exe")));
        }
        // The local path survives sync and café name updates in status/list.
        let list = handler.list_games().unwrap();
        assert_eq!(list.games.len(), 1);
        assert_eq!(list.games[0].game_id, with_path);
        let status = handler.get_status().unwrap();
        assert_eq!(status.workspace_name, "Neon Arcade Renamed");
    }

    #[tokio::test]
    async fn status_cafe_name_falls_back_only_when_tenant_name_is_unknown() {
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let api = FakeApi::new();
        api.push_me(Ok(no_tenant_me()));
        provision(
            &store,
            api.as_ref(),
            config.as_ref(),
            TOKEN.as_bytes(),
            protector.as_ref(),
            clock.as_ref(),
        )
        .await
        .unwrap();
        let handler = setup_handler(&store, &config, &protector, &clock, None, true);
        let status = handler.get_status().unwrap();
        assert_eq!(status.workspace_name, "GGDesk Station");
        // Queue-handler uses the same store: setup state has no cached workspace.
        let state = handler.get_setup_state().await.unwrap();
        assert!(state.needs_setup);
        assert_eq!(state.workspace.unwrap().name, None);
    }

    #[tokio::test]
    async fn setup_get_games_from_http_client_after_connect_uses_stored_token() {
        // Direct dispatch-level check of get_setup_state over the IPC allowlist
        // with a fake handler covers validation; here ensure the real handler
        // works when driven through the async dispatcher.
        let dir = tempdir().unwrap();
        let store = open_store(dir.path());
        let config = Arc::new(test_config(dir.path()));
        let protector: Arc<dyn SecretProtector> = Arc::new(DevFallbackProtector::new());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
        let api = FakeApi::new();
        let handler = setup_handler(&store, &config, &protector, &clock, Some(api.clone()), true);
        api.push_me(Ok(make_me("available", 0, &[])));
        api.push_workspace(Ok(workspace_response(vec![])));
        let resp = ggclient_ipc::dispatch_request_async(
            &handler,
            Request {
                id: "state".into(),
                method: "get_setup_state".into(),
                params: json!({}),
            },
        )
        .await;
        assert!(resp.ok, "{:?}", resp.error);
        let result = resp.result.unwrap();
        assert_eq!(result["needs_setup"], true);
        assert_eq!(result["workspace"], serde_json::Value::Null);
        assert_eq!(result["games"], json!([]));

        let connected = ggclient_ipc::dispatch_request_async(
            &handler,
            Request {
                id: "connect".into(),
                method: "setup_connect_workspace".into(),
                params: json!({"workspace_slug": "neon-arcade", "device_token": TOKEN}),
            },
        )
        .await;
        assert!(connected.ok, "{:?}", connected.error);
        assert_eq!(
            connected.result.unwrap()["workspace"]["name"],
            "Neon Arcade"
        );

        let games = ggclient_ipc::dispatch_request_async(
            &handler,
            Request {
                id: "games".into(),
                method: "get_setup_games".into(),
                params: json!({}),
            },
        )
        .await;
        assert!(games.ok, "{:?}", games.error);
        assert_eq!(games.result.unwrap()["games"].as_array().unwrap().len(), 6);

        let path = ggclient_ipc::dispatch_request_async(
            &handler,
            Request {
                id: "path".into(),
                method: "setup_set_game_path".into(),
                params: json!({"game_id": "default-valorant", "exe_path": "/opt/valorant/game.exe"}),
            },
        )
        .await;
        assert!(path.ok, "{:?}", path.error);
        let path_result = path.result.unwrap();
        assert_eq!(path_result["saved"], true);
        assert_eq!(path_result["path_source"], "local");
        assert!(!path_result.to_string().contains("/opt/valorant"));

        let complete = ggclient_ipc::dispatch_request_async(
            &handler,
            Request {
                id: "complete".into(),
                method: "setup_complete".into(),
                params: json!({}),
            },
        )
        .await;
        assert!(complete.ok, "{:?}", complete.error);
        assert_eq!(complete.result.unwrap()["completed"], true);

        let list = ggclient_ipc::dispatch_request_async(
            &handler,
            Request {
                id: "list".into(),
                method: "list_games".into(),
                params: json!({}),
            },
        )
        .await;
        assert!(list.ok, "{:?}", list.error);
        let list_result = list.result.unwrap();
        let games = list_result["games"].as_array().unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0]["game_id"], "default-valorant");
        assert!(!list_result.to_string().contains("/opt/valorant"));
    }
}
