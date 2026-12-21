use std::path::Path;

use async_trait::async_trait;

use crate::error::UpdateError;
use crate::semver::Version;
use crate::swap::{rollback_swap, swap_exe, SwapReceipt};

/// Restarts the running agent service after the executable swap. The concrete
/// implementation lives in `ggclient-platform-windows`.
#[async_trait]
pub trait ServiceRestarter: Send + Sync {
    async fn restart(&self) -> Result<(), String>;

    /// Optional detached handoff for hosts where the restarting process is
    /// itself the service being stopped (Windows SCM cannot report STOPPED
    /// while the service task awaits `sc query`). Returning `Some` transfers
    /// stop/poll/start and rollback ownership to a detached helper; `None`
    /// keeps the default in-process restart/rollback path.
    async fn handoff(&self, _receipt: &SwapReceipt) -> Option<Result<(), String>> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReceipt {
    pub swapped: bool,
    pub rolled_back: bool,
}

/// Swaps the staged executable into place and asks the service restarter to
/// restart the agent. If restarting fails, the previous executable is restored
/// and a restart is attempted again; failures are logged loudly at error level.
pub async fn apply_staged_update(
    staged_exe: &Path,
    current_exe: &Path,
    current_version: &Version,
    restarter: &dyn ServiceRestarter,
) -> Result<ApplyReceipt, UpdateError> {
    let receipt = swap_exe(current_exe, staged_exe, current_version)?;
    tracing::info!(
        event = "update.swapped",
        current_version = %current_version,
        old_exe = %receipt.old_exe.display(),
        "staged executable swapped into place"
    );
    if let Some(handoff_result) = restarter.handoff(&receipt).await {
        return match handoff_result {
            Ok(()) => Ok(ApplyReceipt {
                swapped: true,
                rolled_back: false,
            }),
            Err(handoff_err) => {
                tracing::error!(
                    event = "update.restart_handoff_failed",
                    error = %handoff_err,
                    "could not hand off restart to detached helper; rolling back executable"
                );
                match rollback_swap(&receipt) {
                    Ok(()) => tracing::error!(
                        event = "update.rolled_back",
                        error = %handoff_err,
                        "update rolled back to previous executable after restart handoff failure"
                    ),
                    Err(rollback_err) => tracing::error!(
                        event = "update.rollback_failed",
                        error = %handoff_err,
                        rollback_error = %rollback_err,
                        "restart handoff failed and executable rollback also failed; manual intervention required"
                    ),
                }
                Err(UpdateError::Restart(format!(
                    "restart handoff failed: {handoff_err}"
                )))
            }
        };
    }
    if let Err(restart_err) = restarter.restart().await {
        tracing::error!(
            event = "update.restart_failed",
            error = %restart_err,
            "agent restart failed after executable swap; attempting rollback and restart"
        );
        return match rollback_swap(&receipt) {
            Ok(()) => {
                match restarter.restart().await {
                    Ok(()) => tracing::error!(
                        event = "update.rolled_back",
                        error = %restart_err,
                        "update rolled back to previous executable after restart failure; previous version restarted; operator attention required"
                    ),
                    Err(second_err) => tracing::error!(
                        event = "update.rollback_restart_failed",
                        restart_error = %restart_err,
                        rollback_restart_error = %second_err,
                        "update rolled back to previous executable but restarting it also failed; operator intervention required"
                    ),
                }
                Err(UpdateError::Restart(format!(
                    "agent restart failed: {restart_err}; rolled back to previous version"
                )))
            }
            Err(rollback_err) => {
                tracing::error!(
                    event = "update.rollback_failed",
                    error = %restart_err,
                    rollback_error = %rollback_err,
                    "agent restart failed and executable rollback also failed; manual intervention required"
                );
                Err(UpdateError::Restart(format!(
                    "agent restart failed: {restart_err}; rollback failed: {rollback_err}"
                )))
            }
        };
    }
    Ok(ApplyReceipt {
        swapped: true,
        rolled_back: false,
    })
}
