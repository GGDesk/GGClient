use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;

use serde_json::json;
#[cfg(unix)]
use tokio::io::AsyncWriteExt;
#[cfg(unix)]
use tokio::net::UnixStream;
#[cfg(unix)]
use tokio::time::sleep;

#[cfg(unix)]
use crate::dispatch::MemoryJournal;
use crate::framing::{decode_frame, encode_frame, FrameError};
#[cfg(unix)]
use crate::unix::{verify_peer_uid, UnixIpcClient, UnixSocketServer};
use crate::{
    dispatch_request, dispatch_request_async, CheckForUpdatesResult, EndMaintenanceResult,
    GameHealth, GameSummary, GetLockdownStatusResult, GetStatusResult, IpcError, IpcHandler,
    LaunchGameParams, LaunchGameResult, ListGamesResult, LockdownApplyParams, LockdownApplyResult,
    LockdownRemoveResult, LockdownStatusResult, MethodKind, PingResult, Request,
    SetupCompleteParams, SetupCompleteResult, SetupConnectParams, SetupConnectResult,
    SetupConnectedWorkspace, SetupGamesResult, SetupSetGamePathParams, SetupSetGamePathResult,
    SetupStateResult, SetupWorkspaceInfo, StaffLockResult, StaffUnlockParams, StaffUnlockResult,
    SuperadminUnlockParams, MAX_FRAME_BYTES,
};
#[cfg(unix)]
use crate::{IpcTransportError, Response, ShutdownController};

struct FakeHandler {
    status_calls: AtomicUsize,
    ping_calls: AtomicUsize,
    list_games_calls: AtomicUsize,
    launch_game_calls: AtomicUsize,
    superadmin_calls: AtomicUsize,
    check_for_updates_calls: AtomicUsize,
    fail_status: bool,
}

impl FakeHandler {
    fn new() -> Self {
        Self {
            status_calls: AtomicUsize::new(0),
            ping_calls: AtomicUsize::new(0),
            list_games_calls: AtomicUsize::new(0),
            launch_game_calls: AtomicUsize::new(0),
            superadmin_calls: AtomicUsize::new(0),
            check_for_updates_calls: AtomicUsize::new(0),
            fail_status: false,
        }
    }

    fn failing_status() -> Self {
        Self {
            status_calls: AtomicUsize::new(0),
            ping_calls: AtomicUsize::new(0),
            list_games_calls: AtomicUsize::new(0),
            launch_game_calls: AtomicUsize::new(0),
            superadmin_calls: AtomicUsize::new(0),
            check_for_updates_calls: AtomicUsize::new(0),
            fail_status: true,
        }
    }
}

#[async_trait]
impl IpcHandler for FakeHandler {
    fn agent_version(&self) -> String {
        "0.1.0-test".to_string()
    }

    fn ping(&self) -> PingResult {
        self.ping_calls.fetch_add(1, Ordering::SeqCst);
        PingResult {
            agent_version: self.agent_version(),
            pc_id: Some("11111111-1111-4111-8111-111111111111".into()),
            enrolment: "provisioned".into(),
            api_reachable: true,
        }
    }

    fn get_status(&self) -> Result<GetStatusResult, IpcError> {
        self.status_calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_status {
            return Err(IpcError::agent_not_ready("provisioning missing"));
        }
        Ok(GetStatusResult {
            pc_id: "11111111-1111-4111-8111-111111111111".into(),
            tenant_id: "22222222-2222-4222-8222-222222222222".into(),
            branch_id: "33333333-3333-4333-8333-333333333333".into(),
            pc_name: "Real-PC-1".into(),
            pc_status: Some("available".into()),
            last_heartbeat_server_time: Some("2026-12-20T10:00:00Z".into()),
            next_heartbeat_in_s: 28,
            api_reachable: true,
            games_cached: 2,
            pending_commands: 0,
            workspace_name: "Neon Arcade".into(),
            needs_setup: false,
            setup_completed: true,
        })
    }

    fn list_games(&self) -> Result<ListGamesResult, IpcError> {
        self.list_games_calls.fetch_add(1, Ordering::SeqCst);
        Ok(ListGamesResult {
            games: vec![
                GameSummary {
                    game_id: "44444444-4444-4444-8444-000000000001".into(),
                    installation_id: "66666666-6666-4666-8666-000000000001".into(),
                    name: "Game A".into(),
                    artwork_url: Some("https://cdn.example/art-a.png".into()),
                    description: Some("First game".into()),
                    enabled: true,
                    health: GameHealth::Valid,
                },
                GameSummary {
                    game_id: "44444444-4444-4444-8444-000000000002".into(),
                    installation_id: "66666666-6666-4666-8666-000000000002".into(),
                    name: "Game B".into(),
                    artwork_url: None,
                    description: None,
                    enabled: false,
                    health: GameHealth::InvalidPath,
                },
            ],
        })
    }

    fn launch_game(&self, params: &LaunchGameParams) -> Result<LaunchGameResult, IpcError> {
        self.launch_game_calls.fetch_add(1, Ordering::SeqCst);
        Ok(LaunchGameResult {
            launched: true,
            game_id: params.game_id.clone(),
        })
    }

    async fn superadmin_unlock(
        &self,
        _params: &SuperadminUnlockParams,
    ) -> Result<StaffUnlockResult, IpcError> {
        self.superadmin_calls.fetch_add(1, Ordering::SeqCst);
        Ok(StaffUnlockResult {
            authorization_id: "77777777-7777-4777-8777-777777777777".into(),
            staff_name: "Super admin".into(),
            expires_at: "2026-12-20T10:15:00Z".into(),
            duration_s: 900,
            state: "maintenance_pending".into(),
        })
    }

    async fn get_setup_state(&self) -> Result<SetupStateResult, IpcError> {
        Ok(SetupStateResult {
            needs_setup: false,
            workspace: Some(SetupWorkspaceInfo {
                slug: Some("neon-arcade".into()),
                name: Some("Neon Arcade".into()),
            }),
            games: vec![],
        })
    }

    async fn setup_connect_workspace(
        &self,
        params: &SetupConnectParams,
    ) -> Result<SetupConnectResult, IpcError> {
        Ok(SetupConnectResult {
            connected: true,
            workspace: SetupConnectedWorkspace {
                name: "Neon Arcade".into(),
                slug: params.workspace_slug.clone(),
            },
            station_name: "Station 04".into(),
        })
    }

    async fn get_setup_games(&self) -> Result<SetupGamesResult, IpcError> {
        Ok(SetupGamesResult { games: vec![] })
    }

    async fn setup_set_game_path(
        &self,
        params: &SetupSetGamePathParams,
    ) -> Result<SetupSetGamePathResult, IpcError> {
        Ok(SetupSetGamePathResult {
            game_id: params.game_id.clone(),
            saved: true,
            path_source: "panel".into(),
        })
    }

    async fn setup_complete(
        &self,
        _params: &SetupCompleteParams,
    ) -> Result<SetupCompleteResult, IpcError> {
        Ok(SetupCompleteResult { completed: true })
    }

    async fn check_for_updates(&self) -> Result<CheckForUpdatesResult, IpcError> {
        self.check_for_updates_calls.fetch_add(1, Ordering::SeqCst);
        Ok(CheckForUpdatesResult { triggered: true })
    }
}

#[test]
fn frame_codec_roundtrip_and_64k_cap() {
    let value = json!({"id":"abc","method":"ping","params":{}});
    let frame = encode_frame(&value).unwrap();
    assert_eq!(&frame[..4], &((frame.len() - 4) as u32).to_le_bytes());
    let len = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]) as usize;
    assert_eq!(len, frame.len() - 4);
    let decoded: serde_json::Value = decode_frame(&frame).unwrap();
    assert_eq!(decoded, value);

    // A JSON string near the cap roundtrips; one over the cap is rejected.
    let at_cap = "a".repeat(MAX_FRAME_BYTES - 2); // JSON string adds two quotes
    let ok_frame = encode_frame(&at_cap).unwrap();
    let decoded: String = decode_frame(&ok_frame).unwrap();
    assert_eq!(decoded.len(), MAX_FRAME_BYTES - 2);

    let too_big = "a".repeat(MAX_FRAME_BYTES);
    let err = encode_frame(&too_big).unwrap_err();
    assert!(matches!(err, FrameError::TooLarge(_)), "got {err:?}");

    // Decoding rejects oversized length prefix, zero length and truncation.
    let mut oversized = vec![0u8; 4];
    oversized.copy_from_slice(&(MAX_FRAME_BYTES as u32 + 1).to_le_bytes());
    assert!(matches!(
        decode_frame::<serde_json::Value>(&oversized),
        Err(FrameError::TooLarge(_))
    ));
    assert!(matches!(
        decode_frame::<serde_json::Value>(&[0, 0, 0, 0]),
        Err(FrameError::Empty)
    ));
    assert!(matches!(
        decode_frame::<serde_json::Value>(&[3, 0, 0, 0, b'{']),
        Err(FrameError::Io(_))
    ));
}

#[test]
fn dispatch_only_allows_ping_and_get_status_and_validates_params() {
    let handler = FakeHandler::new();
    let resp = dispatch_request(
        &handler,
        Request {
            id: "1".into(),
            method: "ping".into(),
            params: json!({}),
        },
    );
    assert!(resp.ok);
    assert_eq!(resp.result.unwrap()["enrolment"], "provisioned");

    let resp = dispatch_request(
        &handler,
        Request {
            id: "2".into(),
            method: "get_status".into(),
            params: json!({}),
        },
    );
    assert!(resp.ok);
    assert_eq!(resp.result.unwrap()["games_cached"], 2);

    for method in ["stop_game", "exec", "bogus_method", ""] {
        let resp = dispatch_request(
            &handler,
            Request {
                id: "3".into(),
                method: method.into(),
                params: json!({}),
            },
        );
        assert!(!resp.ok);
        let code = resp.error.as_ref().unwrap().code.clone();
        if method.is_empty() {
            // Dispatch itself reports unsupported for any unknown string.
            assert_eq!(code, "unsupported_method");
        } else {
            assert_eq!(code, "unsupported_method", "method {method}");
        }
    }
    // Unsupported methods never invoke status/ping handlers.
    assert!(handler.status_calls.load(Ordering::SeqCst) <= 1);

    let resp = dispatch_request(
        &handler,
        Request {
            id: "4".into(),
            method: "stop_game".into(),
            params: json!({"game_id":"x"}),
        },
    );
    assert_eq!(resp.error.unwrap().code, "unsupported_method");

    let resp = dispatch_request(
        &handler,
        Request {
            id: "5".into(),
            method: "ping".into(),
            params: json!({"unexpected": true}),
        },
    );
    assert!(!resp.ok);
    assert_eq!(resp.error.unwrap().code, "invalid_request");

    // list_games is dispatched explicitly and serializes exactly the safe fields.
    assert_eq!(MethodKind::parse("list_games"), Ok(MethodKind::ListGames));
    assert_eq!(
        MethodKind::parse("superadmin_unlock"),
        Ok(MethodKind::SuperadminUnlock)
    );
    let resp = dispatch_request(
        &handler,
        Request {
            id: "5b".into(),
            method: "list_games".into(),
            params: json!({}),
        },
    );
    assert!(resp.ok);
    assert_eq!(
        resp.result.unwrap(),
        json!({
            "games": [
                {
                    "game_id": "44444444-4444-4444-8444-000000000001",
                    "installation_id": "66666666-6666-4666-8666-000000000001",
                    "name": "Game A",
                    "artwork_url": "https://cdn.example/art-a.png",
                    "description": "First game",
                    "enabled": true,
                    "health": "valid"
                },
                {
                    "game_id": "44444444-4444-4444-8444-000000000002",
                    "installation_id": "66666666-6666-4666-8666-000000000002",
                    "name": "Game B",
                    "artwork_url": null,
                    "description": null,
                    "enabled": false,
                    "health": "invalid_path"
                }
            ]
        })
    );
    assert_eq!(handler.list_games_calls.load(Ordering::SeqCst), 1);

    // list_games only accepts a literal empty object.
    for bad_params in [
        json!({"unexpected": true}),
        json!(null),
        json!([]),
        json!(""),
    ] {
        let resp = dispatch_request(
            &handler,
            Request {
                id: "5c".into(),
                method: "list_games".into(),
                params: bad_params,
            },
        );
        assert!(!resp.ok);
        assert_eq!(resp.error.unwrap().code, "invalid_request");
    }
    assert_eq!(handler.list_games_calls.load(Ordering::SeqCst), 1);

    // launch_game dispatches validated identifiers and never echoes installation_id.
    assert_eq!(MethodKind::parse("launch_game"), Ok(MethodKind::LaunchGame));
    let resp = dispatch_request(
        &handler,
        Request {
            id: "5d".into(),
            method: "launch_game".into(),
            params: json!({
                "game_id": "44444444-4444-4444-8444-000000000001",
                "installation_id": "66666666-6666-4666-8666-000000000001"
            }),
        },
    );
    assert!(resp.ok);
    assert_eq!(
        resp.result,
        Some(json!({
            "launched": true,
            "game_id": "44444444-4444-4444-8444-000000000001"
        }))
    );
    assert_eq!(handler.launch_game_calls.load(Ordering::SeqCst), 1);

    let bad_launch_params = [
        // Missing installation_id.
        json!({"game_id": "44444444-4444-4444-8444-000000000001"}),
        // Extra path-like key.
        json!({
            "game_id": "44444444-4444-4444-8444-000000000001",
            "installation_id": "66666666-6666-4666-8666-000000000001",
            "exe_path": "C:\\Games\\game.exe"
        }),
        // Wrong types / non-objects.
        json!({
            "game_id": "44444444-4444-4444-8444-000000000001",
            "installation_id": 123
        }),
        json!(null),
        json!([]),
        // Blank, path-like, whitespace, control characters, oversized.
        json!({"game_id": "", "installation_id": "66666666-6666-4666-8666-000000000001"}),
        json!({"game_id": "44444444-4444-4444-8444-000000000001", "installation_id": ""}),
        json!({"game_id": "../x", "installation_id": "66666666-6666-4666-8666-000000000001"}),
        json!({"game_id": "a/b", "installation_id": "66666666-6666-4666-8666-000000000001"}),
        json!({"game_id": "a\\b", "installation_id": "66666666-6666-4666-8666-000000000001"}),
        json!({"game_id": "game id", "installation_id": "66666666-6666-4666-8666-000000000001"}),
        json!({"game_id": "game\nid", "installation_id": "66666666-6666-4666-8666-000000000001"}),
        json!({
            "game_id": "x".repeat(129),
            "installation_id": "66666666-6666-4666-8666-000000000001"
        }),
    ];
    for params in bad_launch_params {
        let resp = dispatch_request(
            &handler,
            Request {
                id: "5e".into(),
                method: "launch_game".into(),
                params,
            },
        );
        assert!(!resp.ok);
        assert_eq!(resp.error.unwrap().code, "invalid_request");
    }
    // Malformed launch params never reach the handler.
    assert_eq!(handler.launch_game_calls.load(Ordering::SeqCst), 1);

    let failing = FakeHandler::failing_status();
    let resp = dispatch_request(
        &failing,
        Request {
            id: "6".into(),
            method: "get_status".into(),
            params: json!({}),
        },
    );
    assert!(!resp.ok);
    assert_eq!(resp.error.unwrap().code, "agent_not_ready");

    // Malformed raw JSON value produces invalid_request without panicking.
    let err = crate::dispatch::handle_request_value(&handler, json!({"id":"7","method":123}))
        .unwrap_err();
    assert_eq!(err.id, "7");
    assert_eq!(err.error.unwrap().code, "invalid_request");
}

#[cfg(unix)]
#[tokio::test]
async fn unix_socket_roundtrip_handshake_methods_and_journal() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("agent.sock");
    let handler = Arc::new(FakeHandler::new());
    let journal = Arc::new(MemoryJournal::default());
    let (controller, signal) = ShutdownController::new();
    let server = UnixSocketServer::new(&socket_path);
    let server_task = tokio::spawn(server.run(
        Arc::clone(&handler) as Arc<dyn IpcHandler>,
        Arc::clone(&journal) as Arc<dyn crate::JournalSink>,
        signal,
    ));
    // Wait for socket to appear.
    for _ in 0..200 {
        if socket_path.exists() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert!(socket_path.exists(), "unix socket was not created");

    let client = UnixIpcClient::new(&socket_path);
    let ping = client.ping().await.expect("ping");
    assert!(ping.ok);
    assert_eq!(ping.result.unwrap()["agent_version"], "0.1.0-test");

    let status = client
        .request("get_status", json!({}), Duration::from_secs(3))
        .await
        .expect("status");
    assert!(status.ok);
    let result = status.result.unwrap();
    assert_eq!(result["pc_id"], "11111111-1111-4111-8111-111111111111");
    assert_eq!(result["games_cached"], 2);
    assert_eq!(result["next_heartbeat_in_s"], 28);

    let unsupported = client
        .request("stop_game", json!({"game_id": "x"}), Duration::from_secs(3))
        .await
        .expect("unsupported response");
    assert!(!unsupported.ok);
    assert_eq!(unsupported.error.unwrap().code, "unsupported_method");
    assert_eq!(handler.status_calls.load(Ordering::SeqCst), 1);
    assert_eq!(handler.ping_calls.load(Ordering::SeqCst), 1);

    let launch = client
        .request(
            "launch_game",
            json!({
                "game_id": "44444444-4444-4444-8444-000000000001",
                "installation_id": "66666666-6666-4666-8666-000000000001"
            }),
            Duration::from_secs(3),
        )
        .await
        .expect("launch response");
    assert!(launch.ok);
    assert_eq!(launch.result.unwrap()["launched"], true);
    assert_eq!(handler.launch_game_calls.load(Ordering::SeqCst), 1);

    // Bad params is an error response, not a disconnect.
    let bad = client
        .request("ping", json!({"nope": 1}), Duration::from_secs(3))
        .await
        .expect("bad params response");
    assert!(!bad.ok);
    assert_eq!(bad.error.unwrap().code, "invalid_request");

    let entries = journal.entries();
    assert!(entries.iter().any(|(t, _, _)| t == "ipc.session_opened"));
    assert!(entries.iter().any(|(t, _, d)| t == "ipc.request"
        && d["ok"] == false
        && d["code"] == "unsupported_method"));

    controller.shutdown();
    server_task
        .await
        .expect("join")
        .expect("server clean shutdown");
    assert!(
        !socket_path.exists(),
        "socket should be removed on shutdown"
    );

    // Peer-UID verification rejects mismatched UIDs.
    assert!(verify_peer_uid(1000, 1000).is_ok());
    let err = verify_peer_uid(1000, 0).unwrap_err();
    assert_eq!(err.code, "unauthorized_client");
}

#[cfg(unix)]
#[tokio::test]
async fn reject_mismatched_peer_uid_without_handshake() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("private.sock");
    let handler = Arc::new(FakeHandler::new());
    let journal = Arc::new(MemoryJournal::default());
    let (controller, signal) = ShutdownController::new();
    // Server expects root (0); test process is not root, so the connection is rejected.
    let server = UnixSocketServer::with_expected_uid(&socket_path, 0);
    let server_task = tokio::spawn(server.run(
        Arc::clone(&handler) as Arc<dyn IpcHandler>,
        Arc::clone(&journal) as Arc<dyn crate::JournalSink>,
        signal,
    ));
    for _ in 0..200 {
        if socket_path.exists() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    let client = UnixIpcClient::new(&socket_path);
    let err = client.ping().await.unwrap_err();
    assert!(
        matches!(
            err,
            IpcTransportError::Timeout | IpcTransportError::Io(_) | IpcTransportError::Frame(_)
        ),
        "got {err:?}"
    );
    assert!(journal
        .entries()
        .iter()
        .any(|(t, _, d)| t == "ipc.peer_rejected" && d["code"] == "unauthorized_client"));
    controller.shutdown();
    server_task.await.expect("join").expect("server shutdown");
}

#[cfg(unix)]
#[tokio::test]
async fn malformed_request_frame_gets_invalid_request_error() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("malformed.sock");
    let handler = Arc::new(FakeHandler::new());
    let journal = Arc::new(MemoryJournal::default());
    let (controller, signal) = ShutdownController::new();
    let server = UnixSocketServer::new(&socket_path);
    let server_task = tokio::spawn(server.run(
        Arc::clone(&handler) as Arc<dyn IpcHandler>,
        Arc::clone(&journal) as Arc<dyn crate::JournalSink>,
        signal,
    ));
    for _ in 0..200 {
        if socket_path.exists() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    let mut stream = UnixStream::connect(&socket_path).await.unwrap();
    // Silence unused-mut warning if the compiler sees only shared writes.
    let hello = json!({"protocol":1,"client_kind":"kiosk"});
    let frame = encode_frame(&hello).unwrap();
    stream.write_all(&frame).await.unwrap();
    let welcome: serde_json::Value = crate::read_frame(&mut stream).await.unwrap();
    assert_eq!(welcome["protocol"], 1);

    // Send invalid JSON frame with valid length prefix.
    let bad = b"not-json";
    let mut out = Vec::new();
    out.extend_from_slice(&(bad.len() as u32).to_le_bytes());
    out.extend_from_slice(bad);
    stream.write_all(&out).await.unwrap();
    let resp: Response =
        tokio::time::timeout(Duration::from_secs(3), crate::read_frame(&mut stream))
            .await
            .unwrap()
            .unwrap();
    assert!(!resp.ok);
    assert_eq!(resp.error.unwrap().code, "invalid_request");

    controller.shutdown();
    let _ = server_task.await;
}

// ---------------------------------------------------------------------------
// Lockdown / maintenance DTO validation and client-kind isolation
// ---------------------------------------------------------------------------

#[test]
fn lockdown_dtos_are_strict_allowlisted_and_redact_credentials() {
    // Unknown fields are rejected on staff unlock and admin apply params.
    let err = serde_json::from_value::<StaffUnlockParams>(json!({
        "email": "a@example.com",
        "password": "pw",
        "unexpected": true
    }))
    .unwrap_err();
    assert!(err.to_string().contains("unexpected"));

    let params: StaffUnlockParams = serde_json::from_value(json!({
        "email": "a@example.com",
        "password": "secret-password"
    }))
    .unwrap();
    assert!(params.reason.is_none());
    params.validate().unwrap();
    let debug = format!("{params:?}");
    assert!(!debug.contains("secret-password"));
    assert!(!debug.contains("a@example.com"));

    // Super admin params allow only the password, redact it in Debug and
    // validate 1..=256 characters with no control characters.
    let err = serde_json::from_value::<SuperadminUnlockParams>(json!({
        "password": "pw",
        "unexpected": true
    }))
    .unwrap_err();
    assert!(err.to_string().contains("unexpected"));
    let super_ok: SuperadminUnlockParams = serde_json::from_value(json!({
        "password": "s3cret-superadmin-password"
    }))
    .unwrap();
    super_ok.validate().unwrap();
    let debug = format!("{super_ok:?}");
    assert!(!debug.contains("s3cret-superadmin-password"));
    assert!(debug.contains("redacted"));
    for password in ["x".repeat(256), "x".to_string()] {
        assert!(SuperadminUnlockParams { password }.validate().is_ok());
    }
    for bad in [
        "".to_string(),
        "x".repeat(257),
        "bad\npassword".into(),
        "bad\0pw".into(),
        "bad\tpw".into(),
    ] {
        assert_eq!(
            SuperadminUnlockParams { password: bad }
                .validate()
                .unwrap_err()
                .code,
            "invalid_request"
        );
    }

    // Length validation boundaries.
    let reason_ok = StaffUnlockParams {
        email: "a@example.com".into(),
        password: "pw".into(),
        reason: Some("r".repeat(200)),
    };
    reason_ok.validate().unwrap();
    let reason_long = StaffUnlockParams {
        email: "a@example.com".into(),
        password: "pw".into(),
        reason: Some("r".repeat(201)),
    };
    assert_eq!(reason_long.validate().unwrap_err().code, "invalid_request");
    let long_password = StaffUnlockParams {
        email: "a@example.com".into(),
        password: "p".repeat(257),
        reason: None,
    };
    assert_eq!(
        long_password.validate().unwrap_err().code,
        "invalid_request"
    );
    let long_email = StaffUnlockParams {
        email: format!("{}@x", "e".repeat(254)),
        password: "pw".into(),
        reason: None,
    };
    assert_eq!(long_email.validate().unwrap_err().code, "invalid_request");

    // Admin apply params reject unknown keys and default duration to 900.
    let err = serde_json::from_value::<LockdownApplyParams>(json!({
        "kiosk_exe": "C:\\GGKiosk\\kiosk.exe",
        "extra": 1
    }))
    .unwrap_err();
    assert!(err.to_string().contains("extra"));
    let applied: LockdownApplyParams = serde_json::from_value(json!({
        "kiosk_exe": "C:\\GGKiosk\\kiosk.exe"
    }))
    .unwrap();
    assert_eq!(applied.maintenance_duration_s, 900);
    applied.validate().unwrap();

    for (path, expected_ok) in [
        ("C:\\GGKiosk\\kiosk.exe", true),
        ("c:/GGKiosk/Kiosk.EXE", true),
        ("C:\\GGKiosk\\kiosk.exe ", false),
        ("C:\\GGKiosk\\kiosk.bat", false),
        ("C:\\GGKiosk\\..\\kiosk.exe", false),
        ("\\\\server\\share\\kiosk.exe", false),
        ("/usr/bin/kiosk.exe", false),
        ("C:\\GGKiosk\\k\"iosk.exe", false),
        ("", false),
    ] {
        let params = LockdownApplyParams {
            kiosk_exe: path.into(),
            maintenance_duration_s: 900,
        };
        assert_eq!(params.validate().is_ok(), expected_ok, "path {path:?}");
    }
    for (duration, expected_ok) in [(299, false), (300, true), (3600, true), (3601, false)] {
        let params = LockdownApplyParams {
            kiosk_exe: "C:\\GGKiosk\\kiosk.exe".into(),
            maintenance_duration_s: duration,
        };
        assert_eq!(
            params.validate().is_ok(),
            expected_ok,
            "duration {duration}"
        );
    }

    // Result DTO shapes serialize with the documented field names.
    let result = StaffUnlockResult {
        authorization_id: "77777777-7777-4777-8777-777777777777".into(),
        staff_name: "Jane".into(),
        expires_at: "2026-12-20T10:15:00Z".into(),
        duration_s: 900,
        state: "maintenance_pending".into(),
    };
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["state"], "maintenance_pending");
    assert_eq!(value["duration_s"], 900);
    assert_eq!(
        serde_json::to_value(StaffLockResult {
            state: "relocking".into()
        })
        .unwrap()["state"],
        "relocking"
    );
    assert_eq!(
        serde_json::to_value(EndMaintenanceResult {
            state: "relocking".into()
        })
        .unwrap()["state"],
        "relocking"
    );
    let kiosk_status = serde_json::to_value(GetLockdownStatusResult {
        lockdown_state: "installed".into(),
        maintenance_state: "idle".into(),
        maintenance_expires_at: None,
        kiosk_user: Some("GGKiosk".into()),
    })
    .unwrap();
    assert_eq!(
        kiosk_status.as_object().unwrap().keys().count(),
        4,
        "kiosk status must not expose admin fields"
    );
}

struct AdminFakeHandler {
    apply_calls: AtomicUsize,
}

impl AdminFakeHandler {
    fn new() -> Self {
        Self {
            apply_calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl IpcHandler for AdminFakeHandler {
    fn client_kind(&self) -> &'static str {
        "admin"
    }

    fn ping(&self) -> PingResult {
        PingResult {
            agent_version: "0.1.0-test".into(),
            pc_id: None,
            enrolment: "admin".into(),
            api_reachable: false,
        }
    }

    async fn lockdown_status(&self) -> Result<LockdownStatusResult, IpcError> {
        Ok(LockdownStatusResult {
            lockdown_state: "inactive".into(),
            reboot_required: false,
            kiosk_user: None,
            kiosk_sid: None,
            kiosk_exe: None,
            maintenance_state: "idle".into(),
            maintenance_expires_at: None,
            maintenance_duration_s: None,
            policy_snapshot_present: false,
            keyboard_filter_snapshot_present: false,
            keyboard_filter_pending: false,
            last_applied_at: None,
            last_error: None,
            platform: "non_windows".into(),
        })
    }

    async fn lockdown_apply(
        &self,
        params: &LockdownApplyParams,
    ) -> Result<LockdownApplyResult, IpcError> {
        self.apply_calls.fetch_add(1, Ordering::SeqCst);
        Ok(LockdownApplyResult {
            state: "installed".into(),
            reboot_required: false,
            kiosk_user: "GGKiosk".into(),
            kiosk_sid: "S-1-5-21-1000".into(),
            kiosk_exe: params.kiosk_exe.clone(),
            maintenance_duration_s: params.maintenance_duration_s,
            actions: vec!["stub".into()],
        })
    }

    async fn lockdown_remove(&self) -> Result<LockdownRemoveResult, IpcError> {
        Ok(LockdownRemoveResult {
            state: "inactive".into(),
            reboot_required: true,
            actions: vec!["stub".into()],
        })
    }

    async fn end_maintenance(&self) -> Result<EndMaintenanceResult, IpcError> {
        Ok(EndMaintenanceResult {
            state: "relocking".into(),
        })
    }
}

#[cfg(unix)]
#[tokio::test]
async fn admin_socket_requires_admin_client_kind_and_enforces_method_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("admin.sock");
    let handler = Arc::new(AdminFakeHandler::new());
    let journal = Arc::new(MemoryJournal::default());
    let (controller, signal) = ShutdownController::new();
    let server = UnixSocketServer::new(&socket_path);
    let server_task = tokio::spawn(server.run(
        Arc::clone(&handler) as Arc<dyn IpcHandler>,
        Arc::clone(&journal) as Arc<dyn crate::JournalSink>,
        signal,
    ));
    for _ in 0..200 {
        if socket_path.exists() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    assert!(socket_path.exists(), "admin unix socket was not created");

    let client = UnixIpcClient::new(&socket_path);
    // Admin client kind is required by the handshake: a default kiosk client
    // is rejected before it can send any request.
    let rejected = client.ping().await;
    assert!(rejected.is_err(), "kiosk client must not open admin socket");
    assert!(journal
        .entries()
        .iter()
        .any(|(t, _, _)| t == "ipc.session_rejected"));
    assert_eq!(handler.apply_calls.load(Ordering::SeqCst), 0);

    // Admin requests dispatch correctly.
    let status = client
        .admin_request("lockdown_status", json!({}), Duration::from_secs(3))
        .await
        .expect("admin status");
    assert!(status.ok);
    assert_eq!(status.result.unwrap()["platform"], "non_windows");

    let applied = client
        .admin_request(
            "lockdown_apply",
            json!({"kiosk_exe": "C:\\GGKiosk\\kiosk.exe", "maintenance_duration_s": 600}),
            Duration::from_secs(3),
        )
        .await
        .expect("admin apply");
    assert!(applied.ok);
    assert_eq!(applied.result.unwrap()["maintenance_duration_s"], 600);
    assert_eq!(handler.apply_calls.load(Ordering::SeqCst), 1);

    let removed = client
        .admin_request("lockdown_remove", json!({}), Duration::from_secs(3))
        .await
        .expect("admin remove");
    assert!(removed.ok);
    let ended = client
        .admin_request("end_maintenance", json!({}), Duration::from_secs(3))
        .await
        .expect("admin end maintenance");
    assert!(ended.ok);
    assert_eq!(ended.result.unwrap()["state"], "relocking");

    // Kiosk methods are rejected on the admin channel.
    for method in [
        "staff_unlock",
        "superadmin_unlock",
        "staff_lock",
        "get_lockdown_status",
        "get_status",
        "list_games",
        "get_setup_state",
        "setup_connect_workspace",
        "get_setup_games",
        "setup_set_game_path",
        "setup_complete",
        "check_for_updates",
    ] {
        let response = client
            .admin_request(method, json!({}), Duration::from_secs(3))
            .await
            .expect("method isolation response");
        assert!(!response.ok, "{method} must be rejected on admin channel");
        assert_eq!(response.error.unwrap().code, "unsupported_method");
    }
    // Shared ping is allowed on the admin channel.
    let ping = client
        .admin_request("ping", json!({}), Duration::from_secs(3))
        .await
        .expect("admin ping");
    assert!(ping.ok);
    assert_eq!(ping.result.unwrap()["enrolment"], "admin");

    controller.shutdown();
    server_task.await.expect("join").expect("server cleanup");
}

#[cfg(unix)]
#[tokio::test]
async fn kiosk_socket_rejects_admin_client_kind_and_admin_methods() {
    let dir = tempfile::tempdir().unwrap();
    let socket_path = dir.path().join("kiosk.sock");
    let handler = Arc::new(FakeHandler::new());
    let journal = Arc::new(MemoryJournal::default());
    let (controller, signal) = ShutdownController::new();
    let server = UnixSocketServer::new(&socket_path);
    let server_task = tokio::spawn(server.run(
        Arc::clone(&handler) as Arc<dyn IpcHandler>,
        Arc::clone(&journal) as Arc<dyn crate::JournalSink>,
        signal,
    ));
    for _ in 0..200 {
        if socket_path.exists() {
            break;
        }
        sleep(Duration::from_millis(10)).await;
    }
    let client = UnixIpcClient::new(&socket_path);
    let rejected = client
        .admin_request("lockdown_status", json!({}), Duration::from_secs(3))
        .await;
    assert!(rejected.is_err(), "admin client must not open kiosk socket");

    // Even after a valid kiosk handshake, admin methods are refused by dispatch.
    let resp = client
        .request("lockdown_status", json!({}), Duration::from_secs(3))
        .await
        .expect("response");
    assert!(!resp.ok);
    assert_eq!(resp.error.unwrap().code, "unsupported_method");

    // Async dispatch of kiosk-only methods still reaches the kiosk handler
    // default (unsupported_method for admin-only, invalid params first).
    let resp = dispatch_request_async(
        handler.as_ref(),
        Request {
            id: "a".into(),
            method: "lockdown_apply".into(),
            params: json!({"kiosk_exe": "C:\\GGKiosk\\kiosk.exe"}),
        },
    )
    .await;
    assert_eq!(resp.error.unwrap().code, "unsupported_method");
    let resp = dispatch_request_async(
        handler.as_ref(),
        Request {
            id: "b".into(),
            method: "staff_unlock".into(),
            params: json!({"email": "a@example.com", "password": "pw"}),
        },
    )
    .await;
    assert_eq!(resp.error.unwrap().code, "unsupported_method");

    controller.shutdown();
    server_task.await.expect("join").expect("server cleanup");
}

#[tokio::test]
async fn setup_methods_are_kiosk_only_and_validate_params_before_dispatch() {
    let handler = FakeHandler::new();
    let call = |method: &str, params: serde_json::Value| {
        let handler = &handler;
        let method = method.to_string();
        async move {
            dispatch_request_async(
                handler,
                Request {
                    id: "setup".into(),
                    method,
                    params,
                },
            )
            .await
        }
    };

    // Every setup method parses and is restricted to the kiosk channel.
    for method in [
        "get_setup_state",
        "setup_connect_workspace",
        "get_setup_games",
        "setup_set_game_path",
        "setup_complete",
    ] {
        let kind = MethodKind::parse(method).expect("known method");
        assert_eq!(kind.required_client_kind(), Some(crate::CLIENT_KIND_KIOSK));
        assert_ne!(kind.required_client_kind(), Some(crate::CLIENT_KIND_ADMIN));
    }

    let state = call("get_setup_state", json!({})).await;
    assert!(state.ok, "{:?}", state.error);
    assert_eq!(state.result.unwrap()["workspace"]["name"], "Neon Arcade");
    let bad = call("get_setup_state", json!({"extra": true})).await;
    assert_eq!(bad.error.unwrap().code, "invalid_request");

    let games = call("get_setup_games", json!({})).await;
    assert!(games.ok);
    assert_eq!(games.result.unwrap(), json!({"games": []}));

    let connected = call(
        "setup_connect_workspace",
        json!({"workspace_slug": "neon-arcade", "device_token": "ggdev_secret_token"}),
    )
    .await;
    assert!(connected.ok, "{:?}", connected.error);
    assert_eq!(connected.result.unwrap()["connected"], true);

    let paired = call(
        "setup_connect_workspace",
        json!({"workspace_slug": "neon-arcade", "pairing_code": "012345"}),
    )
    .await;
    assert!(paired.ok, "{:?}", paired.error);
    assert_eq!(paired.result.unwrap()["connected"], true);

    // Invalid slug/token values are rejected without echoing the token.
    for (slug, token) in [
        ("", "ggdev_secret"),
        ("neon arcade", "ggdev_secret"),
        ("neon/arcade", "ggdev_secret"),
        ("neon-arcade", ""),
        ("neon-arcade", "bad\ntoken"),
    ] {
        let resp = call(
            "setup_connect_workspace",
            json!({"workspace_slug": slug, "device_token": token}),
        )
        .await;
        assert!(!resp.ok);
        let err = resp.error.unwrap();
        assert_eq!(err.code, "invalid_request");
        assert!(!err.message.contains("ggdev_secret"));
    }

    // Pairing codes must be exactly six ASCII digits and never echoed.
    for bad in [
        "",
        "12345",
        "1234567",
        "12345a",
        " 123456",
        "123456 ",
        "１２３４５６",
        "12345\n",
    ] {
        let resp = call(
            "setup_connect_workspace",
            json!({"workspace_slug": "neon-arcade", "pairing_code": bad}),
        )
        .await;
        assert!(!resp.ok, "pairing code {bad:?} unexpectedly accepted");
        let err = resp.error.unwrap();
        assert_eq!(err.code, "invalid_request");
        if !bad.trim().is_empty() {
            assert!(!err.message.contains(bad));
        }
    }

    // Exactly one credential form is required; ambiguous/missing/unknown
    // fields are rejected without echoing either secret.
    for bad in [
        json!({"workspace_slug": "neon-arcade"}),
        json!({"workspace_slug": "neon-arcade", "device_token": null, "pairing_code": null}),
        json!({"workspace_slug": "neon-arcade", "device_token": "ggdev_secret", "pairing_code": "123456"}),
        json!({"workspace_slug": "neon-arcade", "pairing_code": 123456}),
        json!({"workspace_slug": "neon-arcade", "pairing_code": "123456", "extra": true}),
    ] {
        let resp = call("setup_connect_workspace", bad.clone()).await;
        assert!(!resp.ok, "bad params {bad:?} unexpectedly accepted");
        let err = resp.error.unwrap();
        assert_eq!(err.code, "invalid_request");
        assert!(!err.message.contains("ggdev_secret"));
        assert!(!err.message.contains("123456"));
    }
    // Params Debug never prints either secret.
    let params = SetupConnectParams {
        workspace_slug: "neon-arcade".into(),
        device_token: Some("ggdev_top_secret".into()),
        pairing_code: None,
    };
    let debug = format!("{params:?}");
    assert!(!debug.contains("ggdev_top_secret"));
    assert!(debug.contains("redacted"));
    let pair_params = SetupConnectParams {
        workspace_slug: "neon-arcade".into(),
        device_token: None,
        pairing_code: Some("654321".into()),
    };
    let debug = format!("{pair_params:?}");
    assert!(!debug.contains("654321"));
    assert!(debug.contains("redacted"));

    // Path validation: valid absolute forms accepted, bad forms rejected
    // before the handler runs and without echoing the supplied path.
    for exe in [
        "C:\\Games\\Valorant\\valorant.exe",
        "/opt/games/valorant",
        "\\\\server\\share\\games\\game.exe",
    ] {
        let resp = call(
            "setup_set_game_path",
            json!({"game_id": "default-valorant", "exe_path": exe}),
        )
        .await;
        assert!(resp.ok, "path {exe} should validate: {:?}", resp.error);
        assert_eq!(resp.result.unwrap()["saved"], true);
    }
    let bad_paths = [
        "",
        "relative\\game.exe",
        "C:relative.exe",
        "C:\\",
        "/",
        "C:\\Games\\..\\game.exe",
        "C:\\Games\\game.exe\\",
        "C:\\Games\\bad\u{0007}.exe",
    ];
    for bad in bad_paths {
        let resp = call(
            "setup_set_game_path",
            json!({"game_id": "default-valorant", "exe_path": bad}),
        )
        .await;
        assert!(!resp.ok, "path {bad:?} must be rejected");
        let err = resp.error.unwrap();
        assert_eq!(err.code, "invalid_request", "path {bad:?}");
        if !bad.is_empty() {
            assert!(
                !err.message.contains(bad),
                "error echoed path: {}",
                err.message
            );
        }
    }
    let long = format!("/{}", "a".repeat(600));
    let resp = call(
        "setup_set_game_path",
        json!({"game_id": "default-valorant", "exe_path": long}),
    )
    .await;
    assert_eq!(resp.error.unwrap().code, "invalid_request");
    // Working dir and launch args validation; params Debug redacts paths.
    let resp = call(
        "setup_set_game_path",
        json!({"game_id": "default-valorant", "exe_path": "/opt/g.exe", "working_dir": "relative"}),
    )
    .await;
    assert_eq!(resp.error.unwrap().code, "invalid_request");
    let resp = call(
        "setup_set_game_path",
        json!({"game_id": "default-valorant", "exe_path": "/opt/g.exe", "launch_args": "-a\nb"}),
    )
    .await;
    assert_eq!(resp.error.unwrap().code, "invalid_request");
    let resp = call(
        "setup_set_game_path",
        json!({"game_id": "../escape", "exe_path": "/opt/g.exe"}),
    )
    .await;
    assert_eq!(resp.error.unwrap().code, "invalid_request");
    let debug = format!(
        "{:?}",
        SetupSetGamePathParams {
            game_id: "default-valorant".into(),
            exe_path: "C:\\Secret\\game.exe".into(),
            working_dir: Some("C:\\Secret".into()),
            launch_args: Some("--secret".into()),
        }
    );
    assert!(!debug.contains("Secret"));
    assert!(!debug.contains("game.exe"));

    // setup_complete accepts empty/null params and validates optional IDs.
    for params in [
        json!({}),
        json!(null),
        json!({"game_ids": ["default-valorant"]}),
    ] {
        let resp = call("setup_complete", params).await;
        assert!(resp.ok, "{:?}", resp.error);
        assert_eq!(resp.result.unwrap()["completed"], true);
    }
    for bad in [
        json!({"unexpected": true}),
        json!({"game_ids": ["bad id"]}),
        json!({"game_ids": "../escape"}),
        json!([]),
    ] {
        let resp = call("setup_complete", bad.clone()).await;
        assert!(!resp.ok, "bad params {bad:?} unexpectedly accepted");
        assert_eq!(resp.error.unwrap().code, "invalid_request");
    }

    // Admin-kind handler rejects every kiosk setup method.
    let admin = AdminFakeHandler::new();
    for (method, params) in [
        ("get_setup_state", json!({})),
        (
            "setup_connect_workspace",
            json!({"workspace_slug": "neon", "device_token": "tok"}),
        ),
        ("get_setup_games", json!({})),
        (
            "setup_set_game_path",
            json!({"game_id": "default-valorant", "exe_path": "/opt/g.exe"}),
        ),
        ("setup_complete", json!({})),
        ("check_for_updates", json!({})),
    ] {
        let resp = dispatch_request_async(
            &admin,
            Request {
                id: "admin".into(),
                method: method.into(),
                params,
            },
        )
        .await;
        assert!(!resp.ok, "{method}");
        assert_eq!(resp.error.unwrap().code, "unsupported_method", "{method}");
    }
}

#[tokio::test]
async fn superadmin_unlock_is_kiosk_only_and_validates_params_before_dispatch() {
    let handler = FakeHandler::new();
    let call = |method: &str, params: serde_json::Value| {
        let handler = &handler;
        let method = method.to_string();
        async move {
            dispatch_request_async(
                handler,
                Request {
                    id: "superadmin".into(),
                    method,
                    params,
                },
            )
            .await
        }
    };

    let kind = MethodKind::parse("superadmin_unlock").expect("known method");
    assert_eq!(kind.required_client_kind(), Some(crate::CLIENT_KIND_KIOSK));
    assert_ne!(kind.required_client_kind(), Some(crate::CLIENT_KIND_ADMIN));

    let secret = "super-admin-secret-password";
    let ok = call("superadmin_unlock", json!({ "password": secret })).await;
    assert!(ok.ok, "{:?}", ok.error);
    assert_eq!(handler.superadmin_calls.load(Ordering::SeqCst), 1);
    let result = ok.result.unwrap();
    assert_eq!(result["staff_name"], "Super admin");
    assert_eq!(result["state"], "maintenance_pending");
    assert_eq!(result["duration_s"], 900);
    let rendered = result.to_string();
    assert!(!rendered.contains(secret));

    // Invalid params are rejected before the handler runs, and errors never
    // echo the submitted password.
    for bad in [
        json!({}),
        json!({ "password": "" }),
        json!({ "password": "x".repeat(257) }),
        json!({ "password": "line\nbreak" }),
        json!({ "password": secret, "extra": true }),
        json!([secret]),
        json!(secret),
    ] {
        let before = handler.superadmin_calls.load(Ordering::SeqCst);
        let resp = call("superadmin_unlock", bad.clone()).await;
        assert!(!resp.ok, "bad params {bad:?} unexpectedly accepted");
        let error = resp.error.unwrap();
        assert_eq!(error.code, "invalid_request", "{bad:?}");
        if let Some(text) = bad.as_str() {
            assert!(!error.message.contains(text));
        }
        if let Some(password) = bad.get("password").and_then(|value| value.as_str()) {
            if !password.is_empty() {
                assert!(!error.message.contains(password), "{}", error.message);
            }
        }
        assert_eq!(
            handler.superadmin_calls.load(Ordering::SeqCst),
            before,
            "handler must not run for invalid params"
        );
    }

    // The sync dispatcher refuses this async method instead of running it.
    let sync_resp = dispatch_request(
        &handler,
        Request {
            id: "sync".into(),
            method: "superadmin_unlock".into(),
            params: json!({ "password": secret }),
        },
    );
    assert!(!sync_resp.ok);
    assert_eq!(sync_resp.error.unwrap().code, "invalid_request");
    assert_eq!(handler.superadmin_calls.load(Ordering::SeqCst), 1);

    // Admin-kind handlers cannot call it even with valid params.
    let admin = AdminFakeHandler::new();
    let resp = dispatch_request_async(
        &admin,
        Request {
            id: "admin".into(),
            method: "superadmin_unlock".into(),
            params: json!({ "password": secret }),
        },
    )
    .await;
    assert!(!resp.ok);
    assert_eq!(resp.error.unwrap().code, "unsupported_method");
}

#[tokio::test]
async fn check_for_updates_is_kiosk_only_and_requires_literal_empty_params() {
    let handler = FakeHandler::new();
    let call = |params: serde_json::Value| async {
        dispatch_request_async(
            &handler,
            Request {
                id: "update".into(),
                method: "check_for_updates".into(),
                params,
            },
        )
        .await
    };

    let kind = MethodKind::parse("check_for_updates").expect("known method");
    assert_eq!(kind.required_client_kind(), Some(crate::CLIENT_KIND_KIOSK));
    assert_ne!(kind.required_client_kind(), Some(crate::CLIENT_KIND_ADMIN));

    let ok = call(json!({})).await;
    assert!(ok.ok, "{:?}", ok.error);
    assert_eq!(ok.result, Some(json!({ "triggered": true })));
    assert_eq!(handler.check_for_updates_calls.load(Ordering::SeqCst), 1);

    for bad in [json!(null), json!([]), json!(""), json!({ "extra": true })] {
        let resp = call(bad.clone()).await;
        assert!(!resp.ok, "bad params {bad:?} unexpectedly accepted");
        assert_eq!(resp.error.unwrap().code, "invalid_request", "{bad:?}");
    }
    assert_eq!(
        handler.check_for_updates_calls.load(Ordering::SeqCst),
        1,
        "handler must not run for invalid params"
    );

    // The sync dispatcher refuses this async method instead of running it.
    let sync_resp = dispatch_request(
        &handler,
        Request {
            id: "sync".into(),
            method: "check_for_updates".into(),
            params: json!({}),
        },
    );
    assert!(!sync_resp.ok);
    assert_eq!(sync_resp.error.unwrap().code, "invalid_request");
    assert_eq!(handler.check_for_updates_calls.load(Ordering::SeqCst), 1);

    // Admin-kind handlers cannot call it even with valid params.
    let admin = AdminFakeHandler::new();
    let resp = dispatch_request_async(
        &admin,
        Request {
            id: "admin".into(),
            method: "check_for_updates".into(),
            params: json!({}),
        },
    )
    .await;
    assert!(!resp.ok);
    assert_eq!(resp.error.unwrap().code, "unsupported_method");
}
