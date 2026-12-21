//! GGClient Agent binary: Windows service / console dev host, provisioning and
//! local status client.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(not(windows))]
use ggclient_agent_core::DevFileInstanceGuard;
use ggclient_agent_core::{
    lock_store, provision, run_agent, try_load_api, AgentIpcHandler, AgentRuntime, Clock, Config,
    RandomJitter, RuntimeStatus, SharedStore, StoreJournalSink, SystemClock,
};
use ggclient_agent_storage::{SecretProtector, StateStore};
use ggclient_api::HttpDeviceApi;
use ggclient_ipc::{IpcHandler, JournalSink, ShutdownController, DEFAULT_REQUEST_TIMEOUT};
use ggclient_updater::{ServiceRestarter, UpdateCheckReport, UpdateClient, Version};
use serde_json::json;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::EnvFilter;

/// Unix dev-mode socket name inside the state directory. Production Windows
/// uses the configured named pipe instead.
#[cfg(unix)]
const DEV_IPC_SOCKET_FILENAME: &str = "agent.sock";

const USAGE: &str = "\
GGClient Agent

USAGE:
  ggclient-agent provision     Read a device token from stdin, validate it via
                               GET /device/me and store it protected. Stop the
                               running agent before re-provisioning.
  ggclient-agent status        Print the IPC `ping` result as JSON.
  ggclient-agent update-check  Check the update source, verify/stage a newer
                               executable if available, and print one JSON
                               report. Never applies or restarts; no --apply.
  ggclient-agent run           Run in console/dev mode (Ctrl-C to stop).
  ggclient-agent service       Run as the Windows Service (SCM entry point).
  ggclient-agent install       Register the Windows Service (admin; alias --install).
  ggclient-agent uninstall     Remove the Windows Service (admin; alias --uninstall).
  ggclient-agent help          Show this help.

CONFIGURATION:
  agent.toml in the working directory (or GGDESK_CONFIG, or
  %ProgramData%\\GGClient\\agent.toml on Windows). Environment overrides:
  GGDESK_API_BASE_URL, GGDESK_STATE_DIR, GGCLIENT_AUTO_UPDATE,
  GGCLIENT_UPDATE_INTERVAL_S, GGCLIENT_UPDATE_URL, GGCLIENT_UPDATE_REPO,
  GGCLIENT_GITHUB_TOKEN.
";

fn main() {
    match real_main() {
        Ok(()) => {}
        Err(message) => {
            eprintln!("ggclient-agent: {message}");
            std::process::exit(1);
        }
    }
}

fn real_main() -> Result<(), String> {
    let raw_args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if raw_args
        .first()
        .and_then(|arg| arg.to_str())
        .is_some_and(|arg| arg == "__restart-helper")
    {
        return ggclient_platform_windows::run_restart_helper(&raw_args[1..]);
    }
    let args: Vec<String> = raw_args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    if args.len() > 1 {
        eprintln!("{USAGE}");
        return Err("unexpected extra arguments".to_string());
    }
    let Some(command) = args.first().map(String::as_str) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    match command {
        "provision" => block_on(cmd_provision()),
        "status" => block_on(cmd_status()),
        "update-check" => block_on(cmd_update_check()),
        "run" | "console" => block_on(cmd_run()),
        "service" => cmd_service(),
        "install" | "--install" => cmd_install(),
        "uninstall" | "--uninstall" => cmd_uninstall(),
        "help" | "--help" | "-h" => {
            println!("{USAGE}");
            Ok(())
        }
        "version" | "--version" | "-V" => {
            println!("ggclient-agent {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        other => {
            eprintln!("{USAGE}");
            Err(format!("unknown command: {other}"))
        }
    }
}

fn block_on<F>(future: F) -> Result<(), String>
where
    F: std::future::Future<Output = Result<(), String>>,
{
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("failed to start tokio runtime: {err}"))?;
    runtime.block_on(future)
}

fn load_config() -> Result<Config, String> {
    let path = Config::default_config_path();
    Config::load(&path).map_err(|err| err.to_string())
}

/// Startup context that selects the state-directory ACL failure policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupMode {
    Provision,
    Console,
    /// Constructed by the Windows SCM entry point and by the portable policy
    /// tests; non-Windows normal builds return the explicit unsupported error
    /// in `cmd_service` before selecting a startup mode.
    #[allow(dead_code)]
    Service,
}

impl StartupMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Provision => "provision",
            Self::Console => "console",
            Self::Service => "service",
        }
    }

    fn acl_failure_policy(self) -> StateDirAclFailurePolicy {
        match self {
            // Provisioning creates the state directory and credential file, and
            // service startup runs unattended: never continue with weak ACLs.
            Self::Provision | Self::Service => StateDirAclFailurePolicy::FailFast,
            // Console dev mode warns loudly and continues on ACL failure.
            Self::Console => StateDirAclFailurePolicy::WarnContinue,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StateDirAclFailurePolicy {
    FailFast,
    WarnContinue,
}

fn prepare_state_dir_with<F>(
    state_dir: &Path,
    policy: StateDirAclFailurePolicy,
    harden: F,
) -> Result<Option<ggclient_platform_windows::AclError>, String>
where
    F: FnOnce(&Path) -> Result<(), ggclient_platform_windows::AclError>,
{
    // Create/ensure the state directory before hardening it, and before logs,
    // SQLite WAL files or device-token.dpapi are created, so children inherit
    // the protected DACL.
    std::fs::create_dir_all(state_dir).map_err(|err| {
        format!(
            "cannot create state directory {}: {err}",
            state_dir.display()
        )
    })?;
    match harden(state_dir) {
        Ok(()) => Ok(None),
        Err(err) => match policy {
            StateDirAclFailurePolicy::FailFast => Err(format!(
                "state-directory ACL hardening failed for {}: {err}; refusing to continue",
                state_dir.display()
            )),
            StateDirAclFailurePolicy::WarnContinue => Ok(Some(err)),
        },
    }
}

fn prepare_state_dir(
    state_dir: &Path,
    mode: StartupMode,
) -> Result<Option<ggclient_platform_windows::AclError>, String> {
    prepare_state_dir_with(
        state_dir,
        mode.acl_failure_policy(),
        ggclient_platform_windows::harden_directory_acl,
    )
}

fn log_state_dir_prepared(
    state_dir: &Path,
    mode: StartupMode,
    acl_warning: Option<&ggclient_platform_windows::AclError>,
) {
    if let Some(err) = acl_warning {
        eprintln!(
            "ggclient-agent: WARNING: state-directory ACL hardening failed for {}: {err}; continuing in console dev mode",
            state_dir.display()
        );
        tracing::error!(
            error = %err,
            path = %state_dir.display(),
            mode = mode.as_str(),
            "state-directory ACL hardening failed; continuing because console dev mode uses warn-continue"
        );
        return;
    }
    #[cfg(windows)]
    tracing::info!(
        path = %state_dir.display(),
        mode = mode.as_str(),
        acl = "protected-system-admins-current-user",
        "state directory prepared and ACL hardened"
    );
    #[cfg(not(windows))]
    tracing::info!(
        path = %state_dir.display(),
        mode = mode.as_str(),
        acl = "windows-only-noop",
        "state directory prepared; ACL hardening is Windows-only and was skipped on this platform"
    );
}

fn init_logging(config: &Config) -> Result<WorkerGuard, String> {
    let logs_dir = config.state_dir().join("logs");
    std::fs::create_dir_all(&logs_dir)
        .map_err(|err| format!("cannot create log directory {}: {err}", logs_dir.display()))?;
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("agent")
        .filename_suffix("jsonl")
        .max_log_files(config.log_max_files)
        .build(&logs_dir)
        .map_err(|err| {
            format!(
                "cannot initialize rolling log in {}: {err}",
                logs_dir.display()
            )
        })?;
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_current_span(false)
        .with_span_list(false)
        .with_ansi(false)
        .with_env_filter(filter)
        .with_writer(writer)
        .try_init()
        .map_err(|err| format!("failed to initialize tracing: {err}"))?;
    Ok(guard)
}

#[cfg(windows)]
fn platform_instance_guard(
    state_dir: &std::path::Path,
) -> Arc<dyn ggclient_agent_core::InstanceGuard> {
    let _ = state_dir;
    Arc::new(ggclient_platform_windows::WindowsInstanceGuard::new())
}

#[cfg(not(windows))]
fn platform_instance_guard(
    state_dir: &std::path::Path,
) -> Arc<dyn ggclient_agent_core::InstanceGuard> {
    Arc::new(DevFileInstanceGuard::new(state_dir))
}

#[cfg(windows)]
fn platform_protector() -> Arc<dyn SecretProtector> {
    Arc::new(ggclient_platform_windows::DpapiProtector::new())
}

#[cfg(not(windows))]
fn platform_protector() -> Arc<dyn SecretProtector> {
    Arc::new(ggclient_agent_storage::DevFallbackProtector::new())
}

fn open_store(state_dir: &std::path::Path) -> Result<(SharedStore, Option<PathBuf>), String> {
    let store = StateStore::open_in_dir(state_dir).map_err(|err| err.to_string())?;
    let recovered = store.recovered_from().map(PathBuf::from);
    Ok((Arc::new(Mutex::new(store)), recovered))
}

async fn cmd_provision() -> Result<(), String> {
    let config = load_config()?;
    let state_dir = config.state_dir();
    let acl_warning = prepare_state_dir(&state_dir, StartupMode::Provision)?;
    let _log_guard = init_logging(&config)?;
    log_state_dir_prepared(&state_dir, StartupMode::Provision, acl_warning.as_ref());
    let _instance_lock = platform_instance_guard(&state_dir)
        .acquire()
        .map_err(|err| err.to_string())?;
    let (store, recovered) = open_store(&state_dir)?;
    if let Some(path) = recovered {
        tracing::warn!(
            broken_db = %path.display(),
            "corrupt database moved aside before provisioning"
        );
        lock_store(&store)
            .journal(
                "storage.corrupt_recovered",
                None,
                &json!({"action": "moved_aside_and_recreated"}),
            )
            .map_err(|err| err.to_string())?;
    }

    let protector = platform_protector();
    let mut token = String::new();
    std::io::stdin()
        .read_to_string(&mut token)
        .map_err(|err| format!("cannot read device token from stdin: {err}"))?;
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err("no device token was provided on stdin".into());
    }

    let api = HttpDeviceApi::new(&config.api_base_url, trimmed).map_err(|err| err.to_string())?;
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let provisioning = provision(
        &store,
        &api,
        &config,
        token.as_bytes(),
        protector.as_ref(),
        clock.as_ref(),
    )
    .await
    .map_err(|err| err.to_string())?;

    let summary = json!({
        "pc_id": provisioning.pc_id,
        "tenant_id": provisioning.tenant_id,
        "branch_id": provisioning.branch_id,
        "pc_name": provisioning.pc_name,
        "api_base_url": provisioning.api_base_url,
        "token_fingerprint": provisioning.token_fingerprint,
        "provisioned_at": provisioning.provisioned_at,
        "state_dir": state_dir.display().to_string(),
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&summary)
            .map_err(|err| format!("failed to encode provisioning summary: {err}"))?
    );
    Ok(())
}

#[cfg(unix)]
async fn ping_via_ipc(config: &Config) -> Result<ggclient_ipc::Response, String> {
    let socket_path = config.state_dir().join(DEV_IPC_SOCKET_FILENAME);
    let client = ggclient_ipc::unix::UnixIpcClient::new(socket_path);
    client
        .request("ping", json!({}), DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(|err| err.to_string())
}

#[cfg(windows)]
async fn ping_via_ipc(config: &Config) -> Result<ggclient_ipc::Response, String> {
    let client = ggclient_ipc::windows_pipe::WindowsPipeClient::new(config.pipe_name());
    client
        .request("ping", json!({}), DEFAULT_REQUEST_TIMEOUT)
        .await
        .map_err(|err| err.to_string())
}

async fn cmd_status() -> Result<(), String> {
    let config = load_config()?;
    let response = ping_via_ipc(&config).await?;
    if response.ok {
        let result = response.result.unwrap_or(serde_json::Value::Null);
        println!(
            "{}",
            serde_json::to_string_pretty(&result)
                .map_err(|err| format!("failed to encode ping result: {err}"))?
        );
        Ok(())
    } else {
        let err = response.error.unwrap_or(ggclient_ipc::IpcError {
            code: "unknown_error".into(),
            message: "agent returned an error without details".into(),
        });
        Err(format!("{}: {}", err.code, err.message))
    }
}

async fn update_check_with_config(
    config: &Config,
    state_dir: &Path,
) -> Result<UpdateCheckReport, String> {
    let source = config.update_source().map_err(|err| err.to_string())?;
    let client = UpdateClient::new(source).map_err(|err| err.to_string())?;
    let current_version = Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|err| format!("invalid running agent version: {err}"))?;
    Ok(client.check_and_stage(&current_version, state_dir).await)
}

async fn cmd_update_check() -> Result<(), String> {
    let config = load_config()?;
    let state_dir = config.state_dir();
    let acl_warning = prepare_state_dir(&state_dir, StartupMode::Console)?;
    let _log_guard = init_logging(&config)?;
    log_state_dir_prepared(&state_dir, StartupMode::Console, acl_warning.as_ref());
    let report = update_check_with_config(&config, &state_dir).await?;
    println!(
        "{}",
        serde_json::to_string(&report)
            .map_err(|err| format!("failed to encode update-check report: {err}"))?
    );
    Ok(())
}

/// Opens the single-instance guard, state store, API client and IPC handler,
/// then runs heartbeat/sync loops and the IPC server until `stop` resolves or a
/// loop/server fails. Shared by console mode and the Windows SCM entry point.
async fn run_agent_stack<F>(config: Config, mode: StartupMode, stop: F) -> Result<(), String>
where
    F: std::future::Future<Output = ()> + Send,
{
    let state_dir = config.state_dir();
    let acl_warning = prepare_state_dir(&state_dir, mode)?;
    let _log_guard = init_logging(&config)?;
    log_state_dir_prepared(&state_dir, mode, acl_warning.as_ref());
    let _instance_lock = platform_instance_guard(&state_dir)
        .acquire()
        .map_err(|err| {
            tracing::error!(error = %err, "single-instance guard rejected startup");
            err.to_string()
        })?;
    let (store, recovered) = open_store(&state_dir)?;
    if let Some(path) = recovered {
        tracing::warn!(
            broken_db = %path.display(),
            "corrupt database moved aside; starting with fresh state and stored token file"
        );
        lock_store(&store)
            .journal(
                "storage.corrupt_recovered",
                None,
                &json!({"action": "moved_aside_and_recreated"}),
            )
            .map_err(|err| err.to_string())?;
    }

    let protector = platform_protector();
    let api = try_load_api(&store, &config, &protector);
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let status = Arc::new(RuntimeStatus::new());
    let hardware_info = ggclient_platform_windows::hardware_info(env!("CARGO_PKG_VERSION"));
    let update_source = config.update_source().map_err(|err| err.to_string())?;
    let updater = Arc::new(UpdateClient::new(update_source).map_err(|err| err.to_string())?);
    let restarter: Arc<dyn ServiceRestarter> = Arc::new(
        ggclient_platform_windows::PlatformServiceRestarter::with_log_path(
            state_dir.join("logs").join("update-restart.jsonl"),
        ),
    );
    let runtime = AgentRuntime::new(
        config.clone(),
        Arc::clone(&store),
        api,
        Arc::clone(&protector),
        Arc::clone(&clock),
        Arc::new(RandomJitter),
        hardware_info,
        Arc::clone(&status),
    )
    .with_update(updater, restarter);
    let handler: Arc<dyn IpcHandler> = Arc::new(AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&protector),
        Arc::clone(&status),
        Arc::new(config.clone()),
        Arc::clone(&clock),
    ));
    let journal: Arc<dyn JournalSink> = Arc::new(StoreJournalSink::new(Arc::clone(&store)));

    let (controller, signal) = ShutdownController::new();
    let mut agent_task = tokio::spawn(run_agent(runtime, signal.clone()));
    #[cfg(unix)]
    let mut ipc_task = {
        let socket_path = state_dir.join(DEV_IPC_SOCKET_FILENAME);
        let server = ggclient_ipc::unix::UnixSocketServer::new(socket_path);
        tracing::info!(
            version = env!("CARGO_PKG_VERSION"),
            state_dir = %state_dir.display(),
            transport = "unix-socket-dev",
            provisioned = lock_store(&store).provisioning().ok().flatten().is_some(),
            "GGClient Agent starting"
        );
        tokio::spawn(async move { server.run(handler, journal, signal).await })
    };
    #[cfg(windows)]
    let mut ipc_task = {
        let server = ggclient_ipc::windows_pipe::WindowsPipeServer::new(
            config.pipe_name(),
            config.kiosk_exe.as_ref().map(PathBuf::from),
            config.kiosk_sid.clone(),
        );
        tracing::info!(
            version = env!("CARGO_PKG_VERSION"),
            state_dir = %state_dir.display(),
            transport = "windows-named-pipe",
            provisioned = lock_store(&store).provisioning().ok().flatten().is_some(),
            "GGClient Agent starting"
        );
        tokio::spawn(async move { server.run(handler, journal, signal).await })
    };

    let mut failure: Option<String> = None;
    {
        let mut stop = Box::pin(stop);
        tokio::select! {
            _ = &mut stop => {
                tracing::info!("shutdown requested");
            }
            result = &mut ipc_task => {
                let message = match result {
                    Ok(Ok(())) => "IPC server exited unexpectedly".to_string(),
                    Ok(Err(err)) => format!("IPC server failed: {err}"),
                    Err(err) => format!("IPC server task failed: {err}"),
                };
                tracing::error!(error = %message, "IPC server stopped");
                failure = Some(message);
            }
            result = &mut agent_task => {
                let message = match result {
                    Ok(()) => "agent loops exited unexpectedly".to_string(),
                    Err(err) => format!("agent loops task failed: {err}"),
                };
                tracing::error!(error = %message, "agent loops stopped");
                failure = Some(message);
            }
        }
    }
    controller.shutdown();

    // Give the loops and IPC server time to observe cancellation and close the
    // state store cleanly before aborting them.
    let wait_agent = async {
        if !agent_task.is_finished() {
            let _ = (&mut agent_task).await;
        }
    };
    let wait_ipc = async {
        if !ipc_task.is_finished() {
            let _ = (&mut ipc_task).await;
        }
    };
    if tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(wait_agent, wait_ipc);
    })
    .await
    .is_err()
    {
        tracing::warn!("graceful shutdown timed out; aborting remaining tasks");
        agent_task.abort();
        ipc_task.abort();
    }
    drop(_instance_lock);
    match failure {
        Some(message) => Err(message),
        None => {
            tracing::info!("GGClient Agent stopped");
            Ok(())
        }
    }
}

async fn cmd_run() -> Result<(), String> {
    let config = load_config()?;
    run_agent_stack(config, StartupMode::Console, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}

#[cfg(windows)]
fn cmd_service() -> Result<(), String> {
    let config = load_config()?;
    ggclient_platform_windows::run_as_service(move |stop| {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|err| format!("failed to start tokio runtime: {err}"))?;
        runtime.block_on(run_agent_stack(config, StartupMode::Service, stop.wait()))
    })
    .map_err(|err| err.to_string())
}

#[cfg(not(windows))]
fn cmd_service() -> Result<(), String> {
    Err(
        "Windows service mode is only supported on Windows; use `ggclient-agent run` for console dev mode"
            .into(),
    )
}

fn cmd_install() -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|err| format!("cannot locate the current executable: {err}"))?;
    ggclient_platform_windows::install_service(&exe).map_err(|err| err.to_string())?;
    println!("GGClient Agent service installed: {}", exe.display());
    Ok(())
}

fn cmd_uninstall() -> Result<(), String> {
    ggclient_platform_windows::uninstall_service().map_err(|err| err.to_string())?;
    println!("GGClient Agent service removed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use ggclient_platform_windows::AclError;

    static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn unique_temp_dir(label: &str) -> PathBuf {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!(
            "ggclient-agent-{label}-{}-{id}",
            std::process::id()
        ))
    }

    #[test]
    fn acl_failure_policy_fails_fast_for_provision_and_service_and_warns_for_console() {
        assert_eq!(
            StartupMode::Provision.acl_failure_policy(),
            StateDirAclFailurePolicy::FailFast
        );
        assert_eq!(
            StartupMode::Service.acl_failure_policy(),
            StateDirAclFailurePolicy::FailFast
        );
        assert_eq!(
            StartupMode::Console.acl_failure_policy(),
            StateDirAclFailurePolicy::WarnContinue
        );
    }

    #[test]
    fn fail_fast_state_dir_preparation_propagates_typed_acl_error() {
        let state_dir = unique_temp_dir("acl-fail-fast");
        let _ = std::fs::remove_dir_all(&state_dir);
        let synthetic = AclError::InvalidPath {
            path: state_dir.clone(),
            reason: "synthetic test failure",
        };
        let mut calls = 0;
        let result =
            prepare_state_dir_with(&state_dir, StateDirAclFailurePolicy::FailFast, |path| {
                calls += 1;
                assert_eq!(path, state_dir);
                Err(synthetic.clone())
            });
        assert_eq!(calls, 1);
        assert!(state_dir.is_dir());
        let message = result.unwrap_err();
        assert!(message.contains("state-directory ACL hardening failed"));
        assert!(message.contains("synthetic test failure"));
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn warn_continue_state_dir_preparation_returns_acl_error_for_loud_logging() {
        let state_dir = unique_temp_dir("acl-warn-continue");
        let _ = std::fs::remove_dir_all(&state_dir);
        let synthetic = AclError::InvalidPath {
            path: state_dir.clone(),
            reason: "synthetic test failure",
        };
        let mut calls = 0;
        let result =
            prepare_state_dir_with(&state_dir, StateDirAclFailurePolicy::WarnContinue, |path| {
                calls += 1;
                assert_eq!(path, state_dir);
                Err(synthetic.clone())
            });
        assert_eq!(calls, 1);
        assert!(state_dir.is_dir());
        assert_eq!(result.unwrap(), Some(synthetic));
        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[tokio::test]
    async fn update_check_json_shape_with_stubbed_source() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        use sha2::{Digest, Sha256};

        let exe = b"stubbed update executable bytes".to_vec();
        let digest = hex::encode(Sha256::digest(&exe));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let exe_for_server = exe.clone();
        let digest_for_server = digest.clone();
        let addr_for_server = addr.clone();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let request = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("");
                let body = if path == "/manifest.json" {
                    format!(
                        r#"{{"version":"0.3.0","exe_url":"http://{addr_for_server}/exe","sha256":"{digest_for_server}"}}"#
                    )
                    .into_bytes()
                } else if path == "/exe" {
                    exe_for_server.clone()
                } else {
                    Vec::new()
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
                stream.flush().unwrap();
            }
        });

        let state_dir = unique_temp_dir("update-check");
        let _ = std::fs::remove_dir_all(&state_dir);
        std::fs::create_dir_all(&state_dir).unwrap();
        let mut config = Config::minimal("http://127.0.0.1:8000", state_dir.clone()).unwrap();
        config.update_url = Some(format!("http://{addr}/manifest.json"));
        config.normalize_and_validate().unwrap();

        let report = update_check_with_config(&config, &state_dir)
            .await
            .expect("update check");
        server.join().unwrap();
        let value = serde_json::to_value(&report).unwrap();
        let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "current_version",
                "error",
                "latest_version",
                "source",
                "staged_path",
                "update_available"
            ]
        );
        assert_eq!(value["current_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(value["latest_version"], "0.3.0");
        assert_eq!(value["update_available"], true);
        assert_eq!(value["source"], "custom_manifest");
        let expected_staged = state_dir
            .join("updates")
            .join("0.3.0")
            .join("ggclient-agent.new.exe");
        assert_eq!(
            value["staged_path"],
            expected_staged.to_string_lossy().to_string()
        );
        assert!(value["error"].is_null());
        assert_eq!(std::fs::read(&expected_staged).unwrap(), exe);
        let _ = std::fs::remove_dir_all(&state_dir);
    }
}
