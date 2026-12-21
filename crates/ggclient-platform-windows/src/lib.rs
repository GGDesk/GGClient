//! Windows platform integration for GGClient Agent.
//!
//! Portable pieces (SID/ACE ACL planning, hardware info shape, error types)
//! compile on Linux. Windows-only implementations (DPAPI, state-directory ACL
//! hardening, SCM, named-pipe DACL) live behind `cfg(windows)` and are
//! written-but-untested on this Linux host until run on Windows CI or a real
//! Windows machine.

use serde_json::{json, Value};

pub mod acl;
pub mod hardware;
pub mod lockdown;
pub mod protector;
pub mod restart;

#[cfg(windows)]
pub mod instance;
#[cfg(windows)]
pub mod lockdown_windows;
#[cfg(windows)]
pub mod service;

pub use acl::{harden_directory_acl, AclError};
pub use hardware::hardware_info;
pub use lockdown::UnsupportedLockdownController;
#[cfg(windows)]
pub use lockdown_windows::WindowsLockdownController;
pub use protector::DpapiProtector;
pub use restart::{
    parse_sc_query_state, restart_agent_service, run_restart_helper, PlatformServiceRestarter,
    RESTART_POLL_INTERVAL, RESTART_STOP_TIMEOUT, SC_STATE_RUNNING, SC_STATE_STOPPED,
};

#[cfg(windows)]
pub use instance::WindowsInstanceGuard;
#[cfg(windows)]
pub use service::{
    install_service, run_as_service, uninstall_service, ServiceStop, SERVICE_DISPLAY_NAME,
    SERVICE_NAME,
};

#[derive(Debug, thiserror::Error)]
pub enum PlatformError {
    #[error("platform error: {0}")]
    Message(String),
    #[error("operation is only supported on Windows: {0}")]
    Unsupported(&'static str),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[cfg(not(windows))]
pub fn install_service(_binary_path: &std::path::Path) -> Result<(), PlatformError> {
    Err(PlatformError::Unsupported("install_service"))
}

#[cfg(not(windows))]
pub fn uninstall_service() -> Result<(), PlatformError> {
    Err(PlatformError::Unsupported("uninstall_service"))
}

/// Portable stub describing the expected hardware_info shape for docs/tests.
pub fn portable_shape_example() -> Value {
    json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "agent_version": env!("CARGO_PKG_VERSION"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_info_has_portable_fields() {
        let info = hardware_info("0.1.0-test");
        assert_eq!(info["os"], std::env::consts::OS);
        assert_eq!(info["arch"], std::env::consts::ARCH);
        assert_eq!(info["agent_version"], "0.1.0-test");
        assert!(info.get("hostname").is_some());
        assert!(info["processors"].as_u64().unwrap_or(0) >= 1);
    }

    #[test]
    fn non_windows_service_install_is_explicitly_unsupported() {
        #[cfg(not(windows))]
        {
            assert!(matches!(
                install_service(std::path::Path::new("C:\\x.exe")),
                Err(PlatformError::Unsupported("install_service"))
            ));
            assert!(matches!(
                uninstall_service(),
                Err(PlatformError::Unsupported("uninstall_service"))
            ));
        }
    }
}
