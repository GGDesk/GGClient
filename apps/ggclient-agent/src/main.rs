//! GGClient Agent binary: Windows service / console dev host, provisioning and
//! local status client.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(not(windows))]
use ggclient_agent_core::DevFileInstanceGuard;
use ggclient_agent_core::{
    lock_store, provision, reconcile_startup, run_agent, run_maintenance_loop, try_load_api,
    AdminIpcHandler, AgentIpcHandler, AgentRuntime, Clock, Config, LockdownController,
    MaintenanceRuntime, RandomJitter, RuntimeStatus, SharedStore, StoreJournalSink, SystemClock,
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
/// Unix dev-mode admin socket name inside the state directory. Windows uses
/// the admin named pipe (`DEFAULT_ADMIN_PIPE_NAME`).
#[cfg(unix)]
const DEV_ADMIN_SOCKET_FILENAME: &str = "admin.sock";
/// Admin operations (lockdown apply/remove, WMI/PowerShell calls) can take a
/// few minutes, so CLI admin requests use a longer timeout than kiosk IPC.
const ADMIN_REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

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
  ggclient-agent lockdown status
                               Print kiosk lockdown/maintenance status (admin).
  ggclient-agent lockdown apply --kiosk-exe <path> [--maintenance-minutes <n>]
                               Install kiosk lockdown (admin; Windows only).
                               --maintenance-minutes is 5..60 (default 15).
  ggclient-agent lockdown remove
                               Remove kiosk lockdown (admin; Windows only).
  ggclient-agent lockdown end-maintenance
                               End active staff maintenance and relock (admin).
  ggclient-agent help          Show this help.

CONFIGURATION:
  agent.toml in the working directory (or GGDESK_CONFIG, or
  %ProgramData%\\GGClient\\agent.toml on Windows). Environment overrides:
  GGDESK_API_BASE_URL, GGDESK_STATE_DIR, GGCLIENT_AUTO_UPDATE,
  GGCLIENT_UPDATE_INTERVAL_S, GGCLIENT_GITHUB_TOKEN.
  Auto-updates always check GitHub Releases for GGDesk/GGClient.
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
    if args.is_empty() {
        eprintln!("{USAGE}");
        std::process::exit(2);
    }
    let command = match parse_cli_args(&args) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{USAGE}");
            return Err(message);
        }
    };
    match command {
        CliCommand::Provision => block_on(cmd_provision()),
        CliCommand::Status => block_on(cmd_status()),
        CliCommand::UpdateCheck => block_on(cmd_update_check()),
        CliCommand::Run => block_on(cmd_run()),
        CliCommand::Service => cmd_service(),
        CliCommand::Install => cmd_install(),
        CliCommand::Uninstall => cmd_uninstall(),
        CliCommand::Help => {
            println!("{USAGE}");
            Ok(())
        }
        CliCommand::Version => {
            println!("ggclient-agent {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        CliCommand::LockdownStatus
        | CliCommand::LockdownApply { .. }
        | CliCommand::LockdownRemove
        | CliCommand::LockdownEndMaintenance => block_on(cmd_lockdown(command)),
    }
}

/// Parsed CLI command. Pure parsing keeps all argument validation unit-tested.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CliCommand {
    Provision,
    Status,
    UpdateCheck,
    Run,
    Service,
    Install,
    Uninstall,
    Help,
    Version,
    LockdownStatus,
    LockdownApply {
        kiosk_exe: String,
        maintenance_duration_s: u32,
    },
    LockdownRemove,
    LockdownEndMaintenance,
}

const DEFAULT_MAINTENANCE_MINUTES: u32 = 15;
const MIN_MAINTENANCE_MINUTES: u32 = 5;
const MAX_MAINTENANCE_MINUTES: u32 = 60;

fn parse_cli_args(args: &[String]) -> Result<CliCommand, String> {
    let Some(command) = args.first().map(String::as_str) else {
        return Err("missing command".to_string());
    };
    let rest = &args[1..];
    let single = |parsed: CliCommand| -> Result<CliCommand, String> {
        if rest.is_empty() {
            Ok(parsed)
        } else {
            Err(format!("unexpected extra arguments for `{command}`"))
        }
    };
    match command {
        "provision" => single(CliCommand::Provision),
        "status" => single(CliCommand::Status),
        "update-check" => single(CliCommand::UpdateCheck),
        "run" | "console" => single(CliCommand::Run),
        "service" => single(CliCommand::Service),
        "install" | "--install" => single(CliCommand::Install),
        "uninstall" | "--uninstall" => single(CliCommand::Uninstall),
        "help" | "--help" | "-h" => single(CliCommand::Help),
        "version" | "--version" | "-V" => single(CliCommand::Version),
        "lockdown" => parse_lockdown_args(rest),
        other => Err(format!("unknown command: {other}")),
    }
}

fn parse_lockdown_args(args: &[String]) -> Result<CliCommand, String> {
    let Some(action) = args.first().map(String::as_str) else {
        return Err(
            "lockdown requires a subcommand: status, apply, remove, end-maintenance".into(),
        );
    };
    let rest = &args[1..];
    match action {
        "status" => {
            if rest.is_empty() {
                Ok(CliCommand::LockdownStatus)
            } else {
                Err("unexpected extra arguments for `lockdown status`".into())
            }
        }
        "remove" => {
            if rest.is_empty() {
                Ok(CliCommand::LockdownRemove)
            } else {
                Err("unexpected extra arguments for `lockdown remove`".into())
            }
        }
        "end-maintenance" => {
            if rest.is_empty() {
                Ok(CliCommand::LockdownEndMaintenance)
            } else {
                Err("unexpected extra arguments for `lockdown end-maintenance`".into())
            }
        }
        "apply" => parse_lockdown_apply_args(rest),
        other => Err(format!("unknown lockdown subcommand: {other}")),
    }
}

fn parse_lockdown_apply_args(args: &[String]) -> Result<CliCommand, String> {
    let mut kiosk_exe: Option<String> = None;
    let mut maintenance_minutes: Option<u32> = None;
    let mut index = 0usize;
    while index < args.len() {
        let flag = args[index].as_str();
        let Some(value) = args.get(index + 1) else {
            return Err(format!("missing value for `{flag}`"));
        };
        match flag {
            "--kiosk-exe" => {
                if kiosk_exe.is_some() {
                    return Err("`--kiosk-exe` may only be specified once".into());
                }
                ggclient_ipc::validate_kiosk_exe_path(value)
                    .map_err(|message| format!("invalid --kiosk-exe: {message}"))?;
                kiosk_exe = Some(value.clone());
            }
            "--maintenance-minutes" => {
                if maintenance_minutes.is_some() {
                    return Err("`--maintenance-minutes` may only be specified once".into());
                }
                let minutes: u32 = value
                    .parse()
                    .map_err(|_| "--maintenance-minutes must be a whole number".to_string())?;
                if !(MIN_MAINTENANCE_MINUTES..=MAX_MAINTENANCE_MINUTES).contains(&minutes) {
                    return Err(format!(
                        "--maintenance-minutes must be between {MIN_MAINTENANCE_MINUTES} and {MAX_MAINTENANCE_MINUTES}"
                    ));
                }
                maintenance_minutes = Some(minutes);
            }
            other => return Err(format!("unknown option for `lockdown apply`: {other}")),
        }
        index += 2;
    }
    let kiosk_exe = kiosk_exe.ok_or_else(|| {
        "`lockdown apply` requires --kiosk-exe <absolute path to .exe>".to_string()
    })?;
    let minutes = maintenance_minutes.unwrap_or(DEFAULT_MAINTENANCE_MINUTES);
    Ok(CliCommand::LockdownApply {
        kiosk_exe,
        maintenance_duration_s: minutes * 60,
    })
}

fn map_admin_transport_error(err: ggclient_ipc::IpcTransportError) -> String {
    let text = err.to_string();
    let lower = text.to_ascii_lowercase();
    if lower.contains("permission")
        || lower.contains("access is denied")
        || lower.contains("os error 13")
        || lower.contains("os error 5")
    {
        return "permission denied: run this command as an administrator".to_string();
    }
    if matches!(err, ggclient_ipc::IpcTransportError::Timeout) {
        return "timed out waiting for the GGClient Agent admin IPC endpoint".to_string();
    }
    if lower.contains("no such file")
        || lower.contains("os error 2")
        || lower.contains("cannot find the file")
        || lower.contains("connection refused")
        || lower.contains("os error 111")
    {
        return "GGClient Agent is not running (admin IPC endpoint unavailable)".to_string();
    }
    format!("GGClient Agent admin IPC is unavailable: {text}")
}

fn map_admin_ipc_error(error: &ggclient_ipc::IpcError) -> String {
    match error.code.as_str() {
        "unsupported_platform" => "kiosk lockdown is only supported on Windows".to_string(),
        "unsupported_edition" => format!("unsupported Windows edition: {}", error.message),
        "lockdown_not_installed" => "kiosk lockdown is not installed on this PC".to_string(),
        "invalid_kiosk_exe" => format!("invalid kiosk executable: {}", error.message),
        "maintenance_active" => "end active maintenance before changing kiosk lockdown".to_string(),
        "no_active_maintenance" => "no maintenance window is active".to_string(),
        "invalid_request" => error.message.clone(),
        _ => format!("{}: {}", error.code, error.message),
    }
}

async fn send_admin_request(
    config: &Config,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // Windows always uses the fixed admin pipe name; only Unix reads config.
    #[cfg(windows)]
    let _ = config;
    #[cfg(unix)]
    let response = {
        let path = config.state_dir().join(DEV_ADMIN_SOCKET_FILENAME);
        let client = ggclient_ipc::unix::UnixIpcClient::new(path);
        client
            .admin_request(method, params, ADMIN_REQUEST_TIMEOUT)
            .await
    };
    #[cfg(windows)]
    let response = {
        let client = ggclient_ipc::windows_pipe::WindowsPipeClient::new(
            ggclient_ipc::DEFAULT_ADMIN_PIPE_NAME,
        );
        client
            .admin_request(method, params, ADMIN_REQUEST_TIMEOUT)
            .await
    };
    let response = response.map_err(map_admin_transport_error)?;
    if response.ok {
        Ok(response.result.unwrap_or(serde_json::Value::Null))
    } else if let Some(error) = response.error {
        Err(map_admin_ipc_error(&error))
    } else {
        Err("GGClient Agent returned an invalid admin IPC response".to_string())
    }
}

async fn cmd_lockdown(command: CliCommand) -> Result<(), String> {
    let config = load_config()?;
    let result = match command {
        CliCommand::LockdownStatus => {
            send_admin_request(&config, "lockdown_status", json!({})).await?
        }
        CliCommand::LockdownApply {
            kiosk_exe,
            maintenance_duration_s,
        } => {
            send_admin_request(
                &config,
                "lockdown_apply",
                json!({
                    "kiosk_exe": kiosk_exe,
                    "maintenance_duration_s": maintenance_duration_s,
                }),
            )
            .await?
        }
        CliCommand::LockdownRemove => {
            send_admin_request(&config, "lockdown_remove", json!({})).await?
        }
        CliCommand::LockdownEndMaintenance => {
            send_admin_request(&config, "end_maintenance", json!({})).await?
        }
        _ => return Err("internal error: not a lockdown command".to_string()),
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&result)
            .map_err(|err| format!("failed to format admin result: {err}"))?
    );
    Ok(())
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
        api.clone(),
        Arc::clone(&protector),
        Arc::clone(&clock),
        Arc::new(RandomJitter),
        hardware_info,
        Arc::clone(&status),
    )
    .with_update(updater, restarter);
    let update_trigger = runtime.update_trigger();
    #[cfg(windows)]
    let lockdown_controller: Arc<dyn LockdownController> =
        Arc::new(ggclient_platform_windows::WindowsLockdownController);
    #[cfg(not(windows))]
    let lockdown_controller: Arc<dyn LockdownController> =
        Arc::new(ggclient_platform_windows::UnsupportedLockdownController);
    match reconcile_startup(
        &store,
        clock.as_ref(),
        lockdown_controller.as_ref(),
        api.as_deref(),
    )
    .await
    {
        Ok(report) => {
            if report.expired_relocked
                || report.maintenance_kept_active
                || !report.actions.is_empty()
            {
                tracing::info!(
                    expired_relocked = report.expired_relocked,
                    maintenance_kept_active = report.maintenance_kept_active,
                    actions = ?report.actions,
                    "lockdown startup reconciliation completed"
                );
            }
        }
        Err(err) => tracing::warn!(error = %err, "lockdown startup reconciliation failed"),
    }
    let (maintenance, maintenance_worker) = MaintenanceRuntime::new(
        Arc::clone(&store),
        Arc::clone(&clock),
        Arc::clone(&lockdown_controller),
        api.clone(),
    );
    let mut kiosk_handler = AgentIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&protector),
        Arc::clone(&status),
        Arc::new(config.clone()),
        Arc::clone(&clock),
    )
    .with_maintenance(maintenance.clone());
    if let Some(api) = api.clone() {
        kiosk_handler = kiosk_handler.with_api(api);
    }
    if let Some(trigger) = update_trigger {
        kiosk_handler = kiosk_handler.with_update_trigger(trigger);
    }
    let handler: Arc<dyn IpcHandler> = Arc::new(kiosk_handler);
    let admin_handler: Arc<dyn IpcHandler> = Arc::new(AdminIpcHandler::new(
        Arc::clone(&store),
        Arc::clone(&clock),
        Arc::clone(&lockdown_controller),
        maintenance.clone(),
    ));
    let journal: Arc<dyn JournalSink> = Arc::new(StoreJournalSink::new(Arc::clone(&store)));
    let admin_journal: Arc<dyn JournalSink> = Arc::new(StoreJournalSink::new(Arc::clone(&store)));

    let (controller, signal) = ShutdownController::new();
    let mut agent_task = tokio::spawn(run_agent(runtime, signal.clone()));
    let mut maintenance_loop_task =
        tokio::spawn(run_maintenance_loop(maintenance.clone(), signal.clone()));
    let mut maintenance_worker_task = tokio::spawn(maintenance_worker.run(signal.clone()));
    let (effective_kiosk_exe, effective_kiosk_sid) = {
        let guard = lock_store(&store);
        match guard.lockdown_state() {
            Ok(Some(record)) if record.installed => (
                record.kiosk_exe.or_else(|| config.kiosk_exe.clone()),
                record.kiosk_sid.or_else(|| config.kiosk_sid.clone()),
            ),
            _ => (config.kiosk_exe.clone(), config.kiosk_sid.clone()),
        }
    };
    #[cfg(unix)]
    let (mut ipc_task, mut admin_task) = {
        let socket_path = state_dir.join(DEV_IPC_SOCKET_FILENAME);
        let admin_socket_path = state_dir.join(DEV_ADMIN_SOCKET_FILENAME);
        let server = ggclient_ipc::unix::UnixSocketServer::new(socket_path);
        let admin_server = ggclient_ipc::unix::UnixSocketServer::new(admin_socket_path);
        tracing::info!(
            version = env!("CARGO_PKG_VERSION"),
            state_dir = %state_dir.display(),
            transport = "unix-socket-dev",
            provisioned = lock_store(&store).provisioning().ok().flatten().is_some(),
            kiosk_exe_configured = effective_kiosk_exe.is_some(),
            kiosk_sid_configured = effective_kiosk_sid.is_some(),
            "GGClient Agent starting"
        );
        let kiosk_signal = signal.clone();
        let kiosk_task =
            tokio::spawn(async move { server.run(handler, journal, kiosk_signal).await });
        let admin_signal = signal.clone();
        let admin_task = tokio::spawn(async move {
            admin_server
                .run(admin_handler, admin_journal, admin_signal)
                .await
        });
        (kiosk_task, admin_task)
    };
    #[cfg(windows)]
    let (mut ipc_task, mut admin_task) = {
        let allowed_exe = effective_kiosk_exe.as_ref().map(PathBuf::from);
        let server = ggclient_ipc::windows_pipe::WindowsPipeServer::new(
            config.pipe_name(),
            allowed_exe,
            effective_kiosk_sid.clone(),
        );
        let admin_exe = std::env::current_exe().ok();
        let admin_server = ggclient_ipc::windows_pipe::WindowsPipeServer::new_admin(
            ggclient_ipc::DEFAULT_ADMIN_PIPE_NAME,
            admin_exe,
        );
        tracing::info!(
            version = env!("CARGO_PKG_VERSION"),
            state_dir = %state_dir.display(),
            transport = "windows-named-pipe",
            provisioned = lock_store(&store).provisioning().ok().flatten().is_some(),
            "GGClient Agent starting"
        );
        let kiosk_signal = signal.clone();
        let kiosk_task =
            tokio::spawn(async move { server.run(handler, journal, kiosk_signal).await });
        let admin_signal = signal.clone();
        let admin_task = tokio::spawn(async move {
            admin_server
                .run(admin_handler, admin_journal, admin_signal)
                .await
        });
        (kiosk_task, admin_task)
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
            result = &mut admin_task => {
                let message = match result {
                    Ok(Ok(())) => "admin IPC server exited unexpectedly".to_string(),
                    Ok(Err(err)) => format!("admin IPC server failed: {err}"),
                    Err(err) => format!("admin IPC server task failed: {err}"),
                };
                tracing::error!(error = %message, "admin IPC server stopped");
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
        if !admin_task.is_finished() {
            let _ = (&mut admin_task).await;
        }
        if !maintenance_loop_task.is_finished() {
            let _ = (&mut maintenance_loop_task).await;
        }
        if !maintenance_worker_task.is_finished() {
            let _ = (&mut maintenance_worker_task).await;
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
        admin_task.abort();
        maintenance_loop_task.abort();
        maintenance_worker_task.abort();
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

        let source =
            ggclient_updater::UpdateSource::custom(&format!("http://{addr}/manifest.json"))
                .unwrap();
        let client = UpdateClient::new(source).unwrap();
        let current_version = Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
        let report = client.check_and_stage(&current_version, &state_dir).await;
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

    fn parse(words: &[&str]) -> Result<CliCommand, String> {
        let args: Vec<String> = words.iter().map(|s| s.to_string()).collect();
        parse_cli_args(&args)
    }

    #[test]
    fn lockdown_cli_parses_status_remove_and_end_maintenance() {
        assert_eq!(
            parse(&["lockdown", "status"]).unwrap(),
            CliCommand::LockdownStatus
        );
        assert_eq!(
            parse(&["lockdown", "remove"]).unwrap(),
            CliCommand::LockdownRemove
        );
        assert_eq!(
            parse(&["lockdown", "end-maintenance"]).unwrap(),
            CliCommand::LockdownEndMaintenance
        );
        for bad in [
            vec!["lockdown"],
            vec!["lockdown", "status", "extra"],
            vec!["lockdown", "remove", "--force"],
            vec!["lockdown", "end-maintenance", "now"],
            vec!["lockdown", "explode"],
            vec!["lockdown", "apply"],
            vec!["lockdown", "apply", "--kiosk-exe"],
            vec![
                "lockdown",
                "apply",
                "--kiosk-exe",
                "C:\\GGKiosk\\kiosk.exe",
                "--extra",
                "1",
            ],
            vec!["lockdown", "apply", "--kiosk-exe", "relative\\kiosk.exe"],
            vec!["lockdown", "apply", "--kiosk-exe", "C:\\GGKiosk\\kiosk.bat"],
            vec![
                "lockdown",
                "apply",
                "--kiosk-exe",
                "C:\\GGKiosk\\..\\kiosk.exe",
            ],
            vec!["lockdown", "apply", "--maintenance-minutes", "15"],
            vec![
                "lockdown",
                "apply",
                "--kiosk-exe",
                "C:\\GGKiosk\\kiosk.exe",
                "--kiosk-exe",
                "C:\\GGKiosk\\kiosk.exe",
            ],
            vec![
                "lockdown",
                "apply",
                "--kiosk-exe",
                "C:\\GGKiosk\\kiosk.exe",
                "--maintenance-minutes",
            ],
            vec![
                "lockdown",
                "apply",
                "--kiosk-exe",
                "C:\\GGKiosk\\kiosk.exe",
                "--maintenance-minutes",
                "abc",
            ],
            vec![
                "lockdown",
                "apply",
                "--kiosk-exe",
                "C:\\GGKiosk\\kiosk.exe",
                "--maintenance-minutes",
                "4",
            ],
            vec![
                "lockdown",
                "apply",
                "--kiosk-exe",
                "C:\\GGKiosk\\kiosk.exe",
                "--maintenance-minutes",
                "61",
            ],
            vec![
                "lockdown",
                "apply",
                "--kiosk-exe",
                "C:\\GGKiosk\\kiosk.exe",
                "--maintenance-minutes",
                "5",
                "--maintenance-minutes",
                "10",
            ],
        ] {
            assert!(parse(&bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn lockdown_cli_apply_defaults_and_bounds_maintenance_minutes() {
        assert_eq!(
            parse(&["lockdown", "apply", "--kiosk-exe", "C:\\GGKiosk\\kiosk.exe"]).unwrap(),
            CliCommand::LockdownApply {
                kiosk_exe: "C:\\GGKiosk\\kiosk.exe".into(),
                maintenance_duration_s: 900,
            }
        );
        for (minutes, seconds) in [("5", 300u32), ("15", 900), ("60", 3600)] {
            assert_eq!(
                parse(&[
                    "lockdown",
                    "apply",
                    "--kiosk-exe",
                    "C:\\GGKiosk\\kiosk.exe",
                    "--maintenance-minutes",
                    minutes,
                ])
                .unwrap(),
                CliCommand::LockdownApply {
                    kiosk_exe: "C:\\GGKiosk\\kiosk.exe".into(),
                    maintenance_duration_s: seconds,
                }
            );
        }
        // Option order does not matter.
        assert_eq!(
            parse(&[
                "lockdown",
                "apply",
                "--maintenance-minutes",
                "20",
                "--kiosk-exe",
                "c:/Apps/Kiosk.EXE",
            ])
            .unwrap(),
            CliCommand::LockdownApply {
                kiosk_exe: "c:/Apps/Kiosk.EXE".into(),
                maintenance_duration_s: 1200,
            }
        );
    }

    #[test]
    fn existing_cli_commands_remain_strict_and_usage_lists_lockdown() {
        assert_eq!(parse(&["provision"]).unwrap(), CliCommand::Provision);
        assert_eq!(parse(&["status"]).unwrap(), CliCommand::Status);
        assert_eq!(parse(&["update-check"]).unwrap(), CliCommand::UpdateCheck);
        assert_eq!(parse(&["run"]).unwrap(), CliCommand::Run);
        assert_eq!(parse(&["console"]).unwrap(), CliCommand::Run);
        assert_eq!(parse(&["service"]).unwrap(), CliCommand::Service);
        assert_eq!(parse(&["install"]).unwrap(), CliCommand::Install);
        assert_eq!(parse(&["--install"]).unwrap(), CliCommand::Install);
        assert_eq!(parse(&["uninstall"]).unwrap(), CliCommand::Uninstall);
        assert_eq!(parse(&["help"]).unwrap(), CliCommand::Help);
        assert_eq!(parse(&["version"]).unwrap(), CliCommand::Version);
        assert!(parse(&["status", "extra"]).is_err());
        assert!(parse(&["run", "--flag"]).is_err());
        assert!(parse(&["nope"]).is_err());
        assert!(parse(&[]).is_err());
        for expected in [
            "lockdown status",
            "lockdown apply --kiosk-exe",
            "--maintenance-minutes",
            "lockdown remove",
            "lockdown end-maintenance",
        ] {
            assert!(USAGE.contains(expected), "USAGE missing {expected}");
        }
    }

    #[test]
    fn admin_cli_errors_are_actionable() {
        let permission = ggclient_ipc::IpcTransportError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Access is denied",
        ));
        assert!(map_admin_transport_error(permission).contains("permission denied"));
        let missing = ggclient_ipc::IpcTransportError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "No such file or directory",
        ));
        assert!(map_admin_transport_error(missing).contains("not running"));
        assert!(
            map_admin_transport_error(ggclient_ipc::IpcTransportError::Timeout)
                .contains("timed out")
        );
        assert_eq!(
            map_admin_ipc_error(&ggclient_ipc::IpcError::new(
                "unsupported_platform",
                "non-windows"
            )),
            "kiosk lockdown is only supported on Windows"
        );
        assert!(
            map_admin_ipc_error(&ggclient_ipc::IpcError::new("unsupported_edition", "Core"))
                .contains("Core")
        );
        assert!(
            map_admin_ipc_error(&ggclient_ipc::IpcError::new("lockdown_not_installed", "x"))
                .contains("not installed")
        );
        assert!(
            map_admin_ipc_error(&ggclient_ipc::IpcError::new("maintenance_active", "x"))
                .contains("end active maintenance")
        );
        assert!(
            map_admin_ipc_error(&ggclient_ipc::IpcError::new("no_active_maintenance", "x"))
                .contains("no maintenance window")
        );
    }
}
