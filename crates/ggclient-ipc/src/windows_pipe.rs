//! Windows named-pipe IPC server (DACL + client process verification).
//!
//! THIS MODULE IS WRITTEN FOR WINDOWS AND NOT WINDOWS-TESTED ON THE LINUX DEV HOST.
//!
//! Transport: `\\.\pipe\ggclient-agent`.
//! Security layers:
//! 1. Pipe DACL grants access only to SYSTEM, Administrators and (optionally)
//!    the configured kiosk user SID.
//! 2. `GetNamedPipeClientProcessId` + `QueryFullProcessImageNameW` verify the
//!    connecting process executable equals the configured kiosk binary path.
//! 3. Standard hello/welcome handshake and 64 KiB JSON framing.

use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Pipes::GetNamedPipeClientProcessId;
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::{
    client_handshake_as, client_roundtrip, serve_session, IpcError, IpcHandler, IpcTransportError,
    JournalSink, Response, ShutdownSignal, CLIENT_KIND_ADMIN, CLIENT_KIND_KIOSK,
    DEFAULT_REQUEST_TIMEOUT,
};

pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\ggclient-agent";

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct PipeSecurity {
    sd: *mut c_void,
    attrs: Box<SECURITY_ATTRIBUTES>,
}

impl Drop for PipeSecurity {
    fn drop(&mut self) {
        // SAFETY: `sd` was allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe {
            let _ = LocalFree(self.sd as HLOCAL);
        }
    }
}

/// Builds a `SECURITY_ATTRIBUTES` block whose DACL grants full access to
/// SYSTEM, Builtin Administrators and (optionally) the configured kiosk user.
fn build_security_attributes_from_sddl(sddl: &str) -> Result<PipeSecurity, IpcError> {
    let wide = to_wide(sddl);
    let mut sd: *mut c_void = std::ptr::null_mut();
    // SAFETY: pointers are valid for the duration of the call; SDDL is NUL-terminated.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            1, // SDDL_REVISION_1
            &mut sd,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || sd.is_null() {
        if !sd.is_null() {
            // SAFETY: conversion may have allocated before reporting failure.
            unsafe {
                let _ = LocalFree(sd as HLOCAL);
            }
        }
        return Err(IpcError::unauthorized_client(format!(
            "failed to build pipe DACL: {}",
            std::io::Error::last_os_error()
        )));
    }
    let attrs = Box::new(SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    });
    Ok(PipeSecurity { sd, attrs })
}

/// Kiosk pipe DACL: SYSTEM, Builtin Administrators and the configured kiosk
/// user SID (if provided).
fn build_security_attributes(kiosk_sid: Option<&str>) -> Result<PipeSecurity, IpcError> {
    build_sddl_for_sids(kiosk_sid.and_then(|s| (!s.trim().is_empty()).then_some(s)))
}

/// Admin pipe DACL: SYSTEM and Builtin Administrators only. Never grants the
/// kiosk user access.
fn build_admin_security_attributes() -> Result<PipeSecurity, IpcError> {
    build_sddl_for_sids(None)
}

fn build_sddl_for_sids(extra_sid: Option<&str>) -> Result<PipeSecurity, IpcError> {
    let mut sddl = String::from("D:(A;;GA;;;SY)(A;;GA;;;BA)");
    if let Some(sid) = extra_sid {
        // Reject SDDL injection characters in the configured SID string.
        if !sid
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(IpcError::new(
                "invalid_request",
                "invalid kiosk SID configuration",
            ));
        }
        sddl.push_str(&format!("(A;;GA;;;{sid})"));
    }
    build_security_attributes_from_sddl(&sddl)
}

impl PipeSecurity {
    fn as_mut_ptr(&mut self) -> *mut c_void {
        (&mut *self.attrs as *mut SECURITY_ATTRIBUTES).cast()
    }
}

/// Converts a pipe handle to a file handle for async I/O. Tokio's named pipe
/// types require their own handle, so we use raw synchronous-compatible reads
/// via the server object; see `serve_pipe_connection`.
fn verify_client_process(
    pipe: &NamedPipeServer,
    allowed_exe: Option<&Path>,
) -> Result<(), IpcError> {
    let Some(expected) = allowed_exe else {
        return Ok(());
    };
    let mut pid: u32 = 0;
    // SAFETY: pipe is a valid named-pipe handle while the connection is live.
    let ok = unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle() as HANDLE, &mut pid) };
    if ok == 0 {
        return Err(IpcError::unauthorized_client(
            "failed to identify pipe client process",
        ));
    }
    // SAFETY: OpenProcess with limited query rights; handle is closed below.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return Err(IpcError::unauthorized_client(
            "failed to open pipe client process",
        ));
    }
    let mut buf = [0u16; 1024];
    let mut size = buf.len() as u32;
    // SAFETY: buffer/size are valid; QueryFullProcessImageNameW writes at most `size` UTF-16 units.
    let ok = unsafe {
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut size)
    };
    // SAFETY: handle from OpenProcess is valid.
    if ok == 0 {
        // SAFETY: closes the process handle opened above.
        unsafe {
            let _ = CloseHandle(handle);
        }
        return Err(IpcError::unauthorized_client(
            "failed to read pipe client executable path",
        ));
    }
    // SAFETY: closes the process handle opened above.
    unsafe {
        let _ = CloseHandle(handle);
    }
    if ok == 0 {
        return Err(IpcError::unauthorized_client(
            "failed to read pipe client executable path",
        ));
    }
    let actual = String::from_utf16_lossy(&buf[..size as usize]);
    if !same_executable_path(&actual, expected) {
        return Err(IpcError::unauthorized_client(
            "pipe client executable is not the registered kiosk binary",
        ));
    }
    Ok(())
}

fn same_executable_path(actual: &str, expected: &Path) -> bool {
    let norm = |s: &str| s.replace('/', "\\").to_ascii_lowercase();
    let expected = expected.to_string_lossy();
    norm(actual) == norm(&expected)
}

pub struct WindowsPipeServer {
    pipe_name: String,
    allowed_client_exe: Option<PathBuf>,
    kiosk_sid: Option<String>,
    admin_only: bool,
}

impl WindowsPipeServer {
    pub fn new(
        pipe_name: impl Into<String>,
        allowed_client_exe: Option<PathBuf>,
        kiosk_sid: Option<String>,
    ) -> Self {
        Self {
            pipe_name: pipe_name.into(),
            allowed_client_exe,
            kiosk_sid,
            admin_only: false,
        }
    }

    /// Admin pipe: DACL includes only SYSTEM and BUILTIN\Administrators and
    /// the client executable is verified against the agent executable.
    pub fn new_admin(pipe_name: impl Into<String>, allowed_client_exe: Option<PathBuf>) -> Self {
        Self {
            pipe_name: pipe_name.into(),
            allowed_client_exe,
            kiosk_sid: None,
            admin_only: true,
        }
    }

    pub async fn run(
        self,
        handler: Arc<dyn IpcHandler>,
        journal: Arc<dyn JournalSink>,
        mut shutdown: ShutdownSignal,
    ) -> Result<(), IpcTransportError> {
        let mut first_instance = true;
        loop {
            let server = {
                let mut opts = ServerOptions::new();
                opts.first_pipe_instance(first_instance);
                let mut security = if self.admin_only {
                    build_admin_security_attributes()
                } else {
                    build_security_attributes(self.kiosk_sid.as_deref())
                }
                .map_err(|e| IpcTransportError::Config(format!("{}: {}", e.code, e.message)))?;
                // SAFETY: `security` owns a valid SECURITY_ATTRIBUTES + SD for the
                // duration of this CreateNamedPipe call; the OS copies the descriptor.
                unsafe {
                    opts.create_with_security_attributes_raw(&self.pipe_name, security.as_mut_ptr())
                }
            }
            .map_err(|e| IpcTransportError::Config(format!("failed to create named pipe: {e}")))?;
            first_instance = false;
            tokio::select! {
                _ = shutdown.cancelled() => {
                    return Ok(());
                }
                result = server.connect() => {
                    if let Err(e) = result {
                        if shutdown.is_shutdown() {
                            break;
                        }
                        journal.record("ipc.pipe_accept_error", None, &serde_json::json!({"error": e.to_string()}));
                        continue;
                    }
                    if let Err(err) = verify_client_process(&server, self.allowed_client_exe.as_deref()) {
                        journal.record("ipc.peer_rejected", None, &serde_json::json!({"code": err.code, "reason": err.message}));
                        // Dropping `server` disconnects the rejected client.
                        continue;
                    }
                    let handler = Arc::clone(&handler);
                    let journal = Arc::clone(&journal);
                    tokio::spawn(async move {
                        let (reader, writer) = tokio::io::split(server);
                        if let Err(err) = serve_session(reader, writer, handler, Arc::clone(&journal)).await {
                            journal.record("ipc.connection_error", None, &serde_json::json!({"error": err.to_string()}));
                        }
                    });
                }
            }
        }
        Ok(())
    }
}

pub struct WindowsPipeClient {
    pipe_name: String,
}

impl WindowsPipeClient {
    pub fn new(pipe_name: impl Into<String>) -> Self {
        Self {
            pipe_name: pipe_name.into(),
        }
    }

    pub async fn request(
        &self,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
    ) -> Result<Response, IpcTransportError> {
        self.request_as(method, params, timeout, CLIENT_KIND_KIOSK)
            .await
    }

    pub async fn request_as(
        &self,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
        client_kind: &str,
    ) -> Result<Response, IpcTransportError> {
        let opts = tokio::net::windows::named_pipe::ClientOptions::new();
        let client = opts
            .open(&self.pipe_name)
            .map_err(|e| IpcTransportError::Config(format!("failed to open named pipe: {e}")))?;
        let (mut reader, mut writer) = tokio::io::split(client);
        tokio::time::timeout(timeout, async {
            let _welcome = client_handshake_as(&mut reader, &mut writer, client_kind).await?;
            client_roundtrip(&mut reader, &mut writer, method, params, timeout).await
        })
        .await
        .map_err(|_| IpcTransportError::Timeout)?
    }

    pub async fn admin_request(
        &self,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
    ) -> Result<Response, IpcTransportError> {
        self.request_as(method, params, timeout, CLIENT_KIND_ADMIN)
            .await
    }

    pub async fn ping(&self) -> Result<Response, IpcTransportError> {
        self.request("ping", serde_json::json!({}), DEFAULT_REQUEST_TIMEOUT)
            .await
    }
}
