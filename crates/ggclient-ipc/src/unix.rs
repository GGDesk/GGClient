//! Unix-socket IPC server/client for Linux development and tests.
//!
//! Production uses the Windows named pipe implementation. The Unix server
//! verifies the connected peer's effective UID against the agent's UID before
//! accepting a hello handshake.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use tokio::net::{UnixListener, UnixStream};

use crate::{
    client_handshake_as, client_roundtrip, serve_session, IpcError, IpcHandler, IpcTransportError,
    JournalSink, Response, ShutdownSignal, CLIENT_KIND_ADMIN, CLIENT_KIND_KIOSK,
    DEFAULT_REQUEST_TIMEOUT,
};

pub fn verify_peer_uid(expected_uid: u32, actual_uid: u32) -> Result<(), IpcError> {
    if expected_uid == actual_uid {
        Ok(())
    } else {
        Err(IpcError::unauthorized_client("peer uid mismatch"))
    }
}

pub fn current_euid() -> u32 {
    // SAFETY: geteuid has no preconditions and no memory arguments.
    unsafe { libc::geteuid() }
}

pub struct UnixSocketServer {
    path: PathBuf,
    expected_uid: u32,
}

impl UnixSocketServer {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            expected_uid: current_euid(),
        }
    }

    pub fn with_expected_uid(path: impl Into<PathBuf>, expected_uid: u32) -> Self {
        Self {
            path: path.into(),
            expected_uid,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub async fn run(
        self,
        handler: Arc<dyn IpcHandler>,
        journal: Arc<dyn JournalSink>,
        mut shutdown: ShutdownSignal,
    ) -> Result<(), IpcTransportError> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        if self.path.exists() {
            let _ = std::fs::remove_file(&self.path);
        }
        let listener = UnixListener::bind(&self.path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600))?;
        }

        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                accepted = listener.accept() => {
                    let (stream, _addr) = match accepted {
                        Ok(v) => v,
                        Err(e) => {
                            if shutdown.is_shutdown() {
                                break;
                            }
                            return Err(IpcTransportError::Io(e));
                        }
                    };
                    let peer_uid = match stream.peer_cred() {
                        Ok(cred) => cred.uid(),
                        Err(e) => {
                            journal.record(
                                "ipc.peer_rejected",
                                None,
                                &serde_json::json!({"reason": format!("peer credential error: {e}")}),
                            );
                            continue;
                        }
                    };
                    if let Err(err) = verify_peer_uid(self.expected_uid, peer_uid) {
                        journal.record(
                            "ipc.peer_rejected",
                            None,
                            &serde_json::json!({"code": err.code, "reason": err.message}),
                        );
                        drop(stream);
                        continue;
                    }
                    let handler = Arc::clone(&handler);
                    let journal = Arc::clone(&journal);
                    tokio::spawn(async move {
                        let (reader, writer) = stream.into_split();
                        if let Err(err) = serve_session(reader, writer, handler, Arc::clone(&journal)).await {
                            journal.record(
                                "ipc.connection_error",
                                None,
                                &serde_json::json!({"error": err.to_string()}),
                            );
                        }
                    });
                }
            }
        }
        let _ = std::fs::remove_file(&self.path);
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct UnixIpcClient {
    path: PathBuf,
}

impl UnixIpcClient {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Connects as the kiosk client, performs the handshake, sends one request
    /// and reads one response.
    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: std::time::Duration,
    ) -> Result<Response, IpcTransportError> {
        self.request_as(method, params, timeout, CLIENT_KIND_KIOSK)
            .await
    }

    /// Connects with an explicit `client_kind` (`kiosk` or `admin`).
    pub async fn request_as(
        &self,
        method: &str,
        params: Value,
        timeout: std::time::Duration,
        client_kind: &str,
    ) -> Result<Response, IpcTransportError> {
        let stream = tokio::time::timeout(timeout, UnixStream::connect(&self.path))
            .await
            .map_err(|_| IpcTransportError::Timeout)??;
        let (mut reader, mut writer) = stream.into_split();
        let result = tokio::time::timeout(timeout, async {
            let _welcome = client_handshake_as(&mut reader, &mut writer, client_kind).await?;
            client_roundtrip(&mut reader, &mut writer, method, params, timeout).await
        })
        .await
        .map_err(|_| IpcTransportError::Timeout)??;
        Ok(result)
    }

    pub async fn admin_request(
        &self,
        method: &str,
        params: Value,
        timeout: std::time::Duration,
    ) -> Result<Response, IpcTransportError> {
        self.request_as(method, params, timeout, CLIENT_KIND_ADMIN)
            .await
    }

    pub async fn ping(&self) -> Result<Response, IpcTransportError> {
        self.request("ping", serde_json::json!({}), DEFAULT_REQUEST_TIMEOUT)
            .await
    }
}
