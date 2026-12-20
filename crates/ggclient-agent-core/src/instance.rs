use std::path::{Path, PathBuf};

use fs2::FileExt;

use crate::error::CoreError;

/// Held lock, released on drop.
pub trait InstanceLock: Send + Sync {}

/// Abstraction over the platform single-instance primitive. The Windows
/// implementation uses `Global\GGClient.Agent`; Linux dev/tests use an
/// advisory file lock in the state directory.
pub trait InstanceGuard: Send + Sync {
    fn acquire(&self) -> Result<Box<dyn InstanceLock>, CoreError>;
}

struct FileInstanceLock {
    _file: std::fs::File,
}

impl InstanceLock for FileInstanceLock {}

/// Development/test single-instance guard backed by `flock` on
/// `<state_dir>/agent.lock`. Never the production Windows mechanism.
#[derive(Debug, Clone)]
pub struct DevFileInstanceGuard {
    lock_path: PathBuf,
}

impl DevFileInstanceGuard {
    pub fn new(state_dir: impl AsRef<Path>) -> Self {
        Self {
            lock_path: state_dir.as_ref().join("agent.lock"),
        }
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }
}

impl InstanceGuard for DevFileInstanceGuard {
    fn acquire(&self) -> Result<Box<dyn InstanceLock>, CoreError> {
        if let Some(parent) = self.lock_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|err| {
                    CoreError::Instance(format!("cannot create state directory: {err}"))
                })?;
            }
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&self.lock_path)
            .map_err(|err| CoreError::Instance(format!("cannot open lock file: {err}")))?;
        match file.try_lock_exclusive() {
            Ok(()) => Ok(Box::new(FileInstanceLock { _file: file })),
            Err(err) => Err(CoreError::Instance(format!(
                "another GGClient Agent instance holds the state lock: {err}"
            ))),
        }
    }
}
