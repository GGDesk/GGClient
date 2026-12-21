//! Windows lockdown implementation (Assigned Access Shell Launcher CSP,
//! Keyboard Filter WEKF, local kiosk account + LSA default password, Winlogon
//! autologon and WTS session control).
//!
//! WRITTEN FOR WINDOWS; compile-checked with `x86_64-pc-windows-gnu` only.
//! Not executed on a native Windows host in this repository's test suite.

use std::ffi::c_void;
use std::ptr;
use std::time::Duration;

use async_trait::async_trait;
use ggclient_agent_core::{
    ApplyLockdownOutcome, ApplyLockdownSpec, DetectionReport, LockdownController, LockdownError,
    RemoveLockdownOutcome,
};
use tokio::process::Command;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL};
use windows::Win32::NetworkManagement::NetManagement::{
    NetUserAdd, NetUserSetInfo, UF_DONT_EXPIRE_PASSWD, UF_SCRIPT, USER_ACCOUNT_FLAGS, USER_INFO_1,
    USER_INFO_1003, USER_INFO_1005, USER_INFO_1008, USER_PRIV_USER,
};
use windows::Win32::Security::Authentication::Identity::{
    LsaClose, LsaNtStatusToWinError, LsaOpenPolicy, LsaStorePrivateData, LSA_HANDLE,
    LSA_OBJECT_ATTRIBUTES, LSA_UNICODE_STRING, POLICY_CREATE_SECRET, POLICY_VIEW_LOCAL_INFORMATION,
};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_ALG_HANDLE, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupAccountNameW, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, PSID,
    SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME, SID_NAME_USE, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_OPEN_CREATE_OPTIONS, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::System::RemoteDesktop::{
    WTSActive, WTSConnected, WTSDisconnected, WTSEnumerateSessionsW, WTSFreeMemory,
    WTSLogoffSession, WTSQuerySessionInformationW, WTSUserName, WTS_CONNECTSTATE_CLASS,
    WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW,
};
use windows::Win32::System::Shutdown::{
    InitiateSystemShutdownExW, SHTDN_REASON_FLAG_PLANNED, SHTDN_REASON_MAJOR_APPLICATION,
    SHTDN_REASON_MINOR_MAINTENANCE, SHUTDOWN_REASON,
};
use windows::Win32::System::SystemInformation::{ComputerNameNetBIOS, GetComputerNameExW};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::lockdown::{
    build_feature_state_script, build_keyboard_filter_feature_script, build_policy_restore_script,
    build_policy_snapshot_script, build_wekf_apply_script, build_wekf_restore_script,
    build_wekf_snapshot_script, parse_feature_state, parse_wekf_snapshot_output,
    powershell_encoded_invocation, shell_launcher_apply_script, shell_launcher_remove_script,
    validate_edition, validate_kiosk_exe, KeyboardFilterSnapshot, PolicySnapshot,
    RegistryValueSnapshot, KIOSK_USER, KIOSK_WEKF_PREDEFINED_KEYS, POLICY_REGISTRY_TARGETS,
    WEKF_UNAVAILABLE_MARKER,
};

const POWERSHELL_TIMEOUT: Duration = Duration::from_secs(120);
const WINLOGON_KEY: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon";
const CURRENT_VERSION_KEY: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_without_nul(value: &str) -> Vec<u16> {
    value.encode_utf16().collect()
}

fn string_from_wide(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

unsafe fn string_from_pwstr(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
}

fn zeroize_u16(buffer: &mut [u16]) {
    for unit in buffer.iter_mut() {
        unsafe { ptr::write_volatile(unit, 0) };
    }
}

fn zeroize_bytes(buffer: &mut [u8]) {
    for byte in buffer.iter_mut() {
        unsafe { ptr::write_volatile(byte, 0) };
    }
}

fn sanitize(output: &str) -> String {
    let first_line = output.lines().next().unwrap_or("").trim();
    let cleaned: String = first_line
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    cleaned
}

async fn run_powershell(script: &str) -> Result<String, LockdownError> {
    let invocation = powershell_encoded_invocation(script);
    let mut command = Command::new(&invocation.program);
    command
        .args(&invocation.args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = command
        .spawn()
        .map_err(|_| LockdownError::Message("failed to start PowerShell".into()))?;
    let output = tokio::time::timeout(POWERSHELL_TIMEOUT, child.wait_with_output())
        .await
        .map_err(|_| LockdownError::Message("PowerShell operation timed out".into()))?
        .map_err(|_| LockdownError::Message("PowerShell process failed".into()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        let code = output.status.code().unwrap_or(-1);
        let detail = sanitize(&stderr);
        let detail = if detail.is_empty() {
            sanitize(&stdout)
        } else {
            detail
        };
        return Err(LockdownError::Message(format!(
            "PowerShell exited with code {code}: {detail}"
        )));
    }
    Ok(stdout)
}

fn registry_open(
    subkey: &str,
    access: windows::Win32::System::Registry::REG_SAM_FLAGS,
) -> Result<HKEY, LockdownError> {
    let path = wide(subkey);
    let mut key = HKEY::default();
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR::from_raw(path.as_ptr()),
            0,
            access,
            &mut key,
        )
    };
    if rc.0 != 0 {
        return Err(LockdownError::Message(format!(
            "failed to open registry key (error {})",
            rc.0
        )));
    }
    Ok(key)
}

fn read_edition_id() -> Result<String, LockdownError> {
    let key = registry_open(CURRENT_VERSION_KEY, KEY_READ)?;
    let name = wide("EditionID");
    let result = (|| {
        let mut kind = REG_VALUE_TYPE::default();
        let mut size = 0u32;
        let rc = unsafe {
            RegQueryValueExW(
                key,
                PCWSTR::from_raw(name.as_ptr()),
                None,
                Some(&mut kind),
                None,
                Some(&mut size),
            )
        };
        if rc.0 != 0 || size == 0 {
            return Err(LockdownError::Message(
                "failed to read Windows edition id".into(),
            ));
        }
        let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
        let mut size2 = size;
        let rc = unsafe {
            RegQueryValueExW(
                key,
                PCWSTR::from_raw(name.as_ptr()),
                None,
                Some(&mut kind),
                Some(buffer.as_mut_ptr() as *mut u8),
                Some(&mut size2),
            )
        };
        if rc.0 != 0 {
            return Err(LockdownError::Message(
                "failed to read Windows edition id".into(),
            ));
        }
        Ok(string_from_wide(&buffer))
    })();
    unsafe {
        let _ = RegCloseKey(key);
    }
    result
}

fn set_registry_string(key: &str, name: &str, value: &str) -> Result<(), LockdownError> {
    let key_wide = wide(key);
    let mut handle = HKEY::default();
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR::from_raw(key_wide.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPEN_CREATE_OPTIONS(0),
            KEY_SET_VALUE | KEY_READ,
            None,
            &mut handle,
            None,
        )
    };
    if rc.0 != 0 {
        return Err(LockdownError::Message(format!(
            "failed to open registry key for write (error {})",
            rc.0
        )));
    }
    let name_wide = wide(name);
    let value_wide = wide(value);
    let bytes = unsafe {
        std::slice::from_raw_parts(
            value_wide.as_ptr() as *const u8,
            value_wide.len() * std::mem::size_of::<u16>(),
        )
    };
    let rc = unsafe {
        RegSetValueExW(
            handle,
            PCWSTR::from_raw(name_wide.as_ptr()),
            0,
            REG_SZ,
            Some(bytes),
        )
    };
    unsafe {
        let _ = RegCloseKey(handle);
    }
    if rc.0 != 0 {
        return Err(LockdownError::Message(format!(
            "failed to write registry value (error {})",
            rc.0
        )));
    }
    Ok(())
}

fn machine_name() -> Result<String, LockdownError> {
    let mut buffer = vec![0u16; 256];
    let mut size = buffer.len() as u32;
    unsafe {
        GetComputerNameExW(
            ComputerNameNetBIOS,
            PWSTR::from_raw(buffer.as_mut_ptr()),
            &mut size,
        )
        .map_err(|_| LockdownError::Message("failed to read computer name".into()))?;
    }
    Ok(string_from_wide(&buffer))
}

fn set_winlogon_value(name: &str, value: &str) -> Result<(), LockdownError> {
    set_registry_string(WINLOGON_KEY, name, value)
}

fn configure_autologon(enabled: bool) -> Result<(), LockdownError> {
    set_winlogon_value("AutoAdminLogon", if enabled { "1" } else { "0" })?;
    if enabled {
        set_winlogon_value("DefaultUserName", KIOSK_USER)?;
        let domain = machine_name()?;
        set_winlogon_value("DefaultDomainName", &domain)?;
    }
    Ok(())
}

fn generate_kiosk_password() -> Result<String, LockdownError> {
    let mut random = [0u8; 32];
    let status = unsafe {
        BCryptGenRandom(
            BCRYPT_ALG_HANDLE(ptr::null_mut()),
            &mut random,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status.0 < 0 {
        return Err(LockdownError::Message(
            "failed to generate kiosk account password".into(),
        ));
    }
    const UPPER: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
    const LOWER: &[u8] = b"abcdefghijkmnopqrstuvwxyz";
    const DIGIT: &[u8] = b"23456789";
    const SYMBOL: &[u8] = b"!@#%^*-_";
    let mut password = String::with_capacity(28);
    // Guarantee every local-password complexity class, then random suffix.
    for (index, class) in [UPPER, LOWER, DIGIT, SYMBOL].iter().enumerate() {
        let pick = random[index] as usize % class.len();
        password.push(class[pick] as char);
    }
    let all = [&UPPER[..], &LOWER[..], &DIGIT[..], &SYMBOL[..]].concat();
    for byte in &random[4..] {
        password.push(all[*byte as usize % all.len()] as char);
    }
    zeroize_bytes(&mut random);
    Ok(password)
}

fn ensure_kiosk_account() -> Result<Vec<String>, LockdownError> {
    let username = wide(KIOSK_USER);
    let flags = USER_ACCOUNT_FLAGS(UF_SCRIPT.0 | UF_DONT_EXPIRE_PASSWD.0);
    let mut password = generate_kiosk_password()?;
    let mut password_wide = wide(&password);
    let result = (|| {
        // Store the LSA DefaultPassword secret used by Winlogon autologon.
        store_lsa_secret(&password)?;
        let mut info = USER_INFO_1 {
            usri1_name: PWSTR::from_raw(username.as_ptr() as *mut u16),
            usri1_password: PWSTR::from_raw(password_wide.as_mut_ptr()),
            usri1_password_age: 0,
            usri1_priv: USER_PRIV_USER,
            usri1_home_dir: PWSTR::null(),
            usri1_comment: PWSTR::null(),
            usri1_flags: flags,
            usri1_script_path: PWSTR::null(),
        };
        let mut param_err = 0u32;
        let status = unsafe {
            NetUserAdd(
                PCWSTR::null(),
                1,
                &mut info as *const USER_INFO_1 as *const u8,
                Some(&mut param_err),
            )
        };
        let action = if status == 0 {
            "created_kiosk_account".to_string()
        } else if status == 2224 {
            // Existing account: normal user, known password, not disabled.
            let priv_info = USER_INFO_1005 {
                usri1005_priv: USER_PRIV_USER,
            };
            let status = unsafe {
                NetUserSetInfo(
                    PCWSTR::null(),
                    PCWSTR::from_raw(username.as_ptr()),
                    1005,
                    &priv_info as *const USER_INFO_1005 as *const u8,
                    None,
                )
            };
            if status != 0 {
                return Err(LockdownError::Message(format!(
                    "failed to normalize kiosk account privileges (error {status})"
                )));
            }
            let pass_info = USER_INFO_1003 {
                usri1003_password: PWSTR::from_raw(password_wide.as_mut_ptr()),
            };
            let status = unsafe {
                NetUserSetInfo(
                    PCWSTR::null(),
                    PCWSTR::from_raw(username.as_ptr()),
                    1003,
                    &pass_info as *const USER_INFO_1003 as *const u8,
                    None,
                )
            };
            if status != 0 {
                return Err(LockdownError::Message(format!(
                    "failed to set kiosk account password (error {status})"
                )));
            }
            let flags_info = USER_INFO_1008 {
                usri1008_flags: flags,
            };
            let status = unsafe {
                NetUserSetInfo(
                    PCWSTR::null(),
                    PCWSTR::from_raw(username.as_ptr()),
                    1008,
                    &flags_info as *const USER_INFO_1008 as *const u8,
                    None,
                )
            };
            if status != 0 {
                return Err(LockdownError::Message(format!(
                    "failed to update kiosk account flags (error {status})"
                )));
            }
            "updated_kiosk_account".to_string()
        } else {
            return Err(LockdownError::Message(format!(
                "failed to create kiosk account (error {status})"
            )));
        };
        Ok(vec![action])
    })();
    zeroize_u16(&mut password_wide);
    unsafe {
        for byte in password.as_bytes_mut() {
            ptr::write_volatile(byte, 0);
        }
    }
    password.clear();
    result
}

fn lookup_kiosk_sid() -> Result<String, LockdownError> {
    let account = wide(KIOSK_USER);
    let mut sid_buffer = vec![0u8; 256];
    let mut sid_size = sid_buffer.len() as u32;
    let mut domain_buffer = vec![0u16; 256];
    let mut domain_size = domain_buffer.len() as u32;
    let mut sid_type = SID_NAME_USE::default();
    unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            PCWSTR::from_raw(account.as_ptr()),
            PSID(sid_buffer.as_mut_ptr() as *mut c_void),
            &mut sid_size,
            PWSTR::from_raw(domain_buffer.as_mut_ptr()),
            &mut domain_size,
            &mut sid_type,
        )
        .map_err(|_| LockdownError::Message("failed to look up kiosk account SID".into()))?;
    }
    let mut sid_string = PWSTR::null();
    unsafe {
        ConvertSidToStringSidW(
            PSID(sid_buffer.as_mut_ptr() as *mut c_void),
            &mut sid_string,
        )
        .map_err(|_| LockdownError::Message("failed to convert kiosk SID".into()))?;
    }
    let sid = unsafe { string_from_pwstr(sid_string.as_ptr()) };
    unsafe {
        let _ = windows::Win32::Foundation::LocalFree(HLOCAL(sid_string.as_ptr() as *mut c_void));
    }
    if sid.is_empty() {
        return Err(LockdownError::Message(
            "kiosk account SID lookup returned empty".into(),
        ));
    }
    Ok(sid)
}

fn lsa_open_policy() -> Result<LSA_HANDLE, LockdownError> {
    let attributes = LSA_OBJECT_ATTRIBUTES::default();
    let mut handle = LSA_HANDLE::default();
    let access = (POLICY_CREATE_SECRET | POLICY_VIEW_LOCAL_INFORMATION) as u32;
    let status = unsafe { LsaOpenPolicy(None, &attributes, access, &mut handle) };
    if status.0 < 0 {
        let code = unsafe { LsaNtStatusToWinError(status) };
        return Err(LockdownError::Message(format!(
            "failed to open LSA policy (error {code})"
        )));
    }
    Ok(handle)
}

fn store_lsa_secret(password: &str) -> Result<(), LockdownError> {
    let handle = lsa_open_policy()?;
    let mut key_wide = wide_without_nul("DefaultPassword");
    let mut secret_wide = wide_without_nul(password);
    let key = LSA_UNICODE_STRING {
        Length: (key_wide.len() * 2) as u16,
        MaximumLength: ((key_wide.len() + 1) * 2) as u16,
        Buffer: PWSTR::from_raw(key_wide.as_mut_ptr()),
    };
    let secret = LSA_UNICODE_STRING {
        Length: (secret_wide.len() * 2) as u16,
        MaximumLength: ((secret_wide.len() + 1) * 2) as u16,
        Buffer: PWSTR::from_raw(secret_wide.as_mut_ptr()),
    };
    let status = unsafe { LsaStorePrivateData(handle, &key, Some(&secret)) };
    unsafe {
        let _ = LsaClose(handle);
    }
    zeroize_u16(&mut key_wide);
    zeroize_u16(&mut secret_wide);
    if status.0 < 0 {
        let code = unsafe { LsaNtStatusToWinError(status) };
        return Err(LockdownError::Message(format!(
            "failed to store kiosk default password secret (error {code})"
        )));
    }
    Ok(())
}

fn clear_lsa_secret() -> Result<(), LockdownError> {
    let handle = lsa_open_policy()?;
    let mut key_wide = wide_without_nul("DefaultPassword");
    let key = LSA_UNICODE_STRING {
        Length: (key_wide.len() * 2) as u16,
        MaximumLength: ((key_wide.len() + 1) * 2) as u16,
        Buffer: PWSTR::from_raw(key_wide.as_mut_ptr()),
    };
    let status = unsafe { LsaStorePrivateData(handle, &key, None) };
    unsafe {
        let _ = LsaClose(handle);
    }
    zeroize_u16(&mut key_wide);
    let code = unsafe { LsaNtStatusToWinError(status) };
    // STATUS_OBJECT_NAME_NOT_FOUND (2) means no secret existed.
    if status.0 < 0 && code != 2 {
        return Err(LockdownError::Message(format!(
            "failed to clear kiosk default password secret (error {code})"
        )));
    }
    Ok(())
}

async fn snapshot_policy_registry_async() -> Result<String, LockdownError> {
    let script = build_policy_snapshot_script(POLICY_REGISTRY_TARGETS);
    let output = run_powershell(&script).await?;
    let trimmed = output.trim();
    let entries: Vec<RegistryValueSnapshot> = if trimmed.is_empty() {
        Vec::new()
    } else {
        serde_json::from_str(trimmed).map_err(|_| {
            LockdownError::Message("failed to parse policy registry snapshot".into())
        })?
    };
    let snapshot = PolicySnapshot {
        version: PolicySnapshot::VERSION,
        entries,
    };
    snapshot.to_json().map_err(LockdownError::Message)
}

fn session_usernames() -> Result<Vec<(u32, String, WTS_CONNECTSTATE_CLASS)>, LockdownError> {
    let mut info: *mut WTS_SESSION_INFOW = ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut info, &mut count)
            .map_err(|_| LockdownError::Message("failed to enumerate Windows sessions".into()))?;
    }
    let mut sessions = Vec::new();
    unsafe {
        if !info.is_null() {
            let slice = std::slice::from_raw_parts(info, count as usize);
            for session in slice {
                let session_id = session.SessionId;
                let state = session.State;
                let mut buffer = PWSTR::null();
                let mut bytes = 0u32;
                let username = if WTSQuerySessionInformationW(
                    WTS_CURRENT_SERVER_HANDLE,
                    session_id,
                    WTSUserName,
                    &mut buffer,
                    &mut bytes,
                )
                .is_ok()
                {
                    let name = string_from_pwstr(buffer.as_ptr());
                    WTSFreeMemory(buffer.as_ptr() as *mut c_void);
                    name
                } else {
                    String::new()
                };
                sessions.push((session_id, username, state));
            }
            WTSFreeMemory(info as *mut c_void);
        }
    }
    Ok(sessions)
}

fn logoff_sessions(logoff_kiosk: bool) -> Result<u32, LockdownError> {
    let sessions = session_usernames()?;
    let mut logged_off = 0u32;
    for (session_id, username, state) in sessions {
        if session_id == 0 || username.is_empty() {
            continue;
        }
        let is_kiosk = username.eq_ignore_ascii_case(KIOSK_USER);
        if logoff_kiosk != is_kiosk {
            continue;
        }
        if !(state == WTSActive || state == WTSConnected || state == WTSDisconnected) {
            continue;
        }
        if unsafe { WTSLogoffSession(WTS_CURRENT_SERVER_HANDLE, session_id, false) }.is_ok() {
            logged_off += 1;
        }
    }
    Ok(logged_off)
}

fn enable_shutdown_privilege() -> Result<(), LockdownError> {
    let mut token = HANDLE::default();
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
        .map_err(|_| LockdownError::Message("failed to open process token".into()))?;
    }
    let result = (|| {
        let mut luid = windows::Win32::Foundation::LUID::default();
        unsafe {
            LookupPrivilegeValueW(PCWSTR::null(), SE_SHUTDOWN_NAME, &mut luid).map_err(|_| {
                LockdownError::Message("failed to look up shutdown privilege".into())
            })?;
        }
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        unsafe {
            AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None).map_err(
                |_| LockdownError::Message("failed to enable shutdown privilege".into()),
            )?;
        }
        Ok(())
    })();
    unsafe {
        let _ = CloseHandle(token);
    }
    result
}

fn schedule_reboot() -> Result<(), LockdownError> {
    enable_shutdown_privilege()?;
    let message = wide("GGDesk maintenance window ended. Restarting kiosk.");
    let reason = SHUTDOWN_REASON(
        SHTDN_REASON_FLAG_PLANNED.0
            | SHTDN_REASON_MAJOR_APPLICATION.0
            | SHTDN_REASON_MINOR_MAINTENANCE.0,
    );
    unsafe {
        InitiateSystemShutdownExW(
            PCWSTR::null(),
            PCWSTR::from_raw(message.as_ptr()),
            0,
            true,
            true,
            reason,
        )
        .map_err(|_| LockdownError::Message("failed to schedule system reboot".into()))?;
    }
    Ok(())
}

/// Real Windows lockdown controller.
pub struct WindowsLockdownController;

impl WindowsLockdownController {
    async fn keyboard_filter_enabled(&self) -> Option<bool> {
        match run_powershell(&build_feature_state_script()).await {
            Ok(output) => parse_feature_state(&output),
            Err(_) => None,
        }
    }
}

#[async_trait]
impl LockdownController for WindowsLockdownController {
    async fn apply(&self, spec: &ApplyLockdownSpec) -> Result<ApplyLockdownOutcome, LockdownError> {
        validate_kiosk_exe(&spec.kiosk_exe)
            .map_err(|message| LockdownError::InvalidKioskExe(message))?;
        let edition = read_edition_id()?;
        validate_edition(&edition).map_err(|message| LockdownError::UnsupportedEdition(message))?;
        let mut actions = Vec::new();
        let mut reboot_required = false;

        actions.push("validated_windows_edition".to_string());
        actions.extend(ensure_kiosk_account()?);
        let sid = lookup_kiosk_sid()?;
        actions.push("resolved_kiosk_sid".to_string());

        let policy_snapshot_json = snapshot_policy_registry_async().await?;
        actions.push("snapshotted_policy_registry".to_string());

        // Enable Client-KeyboardFilter (may require a reboot before WEKF WMI
        // classes exist).
        let feature_output = run_powershell(&build_keyboard_filter_feature_script()).await?;
        let feature_pending = feature_output.contains("enabled_reboot_required");
        if feature_pending {
            reboot_required = true;
            actions.push("enabled_keyboard_filter_feature".to_string());
        } else if feature_output.contains("already_enabled") {
            actions.push("keyboard_filter_feature_present".to_string());
        }

        let snapshot_output = run_powershell(&build_wekf_snapshot_script()).await?;
        let parsed_snapshot = parse_wekf_snapshot_output(&snapshot_output);
        let mut keyboard_filter_pending = parsed_snapshot.is_none();
        let keyboard_filter_snapshot = parsed_snapshot.unwrap_or_else(|| KeyboardFilterSnapshot {
            filter_enabled: None,
            predefined: Vec::new(),
            custom: Vec::new(),
        });
        if keyboard_filter_pending {
            actions.push("keyboard_filter_pending_reboot".to_string());
        }
        if !reboot_required {
            let apply_output =
                run_powershell(&build_wekf_apply_script(KIOSK_WEKF_PREDEFINED_KEYS)).await?;
            if apply_output.contains(WEKF_UNAVAILABLE_MARKER) {
                keyboard_filter_pending = true;
                reboot_required = true;
                actions.push("keyboard_filter_pending_reboot".to_string());
            } else {
                keyboard_filter_pending = false;
                actions.push("configured_keyboard_filter".to_string());
            }
        }
        let keyboard_filter_snapshot_json = keyboard_filter_snapshot
            .to_json()
            .map_err(LockdownError::Message)?;

        let apply_script =
            shell_launcher_apply_script(&spec.kiosk_exe).map_err(LockdownError::InvalidKioskExe)?;
        run_powershell(&apply_script).await?;
        actions.push("applied_shell_launcher".to_string());

        configure_autologon(true)?;
        actions.push("configured_autologon".to_string());

        let state = if reboot_required {
            "needs_reboot"
        } else {
            "installed"
        };
        Ok(ApplyLockdownOutcome {
            state: state.to_string(),
            reboot_required,
            kiosk_user: KIOSK_USER.to_string(),
            kiosk_sid: sid,
            actions,
            policy_snapshot_json: Some(policy_snapshot_json),
            keyboard_filter_snapshot_json: Some(keyboard_filter_snapshot_json),
            keyboard_filter_pending,
        })
    }

    async fn remove(
        &self,
        policy_snapshot_json: Option<&str>,
        keyboard_filter_snapshot_json: Option<&str>,
    ) -> Result<RemoveLockdownOutcome, LockdownError> {
        let mut actions = Vec::new();
        run_powershell(&shell_launcher_remove_script()).await?;
        actions.push("removed_shell_launcher".to_string());

        if let Some(raw) = policy_snapshot_json {
            let snapshot = PolicySnapshot::from_json(raw).map_err(LockdownError::Message)?;
            let script =
                build_policy_restore_script(&snapshot.to_json().map_err(LockdownError::Message)?);
            run_powershell(&script).await?;
            actions.push("restored_policy_registry".to_string());
        }

        let snapshot = keyboard_filter_snapshot_json
            .and_then(|raw| KeyboardFilterSnapshot::from_json(raw).ok())
            .unwrap_or(KeyboardFilterSnapshot {
                filter_enabled: Some(false),
                predefined: Vec::new(),
                custom: Vec::new(),
            });
        let restore_script =
            build_wekf_restore_script(&snapshot.to_json().map_err(LockdownError::Message)?);
        match run_powershell(&restore_script).await {
            Ok(output) if !output.contains(WEKF_UNAVAILABLE_MARKER) => {
                actions.push("restored_keyboard_filter".to_string());
            }
            Ok(_) => actions.push("keyboard_filter_unavailable".to_string()),
            Err(err) => {
                tracing::warn!(error = %err, "keyboard filter restore skipped");
                actions.push("keyboard_filter_restore_failed".to_string());
            }
        }

        configure_autologon(false)?;
        actions.push("disabled_autologon".to_string());
        clear_lsa_secret()?;
        actions.push("cleared_default_password_secret".to_string());

        Ok(RemoveLockdownOutcome {
            actions,
            reboot_required: true,
        })
    }

    async fn enter_maintenance(&self) -> Result<Vec<String>, LockdownError> {
        configure_autologon(false)?;
        let mut actions = vec!["disabled_autologon".to_string()];
        let logged_off = logoff_sessions(true)?;
        actions.push(format!("logged_off_kiosk_sessions:{logged_off}"));
        Ok(actions)
    }

    async fn relock(&self) -> Result<Vec<String>, LockdownError> {
        configure_autologon(true)?;
        let mut actions = vec!["enabled_autologon".to_string()];
        let logged_off = logoff_sessions(false)?;
        actions.push(format!("logged_off_non_kiosk_sessions:{logged_off}"));
        schedule_reboot()?;
        actions.push("reboot_scheduled".to_string());
        Ok(actions)
    }

    async fn reconcile_startup(
        &self,
        keyboard_filter_pending: bool,
        _keyboard_filter_snapshot_json: Option<&str>,
    ) -> Result<Vec<String>, LockdownError> {
        if !keyboard_filter_pending {
            return Ok(Vec::new());
        }
        let feature_output = run_powershell(&build_keyboard_filter_feature_script()).await?;
        if feature_output.contains("enabled_reboot_required") {
            return Err(LockdownError::Message(
                "Client-KeyboardFilter feature enable requires one reboot".into(),
            ));
        }
        let apply_output =
            run_powershell(&build_wekf_apply_script(KIOSK_WEKF_PREDEFINED_KEYS)).await?;
        if apply_output.contains(WEKF_UNAVAILABLE_MARKER) {
            return Err(LockdownError::Message(
                "keyboard filter WMI classes are still unavailable".into(),
            ));
        }
        Ok(vec!["reapplied_keyboard_filter_rules".to_string()])
    }

    async fn detect(&self) -> Result<DetectionReport, LockdownError> {
        let edition = read_edition_id()?;
        let supported_platform = validate_edition(&edition).is_ok();
        let keyboard_filter_enabled = self.keyboard_filter_enabled().await;
        Ok(DetectionReport {
            supported_platform,
            edition: Some(edition),
            keyboard_filter_enabled,
            status_text: "windows".to_string(),
        })
    }
}
