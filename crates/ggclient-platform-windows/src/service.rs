//! Windows Service Control Manager glue and install/uninstall plumbing.
//! WRITTEN FOR WINDOWS AND NOT TESTED ON WINDOWS HERE.

use std::ffi::OsString;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_dispatcher;
use windows_service::{define_windows_service, service_manager};

use crate::PlatformError;

pub const SERVICE_NAME: &str = "GGClientAgent";
pub const SERVICE_DISPLAY_NAME: &str = "GGClient Agent";
const SERVICE_TYPE: ServiceType = ServiceType::OWN_PROCESS;

/// Cloneable stop signal raised by the SCM stop/shutdown control handler.
#[derive(Clone)]
pub struct ServiceStop {
    stopped: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}

impl ServiceStop {
    pub fn new() -> Self {
        Self {
            stopped: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(tokio::sync::Notify::new()),
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    pub fn trigger(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// Resolves once SCM has requested stop/shutdown.
    pub async fn wait(&self) {
        loop {
            if self.is_stopped() {
                return;
            }
            let notified = self.notify.notified();
            if self.is_stopped() {
                return;
            }
            notified.await;
        }
    }
}

impl Default for ServiceStop {
    fn default() -> Self {
        Self::new()
    }
}

type ServiceEntry = Box<dyn FnOnce(ServiceStop) -> Result<(), String> + Send + 'static>;

static ENTRY: OnceLock<Mutex<Option<ServiceEntry>>> = OnceLock::new();

fn status(state: ServiceState, controls: ServiceControlAccept) -> ServiceStatus {
    ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: state,
        controls_accepted: controls,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::from_secs(10),
        process_id: None,
    }
}

define_windows_service!(ffi_ggclient_service_main, ggclient_service_main);

fn ggclient_service_main(_arguments: Vec<OsString>) {
    let stop = ServiceStop::new();
    let stop_for_handler = stop.clone();
    let status_handle =
        match service_control_handler::register(SERVICE_NAME, move |control| match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                stop_for_handler.trigger();
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }) {
            Ok(handle) => handle,
            Err(err) => {
                tracing::error!(error = %err, "failed to register SCM control handler");
                return;
            }
        };

    let set = |state: ServiceState, controls: ServiceControlAccept| {
        if let Err(err) = status_handle.set_service_status(status(state, controls)) {
            tracing::error!(error = %err, ?state, "failed to report service status");
        }
    };

    set(ServiceState::StartPending, ServiceControlAccept::empty());
    let entry = ENTRY
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());

    if let Some(entry) = entry {
        set(
            ServiceState::Running,
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        );
        if let Err(err) = entry(stop) {
            tracing::error!(error = %err, "service agent exited with error");
        }
    } else {
        tracing::error!("service entry point was not registered");
    }
    set(ServiceState::StopPending, ServiceControlAccept::empty());
    set(ServiceState::Stopped, ServiceControlAccept::empty());
}

/// Runs the agent as a Windows Service. The closure is invoked by the SCM
/// dispatcher thread and is responsible for creating its own Tokio runtime.
/// The closure receives a [`ServiceStop`] signal raised by SCM controls.
pub fn run_as_service<F>(entry: F) -> Result<(), PlatformError>
where
    F: FnOnce(ServiceStop) -> Result<(), String> + Send + 'static,
{
    let slot = ENTRY.get_or_init(|| Mutex::new(None));
    *slot
        .lock()
        .map_err(|_| PlatformError::Message("service entry lock poisoned".into()))? =
        Some(Box::new(entry));
    service_dispatcher::start(SERVICE_NAME, ffi_ggclient_service_main)
        .map_err(|err| PlatformError::Message(format!("service dispatcher failed: {err}")))
}

fn run_sc(args: &[&str]) -> Result<(), PlatformError> {
    let output = std::process::Command::new("sc.exe")
        .args(args)
        .output()
        .map_err(PlatformError::Io)?;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        return Err(PlatformError::Message(format!(
            "sc.exe {} exited with {}: {}",
            args.join(" "),
            output.status,
            detail
        )));
    }
    Ok(())
}

/// SCM recovery configuration installed with the service: restart on failure
/// with 5s then 10s then 30s delays, resetting the failure count daily.
pub const SERVICE_RECOVERY_ACTIONS: &str = "restart/5000/restart/10000/restart/30000";

/// Registers `ggclient-agent.exe service` with SCM (`start= auto`) and
/// configures automatic recovery so the kiosk guard restarts after a crash.
/// Re-running on an existing service updates its binary path and settings, so
/// upgrades and installer re-runs are idempotent.
pub fn install_service(binary_path: &Path) -> Result<(), PlatformError> {
    // Best effort on upgrades: stop an existing running service before
    // reconfiguring it (a fresh install fails this call harmlessly).
    let _ = run_sc(&["stop", SERVICE_NAME]);
    let bin_path = format!("\"{}\" service", binary_path.display());
    if let Err(create_err) = run_sc(&[
        "create",
        SERVICE_NAME,
        "binPath=",
        &bin_path,
        "start=",
        "auto",
        "DisplayName=",
        SERVICE_DISPLAY_NAME,
    ]) {
        // `sc.exe create` fails when the service already exists (upgrade or
        // reinstall). Update the existing registration instead.
        if let Err(update_err) = run_sc(&[
            "config",
            SERVICE_NAME,
            "binPath=",
            &bin_path,
            "start=",
            "auto",
            "DisplayName=",
            SERVICE_DISPLAY_NAME,
        ]) {
            return Err(PlatformError::Message(format!(
                "failed to create or update {SERVICE_NAME}: create: {create_err}; update: {update_err}"
            )));
        }
    }
    run_sc(&[
        "failure",
        SERVICE_NAME,
        "reset=",
        "86400",
        "actions=",
        SERVICE_RECOVERY_ACTIONS,
    ])?;
    run_sc(&["failureflag", SERVICE_NAME, "1"])?;
    Ok(())
}

/// Stops (best effort) and deletes the service registration.
pub fn uninstall_service() -> Result<(), PlatformError> {
    let _ = run_sc(&["stop", SERVICE_NAME]);
    run_sc(&["delete", SERVICE_NAME])
}

// Compile-time checks for the types used by install/uninstall plumbing.
#[allow(dead_code)]
fn _type_checks(
    access: service_manager::ServiceManagerAccess,
) -> service_manager::ServiceManagerAccess {
    access
}
