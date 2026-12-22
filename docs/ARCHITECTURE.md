# GGClient — Architecture (Revised)

Status: **backend implemented through Phase 4 (Staff Access) and the Windows kiosk-lockdown backend of Phase 5.** Portable logic is tested on Linux; Windows-only implementations (Net/LSA/Winlogon/WMI/PowerShell/WTS/shutdown/pipe DACL, NSIS installer hooks) are written and compile-checked for `x86_64-pc-windows-gnu` only — **not executed on a Windows host**. Offline allowance/reconciliation remains designed, not implemented. This revision replaces the earlier draft stack entirely: **Rust + Tauri 2**, no .NET/C# and no Electron anywhere in this repository. First-run setup (panel-driven café branding, workspace connection, game path configuration) and the game library filtered to games with configured paths are implemented across the Agent and Kiosk.

## 1. Components and trust boundaries

GGClient is the Windows component of GGDesk and the third system alongside `GGDesk/API` (cloud API) and `GGDesk/Panel` (Next.js staff dashboard). It is the `GGDesk/GGClient` repository and has two executables:

| Component | Form | Runs as | Talks to API | Privilege |
|---|---|---|---|---|
| **GGClient Agent** | Native Rust Windows Service (`ggclient-agent.exe`) | LocalSystem in dev; dedicated virtual/service account in production | Yes — device token only (`X-Device-Token`) | Minimal: its state directory, reading approved game installs, launching/stopping approved games (Phase 2+), kiosk named-pipe server, admin-only named-pipe server, kiosk lockdown/maintenance controller (elevated Windows mechanisms) |
| **GGClient Kiosk** | **Tauri 2** desktop app, **React + TypeScript** UI | Standard interactive kiosk user (auto-logon) | Customer login only (device tokens are forwarded once during first-run setup and never stored in the webview) | No admin rights; no token at rest; no process launching; IPC client only |

Hard rules preserved from the original brief:

- The Agent owns **all** game launching, process monitoring, session enforcement and device communication. The Kiosk never launches processes and never decides balances.
- The API remains authoritative for session accounting and wallet balances. The Kiosk displays server values; it cannot compute or invent them.
- The Kiosk never holds the device token at rest and never receives executable paths back from the Agent. IPC carries IDs (game/installation) for customer actions; the only path-bearing request is the write-only first-run `setup_set_game_path` (validated absolute executable path forwarded once, never echoed back, never accessible to customers once setup is complete).
- No arbitrary command execution anywhere. Every Agent operation — API command or IPC request — passes an allowlist and parameter validation.
- No driver work, no bypassing Windows security, no unsupported lockdown tricks.

```mermaid
flowchart LR
    Panel["Panel (staff)"] -->|PC, credential, commands,<br/>game assignments| API["GGDesk API"]
    API -->|pending commands, PC,<br/>game assignments| Agent["GGClient Agent<br/>Rust Windows Service"]
    Agent -->|heartbeat, acks| API
    Agent -->|approved exe only, Phase 2+| Games["Game processes<br/>(monitored by Agent)"]
    Kiosk["GGClient Kiosk<br/>Tauri 2 + React/TS (Phase 3+)"] -->|customer login| API
    Kiosk <-->|"authenticated named pipe<br/>allowlisted IPC<br/>(setup, library, launch, staff)"| Agent
    Admin["ggclient-agent lockdown CLI<br/>(elevated administrator)"] <-->|"admin named pipe<br/>SYSTEM + Administrators only"| Agent
    Agent -->|"staff unlock / maintenance events"| API
    Agent -->|"DPAPI-protected token,<br/>SQLite WAL state"| Disk[("ProgramData\\GGClient")]
```

## 2. Technology decisions

| Concern | Decision | Rationale |
|---|---|---|
| Language | **Rust, stable toolchain** | Native service, small footprint, strong process-safety story for a privileged component; single language for Agent + Kiosk shell |
| Agent host | Windows Service via SCM (`windows-service` crate), Tokio runtime inside | Real service lifecycle (start/stop/shutdown), runs under SCM; `--install`/`--uninstall` subcommands (admin) register it; console mode for development |
| Agent core | Portable crates with no Windows-only types in their APIs | Heartbeat, sync, command handling, storage logic compiled and unit-tested on this Linux host; Windows-only code isolated in a platform crate behind traits and `cfg(windows)` |
| API client | `reqwest` (rustls) + `serde`/`serde_json`, typed structs | Exact match to audited API contracts (`API_AUDIT.md`); typed error mapping for the `{error:{code,message}}` envelope |
| Local persistence | **SQLite via `rusqlite`** (bundled), WAL mode, `PRAGMA user_version` migrations | Transactional single-file state; migrations are versioned Rust code applied in a transaction at startup; no external DB service |
| Credential protection | **Windows DPAPI** (`CryptProtectData`/`CryptUnprotectData` via the `windows` crate), machine scope (`CRYPTPROTECT_LOCAL_MACHINE`) | Token ciphertext at rest protected with machine-scoped DPAPI plus fixed application entropy so the LocalSystem service can decrypt a token written during elevated-admin provisioning; file ACLs limit reads to SYSTEM/Administrators/service account. Any local account that can read the ciphertext and knows the embedded entropy can decrypt it, so the DACL is the access boundary, and off-machine copies cannot be decrypted. Plaintext token is never written to disk, logs or SQLite. A non-Windows fallback exists **only** so unit tests can run on Linux (0600 file, feature-gated `dev-secret-file`, loud warning; never the production path) |
| IPC | **Windows Named Pipes**, length-framed JSON (see `IPC_CONTRACT.md`) | Authenticated by pipe DACL (SYSTEM, Administrators, designated kiosk SID) **plus** client-process verification (`GetNamedPipeClientProcessId` + executable-path allowlist of the installed kiosk binary). No TCP listener |
| Logging | `tracing` + `tracing-appender` (rolling JSON-lines file in the state dir; Event Log in service mode later if needed) | Structured, greppable, rotation/size-capped; token values are never logged (only a short non-secret fingerprint) |
| Config | `agent.toml` (serde TOML) for non-secret settings (API base URL, intervals, log paths) under `ProgramData\GGClient` | Secrets never in TOML; the installer installs `agent.toml.example` under `%ProgramFiles%\GGClient` and seeds the ProgramData config on first install only (including first-run `kiosk_sid`/`kiosk_exe`; lockdown state later overrides) |
| Kiosk (Phase 3+) | **Tauri 2** shell with **React + TypeScript** (Vite) frontend | Native Rust backend commands for the few privileged client actions (IPC, window mode); starts windowed/closable for first-run setup and switches monotonically to locked fullscreen kiosk presentation only after provisioning + setup completion; wakes the agent's isolated update loop once at startup via the internal kiosk-only `check_for_updates` IPC call (not a Tauri command); frontend is sandboxed web content with a strict CSP, Tauri capability permissions scoped to explicit commands only, **no shell/fs plugins** beyond need |
| Tests | `cargo test` for portable crates on Linux; Windows-only modules compile-checked for `x86_64-pc-windows-gnu`/MSVC on a Windows host or CI `windows-latest` runner and **labelled untested until run on Windows** | Honest verification: the current dev host is Linux, so WinUI-equivalent UI, DPAPI, SCM and Shell Launcher behaviour cannot be claimed verified from here |
| Packaging | Windows **NSIS** all-in-one installer via Tauri bundler (`tauri.windows.conf.json`, `windows/installer-hooks.nsh`, `windows-kiosk.yml`) | Per-machine kiosk install plus `%ProgramFiles%\GGClient` agent binary/template, first-install ProgramData config seed, `GGClientAgent` service registration/start, idempotent upgrade, and service/Program Files cleanup on uninstall (ProgramData preserved). Static MSVC CRT for raw binaries; hooks/build workflow written but not executed on Windows in this repo's Linux checks; code signing and MSIX remain future |

Rejected by the revised decision: .NET/C# (service or kiosk) and Electron — neither appears anywhere in this repo.

### Cross-platform honesty rule

Anything implemented behind `cfg(windows)` (DPAPI calls, SCM registration, pipe DACL details, hardware counters, Shell Launcher) must be reported as **written, not Windows-tested** until executed on a real Windows host. Portable logic (API client, heartbeat/backoff, SQLite state machine, command outbox, IPC protocol) is fully tested on Linux in Phase 1.

## 3. Agent design (Rust)

### 3.1 Runtime structure

```text
ggclient-agent.exe (Windows Service)
  └─ tokio runtime
      ├─ heartbeat_loop        POST /device/heartbeat every ~30s (jitter, backoff)
      ├─ sync_loop             GET /device/me: PC snapshot, game assignments, pending commands
      ├─ command_executor      allowlist execution → execution store → ack outbox → retry ack
      ├─ ipc_server            kiosk named pipe (kiosk + staff_* methods; Unix dev socket)
      ├─ admin_ipc_server      admin named pipe (lockdown_*/end_maintenance; Unix dev admin.sock)
      ├─ maintenance_worker    async OS actions after kiosk response (enter/relock)
      ├─ maintenance_loop      ~5s expiry tick → relock once, journal + API event
      ├─ lockdown_controller   Windows Shell Launcher / WEKF / autologon / WTS / reboot
      ├─ startup_reconcile     valid maintenance stays active; expired/interrupted relock once; WEKF pending
      └─ state_store           rusqlite WAL: provisioning, snapshots, commands, outbox, journal, lockdown_state
```

- Single-instance guard (global named mutex `Global\GGClient.Agent`) so two services/hosts never share one SQLite file.
- Graceful shutdown: service stop cancels loops, in-flight HTTP aborts quickly, SQLite closes cleanly; state is durable after every transaction, so kill/power loss mid-write is recovered by SQLite WAL + the startup recovery rules in `LOCAL_STATE.md`.
- Device identity: persisted installation GUID + server `pc_id` from first successful `/device/me`. Hardware info collector (portable parts: OS/machine/agent version; Windows parts later): reported in heartbeats as the API's `hardware_info` object.

### 3.2 Enrolment (matches the real API — there is no claim endpoint)

1. Staff create the real PC in Panel and issue a device credential; raw token shown once, handed to the technician.
2. Technician provisions via the kiosk first-run setup wizard (which persists through the running LocalSystem service), or runs `ggclient-agent.exe provision` while `GGClientAgent` is stopped (the CLI reads the token from stdin, never argv, never logged) or uses a one-time protected import file; Agent validates via `GET /device/me`, then stores machine-scoped DPAPI ciphertext (`CRYPTPROTECT_LOCAL_MACHINE`, so the LocalSystem service can decrypt it) + snapshot (pc/tenant/branch/name). Existing v0.3.0 user-scoped token blobs require one re-provision with the updated executable (stop service, provision elevated, restart service); no schema migration is needed.
3. First heartbeat sets server-side `enrolled_at`. Revoked token → 401 → state `credential_invalid`, long backoff, snapshot retained, re-provisioning required. Agent never fabricates a new identity.

### 3.3 API sync and commands (Phase 1)

- Heartbeat ≤30s keeps the PC `available` inside the server's 120s offline threshold.
- Sync cycle stores: PC snapshot (incl. `active_session` for later phases), game assignments (`game_id`, per-install `exe_path`/`launch_args`/`working_dir`, `enabled`, `is_installed`), pending commands, and the workspace cache (`tenant.slug`/`tenant.name`/`branch.name`, schema v3) from `/device/me`. The café name drives `get_status.workspace_name`; sync updates it without overwriting locally saved game paths.
- Command allowlist in Phase 1: `sync_games` → ack success with assignment count. Everything else (`launch_game`, `close_game`, `lock`, `unlock`, `topup_prompt`, `end_session`, unknown strings) → ack **failed** with `result: {"error":"unsupported_in_phase_1", ...}` so Panel shows a truthful failure instead of a forever-pending command. Server command types are free-form, so the Agent allowlist is the security boundary.
- Execute-once + ack-outbox: ack HTTP failure leaves the command `pending` server-side and re-delivered; local execution store prevents double execution, outbox retries acks (see `LOCAL_STATE.md`).

### 3.4 Game execution (Phase 2+)

- Only executables from the latest server assignment snapshot (per-PC install config), resolved and validated (exists, inside the configured path, regular file) by the Agent. Kiosk/IPC/Panel payloads never supply a path at launch time.
- Agent launches in the interactive session, tracks PID + start time, monitors exit, stops (graceful then force) on `close_game`, session end or expiry — confirming exit **before** any session-end call releases reserved time (ordering rule in `LOCAL_STATE.md` §5).
- Installation health = Agent-side validation outcome stored locally and reported in ack `result` payloads; a server health field is a later API change (tracked, not invented).

### 3.5 Kiosk lockdown, staff maintenance and admin CLI (Phase 4/5 backend, implemented)

The Agent owns all OS lockdown state. Portable Orchestration lives in
`ggclient-agent-core::lockdown` behind the `LockdownController` trait; the
Windows implementation lives in `ggclient-platform-windows::lockdown_windows`
(`cfg(windows)`), while a non-Windows build uses `UnsupportedLockdownController`
(mutating actions return `unsupported_platform`, status reports `non_windows`).

**Supported Windows editions.** The Agent reads `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\EditionID`
and accepts `Enterprise`, `EnterpriseS`, `EnterpriseEval`, `Education`,
`IoTEnterprise`, `IoTEnterpriseS` (case-insensitive). `Pro`, `Core`, `Home`
and unknown editions are rejected with `unsupported_edition`; no registry or
account changes are attempted first.

**Mechanisms (Windows, written/compile-checked only).**

| Concern | Mechanism |
|---|---|
| Kiosk account | Local user `GGKiosk` created/normalized with `NetUserAdd`/`NetUserSetInfo`: standard (non-admin) user, `UF_SCRIPT \| UF_DONT_EXPIRE_PASSWD`, not disabled. The password comes from the OS RNG (`BCryptGenRandom`), is zeroized after use and is never persisted, logged or placed in arguments |
| Autologon | Winlogon registry (`AutoAdminLogon`, `DefaultUserName=GGKiosk`, `DefaultDomainName=<computer name>`) plus the LSA `DefaultPassword` secret (`LsaStorePrivateData`); removal clears the LSA secret and sets `AutoAdminLogon=0` |
| Shell Launcher | Assigned Access Shell Launcher CSP through the WMI bridge (`root\cimv2\mdm\dmmap`, `MDM_AssignedAccess.ShellLauncher`), HTML-encoded XML: `DefaultProfile` = `explorer.exe`; kiosk profile fixed GUID `{7D3B9D0B-6D5A-4E3A-9B63-4F1B2A8C9E41}`, `V2 AppType="Desktop" AllAppsFullScreen="true"`, `DefaultAction Action="RestartShell"`, `Config` maps `.\GGKiosk` to that profile. Removal writes `$null` |
| Keyboard Filter | Optional feature `Client-KeyboardFilter` enabled via DISM / `Enable-WindowsOptionalFeature` (may require reboot). WEKF rules via WMI `root\standardcimv2\embedded`: `WEKF_Settings`, `WEKF_PredefinedKey` (fallback `WEKF_CustomKey`) blocking `Ctrl+Alt+Del`, `Ctrl+Shift+Esc`, `Alt+Tab`, `Alt+F4`, `Win+L`. Prior filter state/rules are snapshotted before apply and restored on remove; if the WMI classes are unavailable until a reboot, `keyboard_filter_pending` stays set and startup reconciliation re-applies them |
| Policy snapshot | Registry values under `Policies\System` (`DisableTaskMgr`, `DisableLockWorkstation`, `DisableChangePassword`, `NoLockScreen`) are snapshotted to JSON before apply and restored on remove (present values restored, originally absent values removed) |
| Session control / reboot | WTS session enumeration + `WTSLogoffSession`; reboot via `InitiateSystemShutdownExW` with `SE_SHUTDOWN_NAME` enabled and a planned application/maintenance reason |
| PowerShell | Child processes run `powershell.exe -NoProfile -NonInteractive -EncodedCommand <UTF-16LE base64>`; scripts carrying sensitive material can use stdin; nothing secret is passed in argv; failures are sanitized (first line, control chars stripped, length-capped) |
| Service recovery | `install` registers SCM recovery: `sc.exe failure GGClientAgent reset= 86400 actions= restart/5000/restart/10000/restart/30000` and `failureflag 1` |
| Admin channel | Second named pipe `\\.\pipe\ggclient-agent-admin` with a DACL granting only SYSTEM and Builtin Administrators and client-executable verification against `ggclient-agent.exe`; Unix development endpoint `<state_dir>/admin.sock` with peer-UID check. See `IPC_CONTRACT.md` |

**Operator flow.**

1. Administrator runs `ggclient-agent lockdown apply --kiosk-exe <absolute .exe> [--maintenance-minutes 5..60]`
   (default 15 → `maintenance_duration_s = 900`). The Agent validates the
   edition and path, creates/normalizes `GGKiosk`, resolves its SID, snapshots
   policy registry values, enables `Client-KeyboardFilter`, snapshots/applies
   WEKF rules, applies Shell Launcher CSP, enables autologon and persists the
   `lockdown_state` row (schema v2) with `installed` or `needs_reboot`.
   `lockdown status` reports state, snapshots, maintenance state and platform.
2. On boot, Winlogon autologs on `GGKiosk`, whose shell is the kiosk app via
   Shell Launcher, with Keyboard Filter active. The Agent reconciles startup:
   pending WEKF rules are re-applied and `keyboard_filter_pending` cleared.
3. **Staff or super admin unlock.** From the kiosk, staff submit
   email/password/reason over the kiosk IPC `staff_unlock`; from the customer
   login screen, `Super admin login` opens a password-only dialog over the
   kiosk IPC `superadmin_unlock` (the password is set/updated in GGDesk Panel
   and never configured locally). The Agent calls
   `POST /api/v1/device/staff-unlock` or
   `POST /api/v1/device/superadmin-unlock` with the device token. The API requires
   an active user with the same password, an active membership in the PC's
   tenant (and matching branch for branch-scoped memberships) and permission
   `pcs.manage` or `devices.manage` (owner, manager, technician allowed;
   cashier forbidden). Wrong/invalid/inactive/missing/branch-mismatch
   credentials return 401 `invalid_credentials`; lacking permission returns 403
   `forbidden`. The API writes `device.staff_unlock` or
   `device.staff_unlock.denied` (respectively
   `device.superadmin_unlock`/`device.superadmin_unlock.denied`) audit rows
   (reason category only; never the password) and returns an authorization id,
   staff name (`Super admin` for super admin; `staff_user_id` may be `null`
   when the tenant has no active owner) and expiry. The Agent
   persists `authorized` + `maintenance.unlock_requested` and returns
   `maintenance_pending` to the kiosk **before** the background worker sets
   `AutoAdminLogon=0` and logs off kiosk sessions. Then the state becomes
   `active`, `maintenance.started` is journaled and `started` is sent to
   `POST /api/v1/device/maintenance-event`. No GGDesk auth session or token is
   created.
4. **Maintenance window.** With autologon off, the PC presents the Windows
   sign-in screen. Staff must sign in with an existing **Windows account and
   Windows credentials** (e.g. a local administrator); the GGDesk email/password
   is only the audited authorization and is not a Windows credential.
5. **Relock.** The ~5 s expiry loop (`now >= expires_at`), kiosk `staff_lock`,
   admin `end_maintenance`, or startup reconciliation moves the state to
   `relocking`: restore `AutoAdminLogon=1`, log off non-kiosk interactive
   sessions, clear the maintenance marker and journal/API-report
   `relocked`/`expired` (`maintenance_event` allowlist:
   `started`, `relocked`, `expired`, `failed`), then schedule exactly one
   reboot. The marker is cleared **before** the reboot so an expired window
   found at startup cannot cause a boot loop.
6. **Remove/rollback.** `ggclient-agent lockdown remove` restores the Shell
   Launcher (`$null`), policy registry snapshot and WEKF snapshot, disables
   autologon, clears the LSA `DefaultPassword` secret and marks `inactive` with
   `reboot_required: true`. Any administrator can also roll back manually:
   stop/remove the `GGClientAgent` service (`uninstall`), clear/repair the
   Shell Launcher CSP and Winlogon `AutoAdminLogon`, re-enable Explorer shell
   and remove `GGKiosk` if desired, then reboot. Because `GGKiosk` is a
   standard user, a local administrator can always sign in and undo lockdown.

**Limitations and operational caveats (honest list).**

- **Windows testing:** all Windows OS calls above are compile-checked with
  `x86_64-pc-windows-gnu` only and are **not Windows-tested** in this
  repository. Portable state-machine, trigger/flow, XML/script builders,
  validation, storage migration, API client and IPC behavior are tested on
  Linux with fake clock/controller/API. A real Windows Enterprise/Education VM
  is required to verify the actual Shell Launcher/WEKF/LSA/autologon behavior.
- **Safe Mode / offline physical access:** Safe Mode, recovery environments,
  boot media, firmware settings or direct disk access are not blocked by Shell
  Launcher/Keyboard Filter or the Agent. Use BitLocker/firmware passwords,
  physical locking and standard Windows hardening outside this feature.
- **Local administrators are trusted:** members of `BUILTIN\Administrators`
  (and SYSTEM) can change the DACL/pipe access, disable or uninstall the
  service, edit Winlogon/registry policy, replace the kiosk executable, or
  read/reset the LSA `DefaultPassword` secret. Lockdown deters customers and
  standard users; it is not a defence against a local administrator.
- **Maintenance needs real Windows credentials:** staff authorization only
  disables autologon and drops kiosk sessions; it does not create Windows
  accounts or grant elevation. A person with a valid Windows account on the PC
  must sign in interactively.
- **API dependency:** `staff_unlock` and `superadmin_unlock` require the
  GGDesk API to be reachable (8 s timeout); there is no offline unlock. Denied
  attempts are journaled with reason categories only (never the password or
  email). Rate limits map to `rate_limited`. Wrong super admin passwords map
  to `invalid_credentials` with the same generic copy as staff unlocks.
- **Reboots:** apply/remove require a reboot for some/all settings (feature
  enable, Shell Launcher, policy restore, autologon changes); relock schedules
  one reboot. First apply of Keyboard Filter may land in `needs_reboot` with
  `keyboard_filter_pending` until the service reconciles after reboot.
- **Duration bounds:** per-window authorization is 300–3600 s (default 900 s);
  expiry is checked every ~5 s locally, so relock starts within a few seconds
  of `expires_at`.
- **Kiosk app compatibility:** `staff_unlock`/`superadmin_unlock`/`staff_lock`/`get_lockdown_status`
  remain optional for kiosk builds; older kiosks keep working on the Phase 1
  methods but cannot use the super admin login until updated.

### 3.6 First-run setup and workspace branding

The Agent owns first-run setup state in SQLite schema v3 (`workspace_cache`,
`game_paths`, `local_games`, `workspace_games`; see `LOCAL_STATE.md`) and
exposes five kiosk-only IPC methods (see `IPC_CONTRACT.md`):

1. **Connect workspace** (`setup_connect_workspace`): the kiosk submits the
   workspace slug plus a short-lived 6-digit pairing code (primary), with the
   existing device token as a secondary fallback. For a pairing code the Agent
   calls unauthenticated `POST /device/pair` with `{workspace_slug, code}`,
   then uses the returned raw token for the same `GET /device/me` validation,
   case-insensitive `tenant.slug` match and protected provisioning/caching
   flow as the token fallback. Pairing failures map to generic
   `workspace_connect_failed` errors without storing anything; pairing codes and
   tokens are never logged, journaled or echoed. The café name is immediately
   available via `get_status`.
2. **Game paths** (`get_setup_games`, `setup_set_game_path`): when connected
   the Agent fetches `GET /device/workspace` (caching panel metadata); enabled
   panel games are shown with `path_added` when an effective executable path
   exists. If the panel list is empty, curated default templates (Valorant,
   Counter-Strike 2, GTA V, Fortnite, Apex Legends, Dota 2) are returned with
   `path_added: false`. Saving a path validates it portably (absolute Windows
   drive/UNC or POSIX path, ≤ 512 chars, no control chars/`..`), checks file
   existence on Windows, forwards panel-assigned games to
   `PUT /device/games/{game_id}/installation` when connected, and always keeps
   a local override. Responses never include the stored path.
3. **Complete** (`setup_complete`): requires a connected workspace and at least
   one added path, persists the completed flag and is idempotent. The kiosk
   then transitions to customer sign-in and switches the main window from
   windowed setup to locked fullscreen kiosk presentation (`setup_completed &&
   !needs_setup`); the close guard is active only in kiosk mode.

`list_games` returns only games with an added effective path, so the customer
library is panel-driven plus locally configured template games; sync preserves
local overrides. Café branding in the kiosk top bar is the plain cached café
name from `get_status.workspace_name` (no logo tile or image).

## 4. Kiosk design (Tauri 2 + React/TS, Phase 3+)

- Premium gaming-launcher look (not an admin dashboard): dark-first, strong typography, real game artwork from assignments, clean library grid and prominent remaining-time indicator. Brand-consistent with Panel, visually distinct.
- React/TS frontend talks **only** to Tauri commands implemented in `src-tauri` (`login_customer`, `logout_customer`, `refresh_customer`, `get_agent_status`, `list_games`, `launch_game`, `get_setup_state`, `get_setup_games`, `setup_connect_workspace`, `setup_set_game_path`, `setup_complete`, `staff_unlock`, `superadmin_unlock`, `staff_lock`, `get_lockdown_status`); those commands are the only ones in the Tauri capability allowlist. No Tauri shell plugin, no arbitrary fs access, strict CSP, no remote content.
- **Startup phases** `booting | setup | login | home`: startup calls `get_setup_state` and routes to the `SetupWizard` when `needs_setup`, else to login. Browser previews: `?preview=setup` (wizard), `?preview=home` (seeded home session, unchanged), default (login).
- **Window mode:** the main window starts normal/windowed (decorations, resizable, taskbar, closable) so first-run setup can be configured. `WindowModeState` in the Tauri shell applies locked kiosk presentation (fullscreen, no decorations, non-resizable, skip-taskbar, always-on-top) monotonically only when `setup_completed && !needs_setup`; it syncs from `get_setup_state`, `setup_complete` and `get_agent_status`, with a 3 s background `get_setup_state` poll for the startup race before the service responds. `on_window_event` prevents close only in kiosk mode; transient agent errors after setup cannot reopen or unlock the window.
- **Setup wizard:** Step 1 connects the workspace with slug + numeric 6-digit pairing code (primary), inline validation, helper copy pointing to GGDesk Panel, and a secondary **Use device token instead** toggle revealing the existing password-style device token fallback; success shows café name. Step 2 lists panel/local/default games as cards with artwork/description and a `Path added` or `Add path` badge, inline executable path input + Save with inline errors, and a `Finish setup` primary action disabled until at least one path is added. Neutral white/grey/black chrome; red only for genuine errors; designed to fit 1270×715 and 960×600 without page overflow.
- **Simplified customer login:** sign-in form only (username/email + password + Sign in, inline errors) on a plain dark background, with a small muted **Super admin login** link under Sign in (opens the password-only `SuperAdminDialog`) and a very subtle Staff pill opening the staff maintenance dialog. Super admin success follows the same maintenance overlay path as staff unlock; the password is set in GGDesk Panel, never locally, and is never stored or logged. No marketing hero, artwork panels or brand clutter.
- **Home:** top bar shows the café name as plain text from agent `workspace_name` (gracefully truncated; fallback `GGDesk Station`), station pill, wallet/profile/logout and Staff pill. Library comes only from `list_games`; when empty it shows “No games configured yet, ask staff to add a game path in setup”.
- Customer auth: username/password via existing `POST /auth/customer/login` (password held in memory only, never persisted; token likewise in memory / OS-protected storage if caching is ever needed). QR/PIN is an extension point for a future API credential type — not built against a nonexistent endpoint.
- **Blocker for real sessions:** device-authenticated session start/end endpoints do not exist yet (API gap #1 in `API_AUDIT.md`). Kiosk Phase 3 can build UI + login + catalogue display, but launching into a billable session needs that API work; staff session endpoints must never be called with a customer token.
- Lockdown (Phase 5 backend implemented — §3.5): Assigned Access Shell Launcher CSP custom shell = the Tauri app, Keyboard Filter rules for OS shortcuts, audited Staff Access via API-issued maintenance windows (`staff_*` kiosk IPC, admin pipe), secure relock with one reboot. No kernel driver, no unsupported hacks. Offline allowance/session enforcement remains future work.

## 5. Key invariants (all phases)

1. API is authoritative for money, time and session state; client clocks/traces are advisory.
2. Reserved time is never released while a game the customer can still access is running (stop → confirm exit → end session).
3. Offline: an already-authorised session may continue only within its locally recorded reserved allowance (Phase 5 design, `LOCAL_STATE.md` §6); no new logins/spending/credits offline; queued events reconcile idempotently using server timestamps.
4. Customers cannot bypass enforcement by closing the kiosk: the Agent monitors processes independently and holds the session state; kiosk restart reattaches to Agent state (Phase 3/5).
5. Secrets: device token DPAPI-only at rest (machine-scoped, with the protected state-directory DACL as the access boundary); pairing codes are exchanged once without auth and never stored or logged; customer and staff passwords never persisted, logged, journaled or audited; the kiosk account password is generated via OS RNG and exists only transiently and as the LSA `DefaultPassword` secret; nothing secret in logs, SQLite plaintext, crash dumps or IPC.
6. Every IPC/API command is validated against an allowlist with typed parameters; unknown → rejected/acked-failed, never executed.

## 6. Repository layout (Cargo workspace)

```text
Cargo.toml                     workspace
crates/
  ggclient-api/                typed device API client (reqwest/serde)      Phase 1
  ggclient-agent-core/         enrolment, heartbeat, sync, commands, backoff Phase 1
  ggclient-agent-storage/      rusqlite state, migrations, DPAPI file glue  Phase 1
  ggclient-platform-windows/   SCM service host, DPAPI, HW info, pipe ACL   Phase 1 (cfg windows)
  ggclient-ipc/                protocol DTOs + pipe server/client traits    Phase 1
apps/
  ggclient-agent/              binary: service + provision/install modes     Phase 1
  ggclient-kiosk/              Tauri 2 app (src-tauri) + React/TS ui/        Phase 3+
docs/                          ARCHITECTURE, API_AUDIT, IPC_CONTRACT, LOCAL_STATE, OPERATIONS
.github/workflows/             windows CI (build + test agent)               Phase 1
```

## 7. Implementation plan

| Phase | Scope | Gate |
|---|---|---|
| **1. Agent foundation** | Workspace + crates above; service skeleton (SCM + console dev mode); provisioning with DPAPI storage; heartbeat + backoff; `/device/me` sync incl. assignments; command store/outbox (`sync_games`); IPC server (`ping`, `get_status`); SQLite WAL + migrations + recovery; tracing JSON logs; `cargo test` green on Linux; Windows-target compile check | Implemented; portable Linux-tested, Windows code compile-checked only |
| 2. Game execution | Assignment validation, health reporting, `list_games`/`launch_game` via IPC; first-run setup game paths + workspace cache; process-tree monitoring/stop remains future work | Partially implemented (launch + health + cached catalogue filtered to configured paths, setup wizard); no monitoring/stop yet |
| 3. Kiosk foundation | Tauri 2 + React/TS UI, customer login, catalogue, launch via IPC, session display; **needs API device-session endpoints** | Kiosk app present in `apps/ggclient-kiosk`, with windowed first-run setup/kiosk transition and a Windows NSIS kiosk+agent installer bundle (written/cross-checked, not run on Windows); device-session endpoints still absent |
| 4. Staff Access | Staff auth via API (`POST /device/staff-unlock`, permission/branch checks, audit), super admin unlock (`POST /device/superadmin-unlock`, Panel-managed password, audit), `device/maintenance-event`, kiosk `staff_unlock`/`superadmin_unlock`/`staff_lock`/`get_lockdown_status`, admin `end_maintenance`, schema v2, portable state machine | Backend + kiosk login UI implemented; portable Linux-tested, Windows OS effects compile-checked only |
| 5. Resilience & lockdown | Offline allowance, ordered end-session, reconciliation; Shell Launcher/Assigned Access, Keyboard Filter, Winlogon autologon + LSA secret, WTS logoff, reboot, admin pipe/CLI, SCM recovery | Lockdown backend implemented (Windows code compile-checked only, not Windows-tested); offline allowance/reconciliation still not implemented |

Resourcing note: Phase 1 (Rust Agent) maps to **Engineer Backend**; the Tauri/React Kiosk (Phase 3+) maps to **Engineer Frontend**. No other agents write code in this repo.
