//! Windows single-instance guard using a global named mutex
//! (`Global\GGClient.Agent`). WRITTEN FOR WINDOWS; NOT WINDOWS-TESTED.

use ggclient_agent_core::{CoreError, InstanceGuard, InstanceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;

pub const AGENT_MUTEX_NAME: &str = r"Global\GGClient.Agent";

struct MutexInstanceLock {
    handle: HANDLE,
}

// SAFETY: the mutex handle is owned exclusively by this guard and only closed
// on drop.
unsafe impl Send for MutexInstanceLock {}
unsafe impl Sync for MutexInstanceLock {}

impl Drop for MutexInstanceLock {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: handle came from CreateMutexW and is owned by this lock.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

impl InstanceLock for MutexInstanceLock {}

#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsInstanceGuard;

impl WindowsInstanceGuard {
    pub fn new() -> Self {
        Self
    }
}

impl InstanceGuard for WindowsInstanceGuard {
    fn acquire(&self) -> Result<Box<dyn InstanceLock>, CoreError> {
        let name: Vec<u16> = AGENT_MUTEX_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: name is a NUL-terminated UTF-16 string valid for the call.
        let handle = unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) }
            .map_err(|e| CoreError::Instance(format!("CreateMutexW failed: {e}")))?;
        // SAFETY: GetLastError has no preconditions and is thread-local.
        let last = unsafe { GetLastError() };
        if last == ERROR_ALREADY_EXISTS {
            // SAFETY: handle is valid but we do not own the mutex; close it.
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Err(CoreError::Instance(
                "another GGClient Agent instance holds the global mutex".into(),
            ));
        }
        Ok(Box::new(MutexInstanceLock { handle }))
    }
}
