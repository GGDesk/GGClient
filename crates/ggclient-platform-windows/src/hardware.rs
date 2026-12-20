use gethostname::gethostname;
use serde_json::{json, Value};

/// Collects hardware/OS metadata sent in heartbeats as `hardware_info`.
/// Portable fields are always present; Windows-specific fields are cfg-gated.
pub fn hardware_info(agent_version: &str) -> Value {
    let hostname = gethostname().to_string_lossy().to_string();
    let processors = std::thread::available_parallelism()
        .map(|n| n.get() as u64)
        .unwrap_or(1);
    #[allow(unused_mut)]
    let mut info = json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "family": std::env::consts::FAMILY,
        "hostname": hostname,
        "processors": processors,
        "agent_version": agent_version,
    });

    #[cfg(windows)]
    {
        // WRITTEN-BUT-UNTESTED ON WINDOWS. Uses GetNativeSystemInfo for stable
        // page size, processor count and architecture fields.
        use windows::Win32::System::SystemInformation::{GetNativeSystemInfo, SYSTEM_INFO};
        let mut sysinfo = SYSTEM_INFO::default();
        // SAFETY: GetNativeSystemInfo initializes the provided SYSTEM_INFO.
        unsafe { GetNativeSystemInfo(&mut sysinfo) };
        let arch = match unsafe { sysinfo.Anonymous.Anonymous.wProcessorArchitecture } {
            windows::Win32::System::SystemInformation::PROCESSOR_ARCHITECTURE_AMD64 => "x86_64",
            windows::Win32::System::SystemInformation::PROCESSOR_ARCHITECTURE_ARM64 => "arm64",
            windows::Win32::System::SystemInformation::PROCESSOR_ARCHITECTURE_INTEL => "x86",
            _ => "unknown",
        };
        if let Some(obj) = info.as_object_mut() {
            obj.insert("windows_arch".into(), json!(arch));
            obj.insert("page_size".into(), json!(sysinfo.dwPageSize));
            obj.insert(
                "processor_count".into(),
                json!(sysinfo.dwNumberOfProcessors),
            );
        }
    }

    info
}
