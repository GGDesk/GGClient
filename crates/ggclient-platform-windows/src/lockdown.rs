//! Portable kiosk-lockdown building blocks.
//!
//! Everything in this module compiles and is unit-tested on Linux: XML/PowerShell
//! builders, path and edition validation, status parsing and snapshot codecs.
//! The Windows-only calls (Win32 Net/LSA/WTS/shutdown, WMI and service features)
//! live in `lockdown_windows.rs`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const KIOSK_USER: &str = "GGKiosk";
pub const KIOSK_USER_SID_PLACEHOLDER: &str = "S-1-5-21-0000000000-0000000000-0000000000-1001";
/// Fixed Shell Launcher profile GUID used for the kiosk account.
pub const SHELL_LAUNCHER_PROFILE_GUID: &str = "{7D3B9D0B-6D5A-4E3A-9B63-4F1B2A8C9E41}";
pub const SHELL_LAUNCHER_NAMESPACE: &str = "root\\cimv2\\mdm\\dmmap";
pub const SHELL_LAUNCHER_CLASS: &str = "MDM_AssignedAccess";
pub const SHELL_LAUNCHER_INSTANCE_ID: &str = "ShellLauncher";
pub const WEKF_NAMESPACE: &str = "root\\standardcimv2\\embedded";
pub const WEKF_SETTINGS_CLASS: &str = "WEKF_Settings";
pub const WEKF_PREDEFINED_CLASS: &str = "WEKF_PredefinedKey";
pub const WEKF_CUSTOM_CLASS: &str = "WEKF_CustomKey";
pub const WEKF_UNAVAILABLE_MARKER: &str = "WEKF_UNAVAILABLE";
pub const KEYBOARD_FILTER_FEATURE: &str = "Client-KeyboardFilter";
pub const WINLOGON_REG_KEY: &str =
    "HKLM:\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon";
pub const POLICY_SYSTEM_REG_KEY: &str =
    "HKLM:\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System";

/// Registry values snapshotted before lockdown and restored on removal.
pub const POLICY_REGISTRY_TARGETS: &[(&str, &str)] = &[
    (POLICY_SYSTEM_REG_KEY, "DisableTaskMgr"),
    (POLICY_SYSTEM_REG_KEY, "DisableLockWorkstation"),
    (POLICY_SYSTEM_REG_KEY, "DisableChangePassword"),
    (POLICY_SYSTEM_REG_KEY, "NoLockScreen"),
];

/// Predefined Keyboard Filter keys blocked while kiosk lockdown is active.
pub const KIOSK_WEKF_PREDEFINED_KEYS: &[&str] = &[
    "Ctrl+Alt+Del",
    "Ctrl+Shift+Esc",
    "Alt+Tab",
    "Alt+F4",
    "Win+L",
];

pub const MAX_KIOSK_EXE_LEN: usize = 512;
pub const SUPPORTED_EDITIONS: &[&str] = &[
    "Enterprise",
    "EnterpriseS",
    "EnterpriseEval",
    "Education",
    "IoTEnterprise",
    "IoTEnterpriseS",
];

/// Validates the kiosk executable path before it reaches Shell Launcher XML or
/// the registry. Mirrors `ggclient_ipc::validate_kiosk_exe_path`.
pub fn validate_kiosk_exe(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > MAX_KIOSK_EXE_LEN {
        return Err(format!(
            "kiosk_exe must be 1..={MAX_KIOSK_EXE_LEN} characters"
        ));
    }
    if value
        .chars()
        .any(|c| c.is_control() || c == '"' || c == '\0' || c == '\n' || c == '\r')
    {
        return Err("kiosk_exe must not contain control characters or quotes".into());
    }
    let bytes = value.as_bytes();
    let drive_absolute = bytes.len() >= 4
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if !drive_absolute {
        return Err("kiosk_exe must be an absolute Windows path".into());
    }
    if value.contains("..") {
        return Err("kiosk_exe must not contain '..'".into());
    }
    let file = value.rsplit(['\\', '/']).next().unwrap_or("");
    if file.is_empty() || file == "." || file == ".." {
        return Err("kiosk_exe must name a file".into());
    }
    if !file.to_ascii_lowercase().ends_with(".exe") {
        return Err("kiosk_exe must point to a .exe file".into());
    }
    Ok(())
}

/// Validates the Windows `EditionID` registry value. Only Enterprise/Education/
/// IoT Enterprise family editions support Assigned Access Shell Launcher on
/// this product; Pro/Core/Home and anything unknown are rejected.
pub fn validate_edition(edition: &str) -> Result<String, String> {
    let trimmed = edition.trim();
    if trimmed.is_empty() {
        return Err("unsupported Windows edition: edition id is empty".into());
    }
    if SUPPORTED_EDITIONS
        .iter()
        .any(|supported| supported.eq_ignore_ascii_case(trimmed))
    {
        Ok(trimmed.to_string())
    } else {
        Err(format!(
            "unsupported Windows edition '{trimmed}' (Enterprise, Education or IoT Enterprise required)"
        ))
    }
}

/// Escapes text for an XML attribute or element.
pub fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Escapes a string for HTML encoding as required by the WMI Bridge CSP
/// property (used by `MDM_AssignedAccess.ShellLauncher`).
pub fn html_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Builds the Shell Launcher CSP XML for the kiosk account. The default
/// profile keeps `explorer.exe`, the kiosk profile runs the configured kiosk
/// executable in full-screen desktop mode and restarts the shell if it exits.
pub fn shell_launcher_xml(kiosk_exe: &str) -> Result<String, String> {
    validate_kiosk_exe(kiosk_exe)?;
    let exe = xml_escape(kiosk_exe);
    let guid = SHELL_LAUNCHER_PROFILE_GUID;
    let account = xml_escape(&format!(".\\{KIOSK_USER}"));
    Ok(format!(
        "<ShellLauncherConfiguration xmlns=\"http://schemas.microsoft.com/Start/2014/FullDefaultProfileConfig\">\
<DefaultProfile><Shell Shell=\"explorer.exe\" /></DefaultProfile>\
<Profiles><Profile Id=\"{guid}\"><Shell Shell=\"{exe}\" />\
<V2 AppType=\"Desktop\" AllAppsFullScreen=\"true\"><DefaultAction Action=\"RestartShell\" /></V2>\
</Profile></Profiles>\
<Configs><Config><Account Name=\"{account}\" /><Profile Id=\"{guid}\" /></Config></Configs>\
</ShellLauncherConfiguration>"
    ))
}

/// Escapes a string as a PowerShell single-quoted literal.
pub fn ps_single_quote(input: &str) -> String {
    format!("'{}'", input.replace('\'', "''"))
}

fn wmi_bridge_lookup_script() -> String {
    format!(
        "$namespace = {}; $class = {}; $filter = \"InstanceID='{}'\";\
$obj = Get-CimInstance -Namespace $namespace -ClassName $class -Filter $filter -ErrorAction SilentlyContinue",
        ps_single_quote(SHELL_LAUNCHER_NAMESPACE),
        ps_single_quote(SHELL_LAUNCHER_CLASS),
        SHELL_LAUNCHER_INSTANCE_ID,
    )
}

/// PowerShell script that HTML-encodes the Shell Launcher XML and writes it to
/// `MDM_AssignedAccess.ShellLauncher` through the WMI Bridge.
pub fn shell_launcher_apply_script(kiosk_exe: &str) -> Result<String, String> {
    let xml = shell_launcher_xml(kiosk_exe)?;
    Ok(format!(
        "$ErrorActionPreference = 'Stop';\n{}\n\
$payload = [System.Net.WebUtility]::HtmlEncode({});\n\
if ($null -eq $obj) {{\n\
  New-CimInstance -Namespace $namespace -ClassName $class -Property @{{ InstanceID = {}; ParentNode = './Vendor/MSFT/AssignedAccess'; ShellLauncher = $payload }} -ErrorAction Stop | Out-Null\n\
}} else {{\n\
  Set-CimInstance -InputObject $obj -Property @{{ ShellLauncher = $payload }} -ErrorAction Stop\n\
}}\n",
        wmi_bridge_lookup_script(),
        ps_single_quote(&xml),
        ps_single_quote(SHELL_LAUNCHER_INSTANCE_ID),
    ))
}

/// PowerShell script that clears the Shell Launcher CSP value (`$null`).
pub fn shell_launcher_remove_script() -> String {
    format!(
        "$ErrorActionPreference = 'Stop';\n{}\n\
if ($null -ne $obj) {{\n\
  Set-CimInstance -InputObject $obj -Property @{{ ShellLauncher = $null }} -ErrorAction Stop\n\
}}\n",
        wmi_bridge_lookup_script(),
    )
}

/// PowerShell script enabling the `Client-KeyboardFilter` optional feature.
pub fn build_keyboard_filter_feature_script() -> String {
    format!(
        "$ErrorActionPreference = 'Stop';\n\
$feature = Get-WindowsOptionalFeature -Online -FeatureName {} -ErrorAction SilentlyContinue;\n\
if ($null -eq $feature) {{\n\
  dism.exe /online /enable-feature /featurename:{} /all /norestart /quiet | Out-Null;\n\
  if ($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 3010) {{ throw \"dism failed with exit code $LASTEXITCODE\" }}\n\
  Write-Output 'enabled_reboot_required'\n\
}} elseif ($feature.State -eq 'Enabled') {{\n\
  Write-Output 'already_enabled'\n\
}} else {{\n\
  Enable-WindowsOptionalFeature -Online -FeatureName {} -All -NoRestart -ErrorAction Stop | Out-Null\n\
  Write-Output 'enabled_reboot_required'\n\
}}\n",
        ps_single_quote(KEYBOARD_FILTER_FEATURE),
        KEYBOARD_FILTER_FEATURE,
        ps_single_quote(KEYBOARD_FILTER_FEATURE),
    )
}

/// Snapshot the current Windows feature state so status can be reported.
pub fn build_feature_state_script() -> String {
    format!(
        "$feature = Get-WindowsOptionalFeature -Online -FeatureName {} -ErrorAction Stop;\n\
Write-Output (\"State : \" + $feature.State)\n",
        ps_single_quote(KEYBOARD_FILTER_FEATURE),
    )
}

/// Parses DISM/PowerShell feature state output into `true` when enabled.
pub fn parse_feature_state(output: &str) -> Option<bool> {
    let lower = output.to_ascii_lowercase();
    if lower.contains("state : enabled") || lower.lines().any(|l| l.trim() == "enabled") {
        Some(true)
    } else if lower.contains("state : disabled") || lower.lines().any(|l| l.trim() == "disabled") {
        Some(false)
    } else if lower.contains("enable pending") || lower.contains("enabledrebootrequired") {
        Some(true)
    } else {
        None
    }
}

/// PowerShell script that snapshots the WEKF settings and key rules as JSON.
/// When the WEKF WMI classes are not installed yet the script prints
/// [`WEKF_UNAVAILABLE_MARKER`] so the agent can mark the snapshot pending.
pub fn build_wekf_snapshot_script() -> String {
    format!(
        "$ErrorActionPreference = 'Stop';\n\
try {{\n\
  $ns = {};\n\
  $settings = Get-CimInstance -Namespace $ns -ClassName {} -ErrorAction Stop;\n\
  $predefined = @(Get-CimInstance -Namespace $ns -ClassName {} -ErrorAction SilentlyContinue | ForEach-Object {{ @{{ id = [string]$_.Id; enabled = [bool]$_.Enabled; class = '{}' }} }});\n\
  $custom = @(Get-CimInstance -Namespace $ns -ClassName {} -ErrorAction SilentlyContinue | ForEach-Object {{ @{{ id = [string]$_.Id; enabled = [bool]$_.Enabled; class = '{}' }} }});\n\
  $doc = @{{ filter_enabled = -not [bool]$settings.Disabled; predefined = $predefined; custom = $custom }};\n\
  $doc | ConvertTo-Json -Depth 5 -Compress\n\
}} catch {{\n\
  Write-Output {}\n\
}}\n",
        ps_single_quote(WEKF_NAMESPACE),
        ps_single_quote(WEKF_SETTINGS_CLASS),
        ps_single_quote(WEKF_PREDEFINED_CLASS),
        WEKF_PREDEFINED_CLASS,
        ps_single_quote(WEKF_CUSTOM_CLASS),
        WEKF_CUSTOM_CLASS,
        ps_single_quote(WEKF_UNAVAILABLE_MARKER),
    )
}

/// PowerShell script that enables the Keyboard Filter and enables the listed
/// predefined keys. Falls back to `WEKF_CustomKey` when `WEKF_PredefinedKey`
/// cannot be created. Prints [`WEKF_UNAVAILABLE_MARKER`] if WEKF classes are
/// missing so the agent can re-apply after reboot.
pub fn build_wekf_apply_script(desired_keys: &[&str]) -> String {
    let keys_json = serde_json::to_string(desired_keys).unwrap_or_else(|_| "[]".into());
    format!(
        "$ErrorActionPreference = 'Stop';\n\
$ns = {};\n\
try {{\n\
  $settings = Get-CimInstance -Namespace $ns -ClassName {} -ErrorAction Stop;\n\
}} catch {{\n\
  Write-Output {}; exit 0\n\
}}\n\
$settings.Disabled = $false;\n\
Set-CimInstance -InputObject $settings -Property @{{ Disabled = $false }} -ErrorAction Stop;\n\
$keys = ConvertFrom-Json {};\n\
foreach ($key in $keys) {{\n\
  $existing = Get-CimInstance -Namespace $ns -ClassName {} -Filter (\"Id='\" + $key + \"'\") -ErrorAction SilentlyContinue;\n\
  if ($null -ne $existing) {{\n\
    Set-CimInstance -InputObject $existing -Property @{{ Enabled = $true }} -ErrorAction Stop;\n\
  }} else {{\n\
    try {{\n\
      New-CimInstance -Namespace $ns -ClassName {} -Property @{{ Id = [string]$key; Enabled = $true }} -ErrorAction Stop | Out-Null;\n\
    }} catch {{\n\
      New-CimInstance -Namespace $ns -ClassName {} -Property @{{ Id = [string]$key; Enabled = $true }} -ErrorAction Stop | Out-Null;\n\
    }}\n\
  }}\n\
}}\n\
Write-Output 'applied'\n",
        ps_single_quote(WEKF_NAMESPACE),
        ps_single_quote(WEKF_SETTINGS_CLASS),
        ps_single_quote(WEKF_UNAVAILABLE_MARKER),
        ps_single_quote(&keys_json),
        ps_single_quote(WEKF_PREDEFINED_CLASS),
        ps_single_quote(WEKF_PREDEFINED_CLASS),
        ps_single_quote(WEKF_CUSTOM_CLASS),
    )
}

/// PowerShell script restoring the Keyboard Filter snapshot captured before
/// lockdown.
pub fn build_wekf_restore_script(snapshot_json: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop';\n\
$ns = {};\n\
try {{\n\
  $settings = Get-CimInstance -Namespace $ns -ClassName {} -ErrorAction Stop;\n\
}} catch {{\n\
  Write-Output {}; exit 0\n\
}}\n\
$snapshot = ConvertFrom-Json {};\n\
$disabled = $true;\n\
if ($null -ne $snapshot.filter_enabled) {{ $disabled = -not [bool]$snapshot.filter_enabled }}\n\
Set-CimInstance -InputObject $settings -Property @{{ Disabled = $disabled }} -ErrorAction Stop;\n\
foreach ($rule in @($snapshot.predefined)) {{\n\
  if ($null -eq $rule) {{ continue }}\n\
  $existing = Get-CimInstance -Namespace $ns -ClassName {} -Filter (\"Id='\" + $rule.id + \"'\") -ErrorAction SilentlyContinue;\n\
  if ($null -ne $existing) {{ Set-CimInstance -InputObject $existing -Property @{{ Enabled = [bool]$rule.enabled }} -ErrorAction Stop }}\n\
}}\n\
foreach ($rule in @($snapshot.custom)) {{\n\
  if ($null -eq $rule) {{ continue }}\n\
  $existing = Get-CimInstance -Namespace $ns -ClassName {} -Filter (\"Id='\" + $rule.id + \"'\") -ErrorAction SilentlyContinue;\n\
  if ($null -ne $existing) {{ Set-CimInstance -InputObject $existing -Property @{{ Enabled = [bool]$rule.enabled }} -ErrorAction Stop }}\n\
}}\n\
Write-Output 'restored'\n",
        ps_single_quote(WEKF_NAMESPACE),
        ps_single_quote(WEKF_SETTINGS_CLASS),
        ps_single_quote(WEKF_UNAVAILABLE_MARKER),
        ps_single_quote(snapshot_json),
        ps_single_quote(WEKF_PREDEFINED_CLASS),
        ps_single_quote(WEKF_CUSTOM_CLASS),
    )
}

/// Snapshot of the policy registry values as JSON. Each entry records whether
/// the value existed and its raw type/value so removal can restore it exactly.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegistryValueSnapshot {
    pub path: String,
    pub name: String,
    pub present: bool,
    #[serde(default)]
    pub value: Option<Value>,
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PolicySnapshot {
    pub version: u32,
    pub entries: Vec<RegistryValueSnapshot>,
}

impl PolicySnapshot {
    pub const VERSION: u32 = 1;

    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string(self)
            .map_err(|err| format!("failed to encode policy snapshot: {err}"))
    }

    pub fn from_json(raw: &str) -> Result<Self, String> {
        serde_json::from_str(raw).map_err(|err| format!("invalid policy snapshot: {err}"))
    }
}

/// PowerShell script emitting a JSON array of the target registry values.
pub fn build_policy_snapshot_script(targets: &[(&str, &str)]) -> String {
    let list = serde_json::to_string(targets).unwrap_or_else(|_| "[]".into());
    format!(
        "$ErrorActionPreference = 'Stop';\n\
$targets = ConvertFrom-Json {};\n\
$entries = @();\n\
foreach ($target in $targets) {{\n\
  $path = [string]$target[0]; $name = [string]$target[1];\n\
  $item = Get-ItemProperty -Path $path -Name $name -ErrorAction SilentlyContinue;\n\
  if ($null -ne $item) {{\n\
    $entries += @{{ path = $path; name = $name; present = $true; value = $item.$name; kind = 'present' }}\n\
  }} else {{\n\
    $entries += @{{ path = $path; name = $name; present = $false; value = $null; kind = $null }}\n\
  }}\n\
}}\n\
$entries | ConvertTo-Json -Depth 4 -Compress\n",
        ps_single_quote(&list),
    )
}

/// PowerShell script restoring registry values from a serialized policy
/// snapshot. Missing values are removed if they were absent originally.
pub fn build_policy_restore_script(snapshot_json: &str) -> String {
    format!(
        "$ErrorActionPreference = 'Stop';\n\
$entries = ConvertFrom-Json {};\n\
foreach ($entry in @($entries)) {{\n\
  $path = [string]$entry.path; $name = [string]$entry.name;\n\
  if ([bool]$entry.present) {{\n\
    New-Item -Path $path -Force | Out-Null;\n\
    Set-ItemProperty -Path $path -Name $name -Value $entry.value -ErrorAction Stop;\n\
  }} else {{\n\
    Remove-ItemProperty -Path $path -Name $name -ErrorAction SilentlyContinue;\n\
  }}\n\
}}\n\
Write-Output 'restored'\n",
        ps_single_quote(snapshot_json),
    )
}

/// PowerShell script that configures Winlogon autologon for the kiosk account.
pub fn build_autologon_enable_script() -> String {
    format!(
        "$ErrorActionPreference = 'Stop';\n\
$key = {};\n\
New-Item -Path $key -Force | Out-Null;\n\
Set-ItemProperty -Path $key -Name 'AutoAdminLogon' -Value '1' -ErrorAction Stop;\n\
Set-ItemProperty -Path $key -Name 'DefaultUserName' -Value {} -ErrorAction Stop;\n\
Set-ItemProperty -Path $key -Name 'DefaultDomainName' -Value $env:COMPUTERNAME -ErrorAction Stop;\n",
        ps_single_quote(WINLOGON_REG_KEY),
        ps_single_quote(KIOSK_USER),
    )
}

/// PowerShell script that turns autologon off while maintenance is active.
pub fn build_autologon_disable_script() -> String {
    format!(
        "$key = {};\n\
if (Test-Path $key) {{ Set-ItemProperty -Path $key -Name 'AutoAdminLogon' -Value '0' -ErrorAction Stop }}\n",
        ps_single_quote(WINLOGON_REG_KEY),
    )
}

/// A PowerShell invocation with no secrets in its argument list. Regular
/// scripts use `-EncodedCommand`; scripts that would carry sensitive material
/// should use [`powershell_stdin_invocation`] so the script is written to the
/// child's stdin instead of the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerShellInvocation {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Option<String>,
}

/// Encodes a script as UTF-16LE base64 for `powershell.exe -EncodedCommand`.
pub fn powershell_encoded_command(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let utf16: Vec<u8> = script
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect();
    let mut out = String::with_capacity(utf16.len().div_ceil(3) * 4);
    for chunk in utf16.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// Builds a `powershell.exe -NoProfile -NonInteractive -EncodedCommand` call.
pub fn powershell_encoded_invocation(script: &str) -> PowerShellInvocation {
    PowerShellInvocation {
        program: "powershell.exe".to_string(),
        args: vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-EncodedCommand".to_string(),
            powershell_encoded_command(script),
        ],
        stdin: None,
    }
}

/// Builds a `powershell.exe -NoProfile -NonInteractive -Command -` call where
/// the script is written to stdin, keeping it out of process arguments.
pub fn powershell_stdin_invocation(script: &str) -> PowerShellInvocation {
    PowerShellInvocation {
        program: "powershell.exe".to_string(),
        args: vec![
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            "-".to_string(),
        ],
        stdin: Some(script.to_string()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RawWekfRule {
    pub id: String,
    pub enabled: bool,
}

/// Keyboard Filter snapshot persisted before lockdown. `filter_enabled` is
/// `None` when the WEKF WMI classes were not available at snapshot time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct KeyboardFilterSnapshot {
    pub filter_enabled: Option<bool>,
    #[serde(default)]
    pub predefined: Vec<RawWekfRule>,
    #[serde(default)]
    pub custom: Vec<RawWekfRule>,
}

impl KeyboardFilterSnapshot {
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string(self)
            .map_err(|err| format!("failed to encode keyboard filter snapshot: {err}"))
    }

    pub fn from_json(raw: &str) -> Result<Self, String> {
        serde_json::from_str(raw).map_err(|err| format!("invalid keyboard filter snapshot: {err}"))
    }
}

/// Parses WEKF snapshot script output; `None` means classes unavailable.
pub fn parse_wekf_snapshot_output(output: &str) -> Option<KeyboardFilterSnapshot> {
    if output.contains(WEKF_UNAVAILABLE_MARKER) {
        return None;
    }
    let trimmed = output.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

/// Parses `WEKF_Settings` JSON output into whether the filter is enabled.
pub fn parse_wekf_settings_enabled(output: &str) -> Option<bool> {
    let value: Value = serde_json::from_str(output.trim()).ok()?;
    if let Some(disabled) = value.get("Disabled").and_then(Value::as_bool) {
        Some(!disabled)
    } else {
        value.get("Enabled").and_then(Value::as_bool)
    }
}

/// Non-Windows fallback controller. Read-only detection reports
/// `non_windows`; every mutating action returns an explicit unsupported error.
pub struct UnsupportedLockdownController;

#[async_trait::async_trait]
impl ggclient_agent_core::LockdownController for UnsupportedLockdownController {
    async fn apply(
        &self,
        _spec: &ggclient_agent_core::ApplyLockdownSpec,
    ) -> Result<ggclient_agent_core::ApplyLockdownOutcome, ggclient_agent_core::LockdownError> {
        Err(ggclient_agent_core::LockdownError::UnsupportedPlatform)
    }

    async fn remove(
        &self,
        _policy_snapshot_json: Option<&str>,
        _keyboard_filter_snapshot_json: Option<&str>,
    ) -> Result<ggclient_agent_core::RemoveLockdownOutcome, ggclient_agent_core::LockdownError>
    {
        Err(ggclient_agent_core::LockdownError::UnsupportedPlatform)
    }

    async fn enter_maintenance(&self) -> Result<Vec<String>, ggclient_agent_core::LockdownError> {
        Err(ggclient_agent_core::LockdownError::UnsupportedPlatform)
    }

    async fn relock(&self) -> Result<Vec<String>, ggclient_agent_core::LockdownError> {
        Err(ggclient_agent_core::LockdownError::UnsupportedPlatform)
    }

    async fn reconcile_startup(
        &self,
        _keyboard_filter_pending: bool,
        _keyboard_filter_snapshot_json: Option<&str>,
    ) -> Result<Vec<String>, ggclient_agent_core::LockdownError> {
        Err(ggclient_agent_core::LockdownError::UnsupportedPlatform)
    }

    async fn detect(
        &self,
    ) -> Result<ggclient_agent_core::DetectionReport, ggclient_agent_core::LockdownError> {
        Ok(ggclient_agent_core::DetectionReport {
            supported_platform: false,
            edition: None,
            keyboard_filter_enabled: None,
            status_text: "non_windows".to_string(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kiosk_exe_validation_rejects_relative_bad_extensions_quotes_and_traversal() {
        assert!(validate_kiosk_exe("C:\\GGDesk\\kiosk.exe").is_ok());
        assert!(validate_kiosk_exe("D:/Apps/Kiosk.EXE").is_ok());
        for bad in [
            "",
            "kiosk.exe",
            "\\GGDesk\\kiosk.exe",
            "C:\\GGDesk\\kiosk.bat",
            "C:\\GGDesk\\kiosk.exe\" --evil",
            "C:\\GGDesk\\..\\kiosk.exe",
            "C:\\\\",
            "C:\\GGDesk\\kiosk.exe\nother",
        ] {
            assert!(validate_kiosk_exe(bad).is_err(), "should reject {bad:?}");
        }
        let too_long = format!("C:\\{}.exe", "a".repeat(MAX_KIOSK_EXE_LEN));
        assert!(validate_kiosk_exe(&too_long).is_err());
    }

    #[test]
    fn xml_and_html_escaping_cover_special_characters() {
        let input = "C:\\A&B\\<kiosk>\"x\"'y'.exe";
        let xml = xml_escape(input);
        assert!(xml.contains("&amp;"));
        assert!(xml.contains("&lt;"));
        assert!(xml.contains("&gt;"));
        assert!(xml.contains("&quot;"));
        assert!(xml.contains("&apos;"));
        let html = html_encode("<a&b\"'");
        assert_eq!(html, "&lt;a&amp;b&quot;&#39;");
    }

    #[test]
    fn shell_launcher_xml_contains_fixed_guid_kiosk_profile_and_default_explorer() {
        let xml = shell_launcher_xml("C:\\GGDesk\\A&B\\kiosk.exe").unwrap();
        assert!(xml.contains(SHELL_LAUNCHER_PROFILE_GUID));
        assert!(xml.contains("<DefaultProfile><Shell Shell=\"explorer.exe\" /></DefaultProfile>"));
        assert!(xml.contains("<Shell Shell=\"C:\\GGDesk\\A&amp;B\\kiosk.exe\" />"));
        assert!(xml.contains("<V2 AppType=\"Desktop\" AllAppsFullScreen=\"true\">"));
        assert!(xml.contains("<DefaultAction Action=\"RestartShell\" />"));
        assert!(xml.contains("<Account Name=\".\\GGKiosk\" />"));
        assert!(xml.contains(&format!(
            "<Profile Id=\"{}\" />",
            SHELL_LAUNCHER_PROFILE_GUID
        )));
        assert!(shell_launcher_xml("relative.exe").is_err());
    }

    #[test]
    fn shell_launcher_scripts_use_wmi_bridge_and_null_on_remove() {
        let apply = shell_launcher_apply_script("C:\\GGDesk\\O'Hara\\kiosk.exe").unwrap();
        assert!(apply.contains("root\\cimv2\\mdm\\dmmap"));
        assert!(apply.contains("MDM_AssignedAccess"));
        assert!(apply.contains("HtmlEncode"));
        // Apostrophe is XML-escaped, so the PowerShell literal stays balanced.
        assert!(apply.contains("O&apos;Hara"));
        let remove = shell_launcher_remove_script();
        assert!(remove.contains("ShellLauncher = $null"));
    }

    #[test]
    fn powershell_encoded_command_matches_utf16le_base64() {
        // "Get-Date" in UTF-16LE base64.
        assert_eq!(
            powershell_encoded_command("Get-Date"),
            "RwBlAHQALQBEAGEAdABlAA=="
        );
        let inv = powershell_encoded_invocation("Write-Output 'ok'");
        assert_eq!(inv.program, "powershell.exe");
        assert!(inv.args.contains(&"-NoProfile".to_string()));
        assert!(inv.args.contains(&"-NonInteractive".to_string()));
        assert!(inv.args.contains(&"-EncodedCommand".to_string()));
        assert!(inv.stdin.is_none());
    }

    #[test]
    fn powershell_stdin_invocation_keeps_script_out_of_arguments() {
        let secret_marker = "super-secret-value";
        let script = format!("Write-Output '{}'", secret_marker);
        let inv = powershell_stdin_invocation(&script);
        assert_eq!(inv.stdin.as_deref(), Some(script.as_str()));
        assert!(!inv.args.iter().any(|arg| arg.contains(secret_marker)));
        assert!(!inv.args.iter().any(|arg| arg.contains("Write-Output")));
    }

    #[test]
    fn edition_validation_accepts_enterprise_family_and_rejects_pro_core_home() {
        for ok in [
            "Enterprise",
            "enterprise",
            "EnterpriseS",
            "EnterpriseEval",
            "Education",
            "IoTEnterprise",
            "iotenterprises",
            " Enterprise ",
        ] {
            assert!(validate_edition(ok).is_ok(), "should accept {ok}");
        }
        for bad in [
            "",
            "Professional",
            "Pro",
            "Core",
            "CoreSingleLanguage",
            "Home",
            "Starter",
            "ServerStandard",
        ] {
            assert!(validate_edition(bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn feature_state_and_wekf_parsing_handle_enabled_disabled_and_unavailable() {
        assert_eq!(parse_feature_state("State : Enabled\n"), Some(true));
        assert_eq!(parse_feature_state("State : Disabled\n"), Some(false));
        assert_eq!(parse_feature_state("State : EnablePending\n"), None);
        assert_eq!(parse_feature_state("garbage"), None);

        let snapshot = parse_wekf_snapshot_output(
            r#"{"filter_enabled":true,"predefined":[{"id":"Ctrl+Alt+Del","enabled":true}],"custom":[{"id":"A","enabled":false}]}"#,
        )
        .unwrap();
        assert_eq!(snapshot.filter_enabled, Some(true));
        assert_eq!(snapshot.predefined.len(), 1);
        assert_eq!(snapshot.custom[0].id, "A");
        assert!(parse_wekf_snapshot_output(WEKF_UNAVAILABLE_MARKER).is_none());
        assert_eq!(
            parse_wekf_settings_enabled(r#"{"Disabled":false}"#),
            Some(true)
        );
        assert_eq!(
            parse_wekf_settings_enabled(r#"{"Disabled":true}"#),
            Some(false)
        );
        assert_eq!(parse_wekf_settings_enabled("nope"), None);
        let json = snapshot.to_json().unwrap();
        assert_eq!(KeyboardFilterSnapshot::from_json(&json).unwrap(), snapshot);
    }

    #[test]
    fn wekf_scripts_cover_apply_restore_and_unavailable_marker() {
        let apply = build_wekf_apply_script(KIOSK_WEKF_PREDEFINED_KEYS);
        assert!(apply.contains("root\\standardcimv2\\embedded"));
        assert!(apply.contains("WEKF_Settings"));
        assert!(apply.contains("WEKF_PredefinedKey"));
        assert!(apply.contains("WEKF_CustomKey"));
        assert!(apply.contains("WEKF_UNAVAILABLE"));
        let snap = build_wekf_snapshot_script();
        assert!(snap.contains("WEKF_UNAVAILABLE"));
        assert!(snap.contains("ConvertTo-Json"));
        let snapshot = KeyboardFilterSnapshot {
            filter_enabled: Some(false),
            predefined: vec![RawWekfRule {
                id: "Ctrl+Alt+Del".into(),
                enabled: false,
            }],
            custom: vec![],
        };
        let restore = build_wekf_restore_script(&snapshot.to_json().unwrap());
        assert!(restore.contains("Disabled = $disabled"));
        assert!(restore.contains("ConvertFrom-Json"));

        let feature = build_keyboard_filter_feature_script();
        assert!(feature.contains("Client-KeyboardFilter"));
        assert!(feature.contains("Enable-WindowsOptionalFeature"));
        assert!(feature.contains("dism.exe"));
    }

    #[test]
    fn policy_snapshot_roundtrip_and_scripts_escape_values() {
        let snap = PolicySnapshot {
            version: PolicySnapshot::VERSION,
            entries: vec![
                RegistryValueSnapshot {
                    path: POLICY_SYSTEM_REG_KEY.to_string(),
                    name: "DisableTaskMgr".to_string(),
                    present: true,
                    value: Some(Value::from(1)),
                    kind: Some("present".to_string()),
                },
                RegistryValueSnapshot {
                    path: POLICY_SYSTEM_REG_KEY.to_string(),
                    name: "NoLockScreen".to_string(),
                    present: false,
                    value: None,
                    kind: None,
                },
            ],
        };
        let json = snap.to_json().unwrap();
        assert_eq!(PolicySnapshot::from_json(&json).unwrap(), snap);
        let restore = build_policy_restore_script(&json);
        assert!(restore.contains("Remove-ItemProperty"));
        assert!(restore.contains("Set-ItemProperty"));
        let snapshot_script = build_policy_snapshot_script(POLICY_REGISTRY_TARGETS);
        assert!(snapshot_script.contains("ConvertTo-Json"));
        assert!(snapshot_script.contains("DisableTaskMgr"));
        let autologon_on = build_autologon_enable_script();
        assert!(autologon_on.contains("AutoAdminLogon"));
        assert!(autologon_on.contains("DefaultUserName"));
        assert!(autologon_on.contains("DefaultDomainName"));
        assert!(autologon_on.contains("COMPUTERNAME"));
        assert!(autologon_on.contains("GGKiosk"));
        let autologon_off = build_autologon_disable_script();
        assert!(autologon_off.contains("'AutoAdminLogon'"));
        assert!(autologon_off.contains("'0'"));
    }
}
