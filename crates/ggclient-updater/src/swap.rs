use std::path::Path;

use crate::error::UpdateError;
use crate::semver::Version;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwapReceipt {
    pub current_exe: std::path::PathBuf,
    pub old_exe: std::path::PathBuf,
    pub staged_exe: std::path::PathBuf,
}

/// Portably swaps a verified staged executable into place. The current
/// executable is first renamed to `ggclient-agent.old-<current_version>` in the
/// same directory; if placing the staged executable fails, the old executable
/// is renamed back and an error is returned.
pub fn swap_exe(
    current_exe: &Path,
    staged_exe: &Path,
    current_version: &Version,
) -> Result<SwapReceipt, UpdateError> {
    swap_exe_with_rename(current_exe, staged_exe, current_version, |from, to| {
        std::fs::rename(from, to)
    })
}

/// Portable core of [`swap_exe`] with an injectable rename operation so tests
/// can exercise the rollback path on every platform.
pub(crate) fn swap_exe_with_rename<F>(
    current_exe: &Path,
    staged_exe: &Path,
    current_version: &Version,
    rename: F,
) -> Result<SwapReceipt, UpdateError>
where
    F: Fn(&Path, &Path) -> std::io::Result<()>,
{
    let parent = current_exe
        .parent()
        .ok_or_else(|| UpdateError::Swap("current executable has no parent directory".into()))?;
    let old_exe = parent.join(format!("ggclient-agent.old-{current_version}"));
    if !current_exe.is_file() {
        return Err(UpdateError::Swap(format!(
            "current executable is missing: {}",
            current_exe.display()
        )));
    }
    if !staged_exe.is_file() {
        return Err(UpdateError::Swap(format!(
            "staged executable is missing: {}",
            staged_exe.display()
        )));
    }
    if old_exe.exists() {
        std::fs::remove_file(&old_exe).map_err(|err| {
            UpdateError::Swap(format!(
                "cannot remove previous backup {}: {err}",
                old_exe.display()
            ))
        })?;
    }
    rename(current_exe, &old_exe).map_err(|err| {
        UpdateError::Swap(format!(
            "cannot move current executable to {}: {err}",
            old_exe.display()
        ))
    })?;
    if let Err(rename_err) = rename(staged_exe, current_exe) {
        return match rename(&old_exe, current_exe) {
            Ok(()) => Err(UpdateError::Swap(format!(
                "cannot place staged executable: {rename_err}; rolled back to previous executable"
            ))),
            Err(rollback_err) => Err(UpdateError::Swap(format!(
                "cannot place staged executable: {rename_err}; rollback also failed: {rollback_err}"
            ))),
        };
    }
    Ok(SwapReceipt {
        current_exe: current_exe.to_path_buf(),
        old_exe,
        staged_exe: staged_exe.to_path_buf(),
    })
}

/// Restores the previous executable after a post-swap restart failure, moving
/// the new executable back to its staged path when possible.
pub fn rollback_swap(receipt: &SwapReceipt) -> Result<(), UpdateError> {
    if receipt.current_exe.exists() {
        if receipt.staged_exe.exists() {
            std::fs::remove_file(&receipt.staged_exe).map_err(|err| {
                UpdateError::Swap(format!(
                    "cannot clear staged path {} during rollback: {err}",
                    receipt.staged_exe.display()
                ))
            })?;
        }
        if std::fs::rename(&receipt.current_exe, &receipt.staged_exe).is_err() {
            std::fs::remove_file(&receipt.current_exe).map_err(|err| {
                UpdateError::Swap(format!(
                    "cannot remove new executable during rollback: {err}"
                ))
            })?;
        }
    }
    std::fs::rename(&receipt.old_exe, &receipt.current_exe).map_err(|err| {
        UpdateError::Swap(format!(
            "cannot restore previous executable from {}: {err}",
            receipt.old_exe.display()
        ))
    })
}
