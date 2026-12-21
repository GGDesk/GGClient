//! Windows service restart plumbing for installed updates.
//!
//! On Windows the agent service process performs the swap, then hands the
//! restart to a detached helper process (`ggclient-agent.exe __restart-helper`)
//! because SCM cannot report `STOPPED` while the service task is itself
//! awaiting `sc query`. The helper runs `sc.exe stop GGClientAgent`, polls
//! `sc query` until the service reports STOPPED with a bounded timeout, then
//! runs `sc.exe start`. If `sc start` fails while stopped, it restores the
//! previous executable (new binary back to the staged path, old binary back
//! into place), retries `sc start`, and appends structured JSON logs to
//! `<state_dir>/logs/update-restart.jsonl`. On non-Windows hosts the restart is
//! a logged Windows-only no-op. WRITTEN FOR WINDOWS; NOT VERIFIED ON A NATIVE
//! WINDOWS HOST HERE.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use ggclient_updater::ServiceRestarter;
#[cfg(windows)]
use ggclient_updater::SwapReceipt;

use crate::PlatformError;

pub const RESTART_STOP_TIMEOUT: Duration = Duration::from_secs(30);
pub const RESTART_POLL_INTERVAL: Duration = Duration::from_millis(500);
pub const SC_STATE_STOPPED: u32 = 1;
pub const SC_STATE_RUNNING: u32 = 4;

/// Parses the numeric service state from `sc.exe query` output, e.g.
/// `STATE              : 4  RUNNING`.
pub fn parse_sc_query_state(output: &str) -> Option<u32> {
    for line in output.lines() {
        let trimmed = line.trim();
        if !trimmed.to_ascii_uppercase().starts_with("STATE") {
            continue;
        }
        let (_, rest) = trimmed.split_once(':')?;
        let code = rest.split_whitespace().next()?;
        if let Ok(value) = code.parse::<u32>() {
            return Some(value);
        }
    }
    None
}

#[derive(Debug, Default, Clone)]
pub struct PlatformServiceRestarter {
    log_path: Option<PathBuf>,
}

impl PlatformServiceRestarter {
    pub fn new() -> Self {
        Self { log_path: None }
    }

    pub fn with_log_path(log_path: PathBuf) -> Self {
        Self {
            log_path: Some(log_path),
        }
    }

    pub fn log_path(&self) -> Option<&std::path::Path> {
        self.log_path.as_deref()
    }
}

#[async_trait]
impl ServiceRestarter for PlatformServiceRestarter {
    async fn restart(&self) -> Result<(), String> {
        restart_agent_service().await.map_err(|err| err.to_string())
    }

    async fn handoff(&self, receipt: &ggclient_updater::SwapReceipt) -> Option<Result<(), String>> {
        #[cfg(windows)]
        {
            Some(self.spawn_detached_helper(receipt))
        }
        #[cfg(not(windows))]
        {
            let _ = receipt;
            None
        }
    }
}

#[cfg(windows)]
impl PlatformServiceRestarter {
    fn spawn_detached_helper(&self, receipt: &SwapReceipt) -> Result<(), String> {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        use crate::service::SERVICE_NAME;

        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let helper_exe = &receipt.current_exe;
        let log_path = self.log_path.clone().unwrap_or_else(|| {
            receipt
                .staged_exe
                .parent()
                .map(|dir| dir.join("restart-helper.jsonl"))
                .unwrap_or_else(|| std::env::temp_dir().join("ggclient-restart-helper.jsonl"))
        });
        if let Some(parent) = log_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let child = Command::new(helper_exe)
            .arg("__restart-helper")
            .arg(&receipt.current_exe)
            .arg(&receipt.old_exe)
            .arg(&receipt.staged_exe)
            .arg(&log_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
            .spawn()
            .map_err(|err| {
                format!(
                    "cannot spawn detached restart helper {}: {err}",
                    helper_exe.display()
                )
            })?;
        tracing::info!(
            event = "update.restart_helper_spawned",
            service = SERVICE_NAME,
            helper_pid = child.id(),
            helper_exe = %helper_exe.display(),
            log_path = %log_path.display(),
            "detached restart helper started; it will stop, poll, start and roll back on failure"
        );
        Ok(())
    }
}

/// Synchronous entry point for the hidden `__restart-helper` subcommand.
/// Windows: performs detached service stop/poll/start and rollback.
/// Non-Windows: explicit Windows-only error.
#[cfg(windows)]
pub fn run_restart_helper(args: &[OsString]) -> Result<(), String> {
    use crate::service::SERVICE_NAME;

    if args.len() != 4 {
        return Err("restart helper expects current_exe, old_exe, staged_exe and log_path".into());
    }
    let current_exe = PathBuf::from(&args[0]);
    let old_exe = PathBuf::from(&args[1]);
    let staged_exe = PathBuf::from(&args[2]);
    let log_path = PathBuf::from(&args[3]);

    helper_log(
        &log_path,
        "info",
        "update.restart_helper_started",
        serde_json::json!({
            "service": SERVICE_NAME,
            "current_exe": current_exe.display().to_string(),
            "old_exe": old_exe.display().to_string(),
            "staged_exe": staged_exe.display().to_string(),
        }),
    );

    let stop_args = ["stop", SERVICE_NAME];
    let stop_output = match run_sc_sync(&stop_args) {
        Ok(output) => output,
        Err(err) => {
            helper_log(
                &log_path,
                "error",
                "update.restart_helper_stop_failed",
                serde_json::json!({"service": SERVICE_NAME, "error": err}),
            );
            return Err(err);
        }
    };
    if !stop_output.status.success() {
        let state = query_state_sync();
        if state != Ok(SC_STATE_STOPPED) {
            let stderr = String::from_utf8_lossy(&stop_output.stderr)
                .trim()
                .to_string();
            let stdout = String::from_utf8_lossy(&stop_output.stdout)
                .trim()
                .to_string();
            let message = format!(
                "sc.exe stop exited with {} (stderr: {stderr}; stdout: {stdout}; state: {state:?})",
                stop_output.status
            );
            helper_log(
                &log_path,
                "error",
                "update.restart_helper_stop_failed",
                serde_json::json!({
                    "service": SERVICE_NAME,
                    "error": message,
                    "state": state.ok(),
                }),
            );
            return Err(message);
        }
    }

    let deadline = std::time::Instant::now() + RESTART_STOP_TIMEOUT;
    let mut last_state: Option<u32> = None;
    let mut last_error: Option<String> = None;
    loop {
        match query_state_sync() {
            Ok(state) => {
                last_state = Some(state);
                last_error.take();
                if state == SC_STATE_STOPPED {
                    break;
                }
            }
            Err(err) => {
                last_error = Some(err);
            }
        }
        if std::time::Instant::now() >= deadline {
            let message = format!(
                "service {SERVICE_NAME} did not reach STOPPED within {} seconds (last state {last_state:?})",
                RESTART_STOP_TIMEOUT.as_secs()
            );
            helper_log(
                &log_path,
                "error",
                "update.restart_helper_stop_timeout",
                serde_json::json!({
                    "service": SERVICE_NAME,
                    "error": message,
                    "last_state": last_state,
                    "last_query_error": last_error,
                }),
            );
            return Err(message);
        }
        std::thread::sleep(RESTART_POLL_INTERVAL);
    }
    helper_log(
        &log_path,
        "info",
        "update.restart_helper_service_stopped",
        serde_json::json!({"service": SERVICE_NAME}),
    );

    let start_error = match start_service_sync() {
        Ok(()) => {
            helper_log(
                &log_path,
                "info",
                "update.restart_completed",
                serde_json::json!({"service": SERVICE_NAME}),
            );
            return Ok(());
        }
        Err(err) => err,
    };
    helper_log(
        &log_path,
        "error",
        "update.restart_helper_start_failed",
        serde_json::json!({
            "service": SERVICE_NAME,
            "error": start_error,
            "action": "rolling_back_to_previous_executable",
        }),
    );

    let receipt = SwapReceipt {
        current_exe: current_exe.clone(),
        old_exe: old_exe.clone(),
        staged_exe: staged_exe.clone(),
    };
    match ggclient_updater::rollback_swap(&receipt) {
        Ok(()) => {
            helper_log(
                &log_path,
                "error",
                "update.rolled_back",
                serde_json::json!({
                    "error": start_error,
                    "message": "update rolled back to previous executable after restart failure; retrying service start; operator attention required",
                }),
            );
            match start_service_sync() {
                Ok(()) => {
                    helper_log(
                        &log_path,
                        "error",
                        "update.rollback_restart_completed",
                        serde_json::json!({
                            "error": start_error,
                            "message": "previous version restarted after rollback; operator attention required",
                        }),
                    );
                    Err(format!(
                        "agent restart failed: {start_error}; rolled back to previous version and restarted it"
                    ))
                }
                Err(second_error) => {
                    let message = format!(
                        "agent restart failed: {start_error}; rolled back but restarting previous version also failed: {second_error}"
                    );
                    helper_log(
                        &log_path,
                        "error",
                        "update.rollback_restart_failed",
                        serde_json::json!({
                            "restart_error": start_error,
                            "rollback_restart_error": second_error,
                            "message": "update rolled back but restarting previous version also failed; operator intervention required",
                        }),
                    );
                    Err(message)
                }
            }
        }
        Err(rollback_error) => {
            let message =
                format!("agent restart failed: {start_error}; rollback failed: {rollback_error}");
            helper_log(
                &log_path,
                "error",
                "update.rollback_failed",
                serde_json::json!({
                    "error": start_error,
                    "rollback_error": rollback_error.to_string(),
                    "message": "agent restart failed and executable rollback also failed; manual intervention required",
                }),
            );
            Err(message)
        }
    }
}

#[cfg(not(windows))]
pub fn run_restart_helper(_args: &[OsString]) -> Result<(), String> {
    tracing::info!(
        event = "update.restart_windows_only",
        "restart helper is Windows-only; nothing to do on this platform"
    );
    Err("restart helper is Windows-only".into())
}

#[cfg(windows)]
fn helper_log(log_path: &std::path::Path, level: &str, event: &str, fields: serde_json::Value) {
    use std::io::Write;

    let now_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let mut record = serde_json::Map::new();
    record.insert("ts_unix_ms".into(), serde_json::json!(now_unix_ms));
    record.insert("level".into(), serde_json::json!(level));
    record.insert("event".into(), serde_json::json!(event));
    if let serde_json::Value::Object(fields) = fields {
        for (key, value) in fields {
            record.insert(key, value);
        }
    }
    let line = serde_json::Value::Object(record).to_string();
    if let Some(parent) = log_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
    {
        Ok(mut file) => {
            let _ = writeln!(file, "{line}");
        }
        Err(err) => {
            eprintln!(
                "ggclient restart helper: cannot write {}: {err}: {line}",
                log_path.display()
            );
        }
    }
}

#[cfg(windows)]
fn run_sc_sync(args: &[&str]) -> Result<std::process::Output, String> {
    std::process::Command::new("sc.exe")
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|err| format!("cannot execute sc.exe {}: {err}", args.join(" ")))
}

#[cfg(windows)]
fn query_state_sync() -> Result<u32, String> {
    use crate::service::SERVICE_NAME;

    let args = ["query", SERVICE_NAME];
    let output = run_sc_sync(&args)?;
    if !output.status.success() {
        return Err(format!(
            "sc.exe {} exited with {}: {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_sc_query_state(&stdout).ok_or_else(|| {
        format!(
            "could not parse service state from sc.exe query output: {}",
            stdout.trim()
        )
    })
}

#[cfg(windows)]
fn start_service_sync() -> Result<(), String> {
    use crate::service::SERVICE_NAME;

    let args = ["start", SERVICE_NAME];
    let output = run_sc_sync(&args)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        return Err(format!(
            "sc.exe {} exited with {} (stderr: {stderr}; stdout: {stdout})",
            args.join(" "),
            output.status
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub async fn restart_agent_service() -> Result<(), PlatformError> {
    use std::process::Stdio;

    use crate::service::SERVICE_NAME;

    async fn run_sc(args: &[&str]) -> Result<std::process::Output, PlatformError> {
        tokio::process::Command::new("sc.exe")
            .args(args)
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(PlatformError::Io)
    }

    fn sc_failure(args: &[&str], output: &std::process::Output) -> PlatformError {
        PlatformError::Message(format!(
            "sc.exe {} exited with {}: {}",
            args.join(" "),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }

    async fn query_state() -> Result<u32, PlatformError> {
        let args = ["query", SERVICE_NAME];
        let output = run_sc(&args).await?;
        if !output.status.success() {
            return Err(sc_failure(&args, &output));
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_sc_query_state(&stdout).ok_or_else(|| {
            PlatformError::Message(format!(
                "could not parse service state from sc.exe query output: {}",
                stdout.trim()
            ))
        })
    }

    let stop_args = ["stop", SERVICE_NAME];
    let stop_output = run_sc(&stop_args).await?;
    let state_after_stop = query_state().await?;
    if !stop_output.status.success() && state_after_stop != SC_STATE_STOPPED {
        return Err(sc_failure(&stop_args, &stop_output));
    }

    let deadline = tokio::time::Instant::now() + RESTART_STOP_TIMEOUT;
    loop {
        let state = query_state().await?;
        if state == SC_STATE_STOPPED {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(PlatformError::Message(format!(
                "service {SERVICE_NAME} did not reach STOPPED within {} seconds (state code {state})",
                RESTART_STOP_TIMEOUT.as_secs()
            )));
        }
        tokio::time::sleep(RESTART_POLL_INTERVAL).await;
    }

    let start_args = ["start", SERVICE_NAME];
    let start_output = run_sc(&start_args).await?;
    if !start_output.status.success() {
        return Err(sc_failure(&start_args, &start_output));
    }
    tracing::info!(
        event = "update.restart_completed",
        service = SERVICE_NAME,
        "service stop/start completed via sc.exe"
    );
    Ok(())
}

#[cfg(not(windows))]
pub async fn restart_agent_service() -> Result<(), PlatformError> {
    tracing::info!(
        event = "update.restart_windows_only",
        "agent service restart is Windows-only; skipping restart on this platform"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sc_query_state_codes() {
        let stopped = "\r\nSERVICE_NAME: GGClientAgent\r\n        TYPE               : 10  WIN32_OWN_PROCESS\r\n        STATE              : 1  STOPPED\r\n";
        assert_eq!(parse_sc_query_state(stopped), Some(SC_STATE_STOPPED));
        let running = "STATE : 4 RUNNING";
        assert_eq!(parse_sc_query_state(running), Some(SC_STATE_RUNNING));
        assert_eq!(parse_sc_query_state("no state line"), None);
    }

    #[tokio::test]
    async fn non_windows_restart_is_logged_noop() {
        #[cfg(not(windows))]
        {
            assert!(restart_agent_service().await.is_ok());
            let restarter = PlatformServiceRestarter::new();
            assert!(restarter.restart().await.is_ok());
        }
    }
}
