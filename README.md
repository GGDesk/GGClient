# GGClient Agent (Phase 1 + auto-update + staff maintenance / kiosk lockdown)

Rust Windows service / console agent for GGDesk client PCs (workspace version
`0.2.0`). Phase 1 covers the agent foundation: device provisioning with
protected credential storage, heartbeating with backoff, `/device/me` state
sync, the execute-once command pipeline and local authenticated IPC (including
the cached `list_games` snapshot). The auto-update follow-up adds portable
update checking/staging/swap core, an isolated agent update loop, Windows
service restart orchestration and a tagged GitHub release workflow. The Phase 4
and Phase 5 backend adds audited staff maintenance (API authorization, kiosk
IPC `staff_unlock`/`superadmin_unlock`/`staff_lock`/`get_lockdown_status`) and Windows kiosk
lockdown (Assigned Access Shell Launcher, Keyboard Filter, Winlogon autologon,
WTS logoff, relock reboot, admin-only IPC channel and `lockdown` CLI). The
customer-facing kiosk app lives in `apps/ggclient-kiosk/` (its own Tauri 2 +
React/TypeScript workspace, not a member of the root workspace) and now includes
the first-run setup wizard, café branding from the agent workspace cache,
simplified customer sign-in and a library filtered to games with configured
paths. The Windows NSIS installer bundles both the kiosk and the agent service.
Host-side game monitoring/stop, the Tauri updater, kiosk in-app auto-update,
offline enforcement and code signing remain later phases.

> **Verification status:** portable logic (API client, IPC, storage migration,
> maintenance state machine, XML/PowerShell builders, validation) is tested on
> Linux. All Windows OS operations for lockdown are written and compile-checked
> for `x86_64-pc-windows-gnu` only and have **not been run on a real Windows
> host**. See [Windows-only behavior not yet verified on Windows](#windows-only-behavior-not-yet-verified-on-windows).

## Workspace layout

```text
GGClient/
├── Cargo.toml / Cargo.lock        workspace (Rust stable, edition 2021, version 0.2.0)
├── apps/ggclient-agent/           binary: service/console host, provision, status, lockdown CLI, update-check, install
├── apps/ggclient-kiosk/           Tauri 2 + React/TS customer kiosk app + Windows NSIS installer hooks (own workspace; see its README)
├── crates/
│   ├── ggclient-api/              typed /api/v1/device client (reqwest + rustls)
│   ├── ggclient-agent-core/       config, heartbeat/backoff, sync, command pipeline, kiosk/admin IPC handlers, first-run setup + default game templates, update loop, lockdown/maintenance state machine
│   ├── ggclient-agent-storage/    SQLite WAL state, migrations, token file, corruption recovery
│   ├── ggclient-updater/          portable auto-update core: manifests, GitHub releases, SemVer, HTTPS policy, bounded download + SHA-256, staging, swap/rollback, restart orchestration
│   ├── ggclient-ipc/              framing, dispatch, Unix dev socket, Windows named-pipe server
│   └── ggclient-platform-windows/ DPAPI, state-dir ACL hardening, SCM service host + recovery, Windows restart helper, global mutex, hardware info, portable lockdown builders + Windows lockdown controller (Shell Launcher, WEKF, Net/LSA/WTS/shutdown)
├── .github/workflows/windows.yml  existing Windows CI (fmt, clippy, test, release build; unchanged)
├── .github/workflows/release.yml  tagged/manual Windows release build + SHA-256 asset + GitHub release
├── .github/workflows/windows-kiosk.yml  Windows kiosk + agent NSIS installer build (raw binaries + checksums)
└── docs/                          architecture, IPC contract, local state, API audit (binding specs)
```

Portable crates build and are tested on Linux. Windows-only code is isolated
behind `cfg(windows)` and traits. `ggclient-agent-core` does not depend on
`ggclient-platform-windows`; the binary wires the platform pieces in.
`ggclient-updater` was added as its own portable crate (not folded into
`ggclient-agent-core`) to isolate network, checksum, staging, swap/rollback and
restart-orchestration logic and keep agent-core's dependency surface clean. It
uses only existing workspace dependencies (`reqwest`/rustls, `sha2`, `hex`,
`serde`, `url`, `tokio` with the `fs` feature added, `tracing`,
`async-trait`); no new third-party dependency was added.

## Prerequisites

- Rust stable (tested with `rustc 1.100.1`).
- A working C compiler for the bundled SQLite (`libsqlite3-sys`): MSVC Build
  Tools on Windows, `cc`/gcc on Linux. On the Linux delivery host, which had no
  system C headers, a Zig 0.17.1 `cc` wrapper was used to compile; a normal
  developer machine does not need that wrapper.
- Windows service commands (`install`, `uninstall`) require an elevated shell.

## Build and test

```bash
cargo build --release -p ggclient-agent
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

The release binary is `target/release/ggclient-agent.exe` on Windows (or
`target/release/ggclient-agent` on Linux). Windows-target compile checking
from Linux (with the `x86_64-pc-windows-gnu` target and a Zig cross `cc`) was
also run with `cargo check` and `cargo clippy --target x86_64-pc-windows-gnu`;
linking/running the `.exe` was not completed on this Linux host. See
[Windows-only behavior not yet verified](#windows-only-behavior-not-yet-verified).

The release workflow (`.github/workflows/release.yml`) builds on
`windows-latest` for tag pushes matching `v*.*.*` or manual
`workflow_dispatch` runs with a `tag` input, generates
`ggclient-agent.exe.sha256`, and publishes the executable and checksum asset
with `softprops/action-gh-release@v2`. Agents and tags/commits are created by
the maintainer, not by this workspace; the existing `windows.yml` workflow is
untouched.

## Configuration

The binary looks for configuration in this order:

1. `GGDESK_CONFIG` path, if set;
2. `./agent.toml` if it exists;
3. `%ProgramData%\GGClient\agent.toml` on Windows;
4. `./agent.toml` (missing file means defaults, but the API URL must still be
   supplied by the file or environment).

`agent.toml` is strict: unknown fields are rejected. Environment variables
`GGDESK_API_BASE_URL` and `GGDESK_STATE_DIR` override the file; update
settings can also be overridden with the `GGCLIENT_*` variables below.

```toml
api_base_url = "https://ggdesk.example.com" # or ".../api/v1"; http/https, no query/fragment/credentials
# state_dir = 'C:\ProgramData\GGClient'      # default on Windows; ./state on Linux
heartbeat_interval_s = 30
sync_interval_s = 30
min_backoff_s = 1
max_backoff_s = 60
credential_invalid_backoff_s = 300
jitter_fraction = 0.2
log_max_files = 7
auto_update = true                           # default true
update_interval_s = 86400                    # default 24 h; clamped to >= 3600 when normalized
# update_url = "https://updates.example.com/ggclient/manifest.json" # custom manifest overrides GitHub
# update_repo = "GGDesk/GGClient"            # GitHub owner/repo override (default shown)
# pipe_name = '\\.\pipe\ggclient-agent'      # Windows named pipe (default shown)
# kiosk_sid = 'S-1-5-21-...'                 # optional SID granted access to the pipe
# kiosk_exe = 'C:\Program Files\GGDesk Kiosk\ggclient-kiosk.exe' # optional expected pipe client
```

Validation ranges: heartbeat/sync 1–3600 s, backoff 1–3600 s with
`max_backoff_s >= min_backoff_s`, credential-invalid backoff 1–86400 s,
`jitter_fraction` 0.0–0.5, `log_max_files` 1–365. `pipe_name` must start with
`\\.\pipe\`. `update_url` must be HTTPS except localhost development HTTP
(`localhost`, `127.0.0.1`, `::1`), with no embedded credentials. `update_repo`
must be `owner/repo` with safe characters. `api_base_url` defaults to empty so
an unconfigured install fails clearly.

### Auto-update environment variables

| Variable | Default | Behavior |
| --- | --- | --- |
| `GGCLIENT_AUTO_UPDATE` | `true` | Enables the periodic update loop. Accepts `true`/`false`, `1`/`0`, `yes`/`no`, `on`/`off` (case-insensitive); blank keeps the current/default value; anything else is a hard config error. |
| `GGCLIENT_UPDATE_INTERVAL_S` | `86400` | Seconds between update checks after the first check. Non-integer values are a hard config error; values below `3600` are clamped to `3600`. |
| `GGCLIENT_UPDATE_URL` | unset | Custom update manifest URL (takes precedence over GitHub Releases). Must pass the HTTPS/localhost policy; blank unsets it. |
| `GGCLIENT_UPDATE_REPO` | `GGDesk/GGClient` | GitHub `owner/repo` override for the Releases API. Blank falls back to the default. |
| `GGCLIENT_GITHUB_TOKEN` | unset | Optional bearer token for GitHub API and asset downloads with a repo override/private repo. Supplied only via environment (never `agent.toml`), must not be blank or contain whitespace/control characters. |

`update_url`, `update_repo` and `github_token` are redacted as `<redacted>` in
`Config` `Debug` output; `UpdateSource`/`SecretToken` `Debug` output redacts
them too, and none of these values are logged or included in update-check
JSON. `GGCLIENT_GITHUB_TOKEN` is not serialized into config. Tests assert the
token is absent from captured JSON logs and that `github_token` in
`agent.toml` is rejected as an unknown field.

## Commands

| Command | Description |
| --- | --- |
| `ggclient-agent provision` | Read a device token from stdin, validate it with `GET /device/me`, then persist the encrypted token, snapshot and assignments. Stop the running agent first; the single-instance guard prevents provisioning while it runs. |
| `ggclient-agent status` | Send IPC `ping` and print the result as pretty JSON. Uses the Unix dev socket on Linux or the named pipe on Windows. |
| `ggclient-agent lockdown status` | Admin IPC `lockdown_status`; print the full lockdown/maintenance status JSON. Requires elevation on Windows (`admin` pipe) or the same UID on Linux (`admin.sock`). |
| `ggclient-agent lockdown apply --kiosk-exe <absolute .exe> [--maintenance-minutes <5..60>]` | Admin IPC `lockdown_apply`; install/repair kiosk lockdown. Minutes default to `15` (900 s); the CLI converts to the `maintenance_duration_s` range `300..3600`. `--kiosk-exe` must be an absolute Windows path ending in `.exe` with no `..`/quotes/control characters. |
| `ggclient-agent lockdown remove` | Admin IPC `lockdown_remove`; restore snapshots, clear Shell Launcher and autologon/LSA secret, mark `inactive` (`reboot_required: true`). |
| `ggclient-agent lockdown end-maintenance` | Admin IPC `end_maintenance`; end an authorized/active maintenance window and trigger relock (`{state: "relocking"}`), or return `no_active_maintenance` when idle. |
| `ggclient-agent lockdown ...` errors | Clear errors for service not running, permission denied, timeout, unsupported platform/edition, invalid kiosk exe, lockdown not installed and maintenance active. |
| `ggclient-agent update-check` | Check the configured update source (custom manifest or GitHub Releases latest stable), download + SHA-256 verify + stage a newer executable if available, and print exactly one JSON object. Never swaps/applies or restarts; there is no `--apply` flag. Exit code is `0` even when an update is available or a runtime/check error is recorded in `error`; nonzero only for hard configuration/startup errors. |
| `ggclient-agent run` (alias `console`) | Run the agent in the foreground (Ctrl-C to stop). On Linux this is the development mode (Unix socket + `dev-secret-file` protector). |
| `ggclient-agent service` | Windows Service entry point (SCM dispatcher). On Linux returns an explicit unsupported error. |
| `ggclient-agent install` (alias `--install`) | Register the `GGClientAgent` Windows service (elevated); re-running updates an existing registration for upgrades. |
| `ggclient-agent uninstall` (alias `--uninstall`) | Stop and delete the `GGClientAgent` Windows service (elevated). |
| `ggclient-agent help` / `--help` / `-h` | Usage. |
| `ggclient-agent version` / `--version` / `-V` | Version. |

`provision` never accepts the token in argv and does not log it. The token is
trimmed; empty or control-character input is rejected, as is any token that
`GET /device/me` does not accept. A rejected token leaves existing state
untouched. The command prints a JSON summary containing the non-secret
fingerprint (first 16 hex characters of SHA-256), PC/tenant/branch/name, API
URL, provisioning timestamp and state directory.

Example (PowerShell, Windows):

```powershell
# Stop the service before re-provisioning if it is already installed/running.
# The all-in-one installer starts GGClientAgent automatically.
Stop-Service GGClientAgent -ErrorAction SilentlyContinue
Get-Content .\device-token.txt -Raw | .\ggclient-agent.exe provision
Remove-Item .\device-token.txt
Start-Service GGClientAgent
# Alternatively, use the kiosk first-run setup wizard while the service runs.
```

Example (Linux development):

```bash
export GGDESK_API_BASE_URL=http://127.0.0.1:8000/api/v1
export GGDESK_STATE_DIR=$PWD/dev-state
printf '%s\n' "$GGDESK_DEVICE_TOKEN" | ./target/debug/ggclient-agent provision
./target/debug/ggclient-agent run &
./target/debug/ggclient-agent status
```

### Windows service lifecycle

```powershell
# Elevated PowerShell
.\ggclient-agent.exe install
Start-Service GGClientAgent
.\ggclient-agent.exe status

# Upgrade/re-provision: stop service, replace/provision as needed, then start.
# Re-running `install` updates the existing service registration in place.
Stop-Service GGClientAgent
.\ggclient-agent.exe install
Start-Service GGClientAgent
```

The Windows NSIS installer performs this registration and start automatically
(see [Windows all-in-one installer](#windows-all-in-one-installer)).

Service registration uses `sc.exe` with `GGClientAgent` (`GGClient Agent`
display name) and `start= auto` (`"<exe path>" service` as binPath). On an
existing service `install` stops it (best effort) and runs `sc.exe config` with
the same values instead of failing. Install also registers SCM recovery with
`sc.exe failure GGClientAgent reset= 86400 actions= restart/5000/restart/10000/restart/30000`
and `failureflag 1`, so the kiosk guard restarts after a crash. Service mode
relies on `%ProgramData%\GGClient\agent.toml` or `GGDESK_CONFIG`/environment
overrides visible to the service account.

## State directory

Default: `%ProgramData%\GGClient` on Windows, `./state` on Linux development.
Overridable by `state_dir` or `GGDESK_STATE_DIR`.

```text
state-dir/
├── agent.db                  SQLite database (WAL while open; schema v3 with setup / workspace cache + lockdown_state)
├── agent.db-wal / -shm       SQLite WAL files while the agent is running
├── agent.db.broken-<UTC ts>  Corrupt database moved aside during recovery
├── device-token.dpapi        Protected token file: machine-scoped DPAPI ciphertext
│                             on Windows (CRYPTPROTECT_LOCAL_MACHINE);
│                             gated dev-secret-file ciphertext on Linux only
├── agent.lock                Single-instance lock file (Linux dev only; Windows uses Global\GGClient.Agent)
├── agent.sock                Kiosk Unix IPC socket (Linux dev only; mode 0600; removed on clean shutdown)
├── admin.sock                Admin Unix IPC socket (Linux dev only; mode 0600; same-UID check)
├── logs/
│   ├── agent.YYYY-MM-DD.jsonl Rolling structured JSON logs (daily rotation, max_log_files retained)
│   └── update-restart.jsonl  Windows detached restart helper structured JSONL (created during update apply)
└── updates/
    └── <version>/
        ├── ggclient-agent.new.exe.part   In-progress download (removed on failure or successful verification)
        └── ggclient-agent.new.exe        SHA-256-verified staged executable; trusted as ready only after verification
```

The update executable lives at
`<state_dir>/updates/<version>/ggclient-agent.new.exe` and is never exposed as
`staged_path` until the SHA-256 matches. During a Windows apply, the running
executable in its install directory is renamed to
`ggclient-agent.old-<current_version>` and the staged executable is renamed
into place; the backup is restored on swap or restart failure.

`agent.db` stores the provisioning record, PC snapshot, game assignments,
commands, ack outbox, `api_state` backoff counters, the local `journal` (audit
of lifecycle/IPC/command/maintenance events), key-value metadata including
`installation_id`, `workspace_cache` (cached café/workspace identity),
`game_paths`/`local_games`/`workspace_games` (first-run setup game paths and
panel workspace metadata, schema v3), and the single-row `lockdown_state` with
policy/keyboard-filter snapshots and maintenance state (schema v2). Existing v1
and v2 databases migrate in place preserving all rows. The raw device token is **never** stored
in SQLite, config or logs; only the protected file contains ciphertext and only
its fingerprint is shown/recorded. Staff passwords are never stored, journaled
or logged, and the generated `GGKiosk` password is never persisted at all (see
`docs/LOCAL_STATE.md`). On Linux, the dev fallback writes its file with mode
`0600` and logs a loud startup warning; it is not production protection.

On startup, a corrupt/unreadable database is moved to
`agent.db.broken-<timestamp>` and a fresh database is created; the token file
is left in place so a provisioned token can still be read. A journal entry
`storage.corrupt_recovered` records the recovery.

### Windows state-directory ACL hardening

On Windows, the `provision` path and both `service` and `run`/`console`
startup paths create/ensure the state directory (`%ProgramData%\GGClient` by
default) and call `harden_directory_acl(path)` before logs, SQLite or the
credential file are opened. `harden_directory_acl` (in
`ggclient-platform-windows`) uses `SetEntriesInAclW` and
`SetNamedSecurityInfoW` with `DACL_SECURITY_INFORMATION |
PROTECTED_DACL_SECURITY_INFORMATION` to replace the directory DACL with a
protected DACL. Inherited ACEs are removed and the only explicit allow ACEs
are:

- `NT AUTHORITY\SYSTEM` (`S-1-5-18`): full control (`FILE_ALL_ACCESS`,
  `icacls` `(F)`).
- `BUILTIN\Administrators` (`S-1-5-32-544`): full control (`(F)`).
- The current process token user SID (the provisioning account, console user
  or service account): Modify = read + write + execute + delete
  (`FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE`,
  mask `0x001301BF`, `icacls` `(M)`). If the token user is LocalSystem or the
  Builtin Administrators SID, that duplicate lower-rights ACE is omitted
  because the existing full-control ACE already covers it.

Every ACE carries `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE`
(`(OI)(CI)`). `SetNamedSecurityInfoW` propagates the inheritable ACEs to
existing child objects, and new children inherit when created, so `logs/`,
`agent.db` and its WAL/SHM files, and `device-token.dpapi` inherit the
restricted directory DACL. The DPAPI protector (`DpapiProtector`) encrypts
with machine-scoped DPAPI (`CRYPTPROTECT_LOCAL_MACHINE` plus
`CRYPTPROTECT_UI_FORBIDDEN` and the fixed `APP_ENTROPY`) so a token provisioned
by an elevated administrator can be decrypted by the service running as
LocalSystem (or a dedicated service account); a user-scoped blob cannot.
`device-token.dpapi` still contains DPAPI ciphertext, never plaintext or a
password, and the restricted ACL is what limits which Windows identities can
read the ciphertext file. Ownership and the SACL are not changed.

Failure policy:

- `provision` and Windows `service` mode are **fail-fast**. Any ACL error
  propagates as the typed `AclError` (operation and Windows error/HRESULT
  code). `provision` prints it on stderr and exits nonzero without opening
  logs, SQLite or the token file; Windows `service` mode returns the error to
  the SCM host and refuses to run the agent without opening state files.
- `run`/`console` dev mode is **warn-continue**. It prints and logs the
  `AclError` at error level (including a loud warning on stderr), then
  continues so local development can proceed even when ACL updates are not
  permitted.
- Non-Windows builds provide the same `harden_directory_acl(path)` signature
  as a logged no-op (`state-directory ACL hardening is Windows-only`) and
  this `windows-only-noop` outcome is also recorded in startup logs.

Expected `icacls`-style output on a fresh provision run as an administrator
(domain/account names vary; when the service runs as LocalSystem the third
line is absent because it duplicates SYSTEM):

```text
C:\ProgramData\GGClient NT AUTHORITY\SYSTEM:(OI)(CI)(F)
                        BUILTIN\Administrators:(OI)(CI)(F)
                        CONTOSO\admin-user:(OI)(CI)(M)
```

If the service is configured under a dedicated account, startup as that
service account re-applies the DACL using its token user SID, so that account
appears as the third `(OI)(CI)(M)` entry. There must be no `(I)` inherited
entries on the directory itself and no `Users`, `Authenticated Users`,
`Everyone` or other allow ACEs. `icacls` on
`device-token.dpapi` (and other files/directories below `GGClient`) should show
only the same identities marked as inherited `(I)`, with `(F)`/`(F)`/`(M)`
rights.

Manual verification steps on a real Windows test host (elevated PowerShell):

```powershell
# 1. Build on Windows, configure the API URL, and provision as an elevated
#    administrator (or as the intended dedicated service account).
cd C:\path\to\GGClient
$env:GGDESK_API_BASE_URL = 'https://ggdesk.example.test/api/v1'
Get-Content .\device-token.txt -Raw | .\ggclient-agent.exe provision

# 2. Inspect the directory and credential-file DACLs.
icacls "$env:ProgramData\GGClient"
icacls "$env:ProgramData\GGClient\device-token.dpapi"
# Expect directory: SYSTEM (F), Administrators (F), and the provisioning
# user (M), all with (OI)(CI), with no inherited (I) entries.
# Expect token file: the same ACEs inherited (I), in particular no Users /
# Authenticated Users / Everyone; DPAPI ciphertext remains unchanged.

# 3. Service startup re-hardens for the service token user. The default
#    install runs as LocalSystem; for a dedicated account configure that
#    service account first, then start the service.
.\ggclient-agent.exe install
Start-Service GGClientAgent
icacls "$env:ProgramData\GGClient"
icacls "$env:ProgramData\GGClient\device-token.dpapi"
# Expect SYSTEM (F) and Administrators (F) when running as LocalSystem, or
# those two plus the dedicated service account (M) when configured with one.
# No inherited entries remain on the directory; the token file inherits the
# restricted DACL.

# 3b. Confirm the LocalSystem service decrypted the machine-scoped token:
#     no WARN "device token unavailable" / "DPAPI CryptUnprotectData failed"
#     in the newest agent log, and status/kiosk no longer reports
#     needs_provisioning.
$log = Get-ChildItem "$env:ProgramData\GGClient\logs" -Filter "agent.*.jsonl" |
  Sort-Object LastWriteTime -Descending | Select-Object -First 1
Get-Content $log.FullName -Tail 30
.\ggclient-agent.exe status

# 4. As an unprivileged standard user (new non-elevated PowerShell/CMD):
#    attempt to read the token file and list the state directory.
Get-Content -LiteralPath "$env:ProgramData\GGClient\device-token.dpapi"
# Expected error: Access to the path 'C:\ProgramData\GGClient\device-token.dpapi' is denied.
cmd /c type "%ProgramData%\GGClient\device-token.dpapi"
# Expected output: Access is denied.
```

For the failure policy, an ACL failure (for example running `provision` or
the service as an account without `WRITE_DAC` on an existing directory) must
fail with `state-directory ACL hardening failed ...`; `provision` exits
nonzero, Windows `service` mode refuses to start, and in contrast
`ggclient-agent.exe run` logs the error loudly and continues.

**Upgrading from v0.3.0 (user-scoped token blobs).** Existing
`device-token.dpapi` files from v0.3.0 were written without
`CRYPTPROTECT_LOCAL_MACHINE`, so they are tied to the Windows account that ran
`provision` and the LocalSystem service cannot decrypt them (observed on a
clean Windows 11 Enterprise VM as `CryptUnprotectData failed: The system
cannot find the path specified. (0x80070003)`). After installing the updated executable, stop the
`GGClientAgent` service (the all-in-one installer starts it), re-run
`ggclient-agent.exe provision` once from an elevated administrator prompt with
the same raw device token on stdin, and start the service again:
that overwrites both `device-token.dpapi` and the `provisioning` row's
`token_ciphertext` with machine-scoped ciphertext. No SQLite schema migration
is required and the device does not need a new API credential. Alternatively,
the kiosk first-run setup wizard re-runs the same provisioning flow while the
LocalSystem service is running. A legacy user-scoped blob remains decryptable
only by the Windows account that created it (for example if the service is
configured under that account), not by LocalSystem.

## Windows all-in-one installer

`.github/workflows/windows-kiosk.yml` builds the agent release first with the
static MSVC CRT (`RUSTFLAGS="-C target-feature=+crt-static"`), stages
`ggclient-agent.exe` into `apps/ggclient-kiosk/src-tauri/resources/`, and builds
the Tauri NSIS installer with `tauri.windows.conf.json`. The workflow uploads
the installer and its SHA-256, plus raw `ggclient-kiosk.exe` and
`ggclient-agent.exe` with checksums. A local Tauri build requires staging the
agent binary into that resources path first; the binary is gitignored.

The NSIS installer runs elevated (`installMode: perMachine`, default kiosk
directory `%ProgramFiles%\GGDesk Kiosk`) and uses
`src-tauri/windows/installer-hooks.nsh`:

- Installs `ggclient-kiosk.exe` and its resources, and copies
  `ggclient-agent.exe` plus `agent.toml.example` into
  `%ProgramFiles%\GGClient`.
- On first install only, seeds `%ProgramData%\GGClient\agent.toml` from the
  template (default `api_base_url = "https://ggapi.sparklee.space/api/v1"`),
  then appends `kiosk_exe` for the installed kiosk path and `kiosk_sid` for the
  installing user so first-run setup works from an unelevated kiosk. Existing
  administrator config is never overwritten; `lockdown apply` later records the
  dedicated kiosk account SID/path in state, which overrides these config
  values. When the installer is run as SYSTEM (for example by an MDM/silent
  machine job), the seeded `kiosk_sid` is SYSTEM's SID rather than the
  interactive user's; for unattended deployments set `kiosk_sid` (and
  `kiosk_exe`) to the station's kiosk account in
  `%ProgramData%\GGClient\agent.toml`, or run `lockdown apply` first.
- Registers (idempotently updating on upgrade) and starts the `GGClientAgent`
  LocalSystem service. Upgrades stop the running service and kiosk before
  replacing binaries; service registration/start failures are logged, shown to
  interactive installers, and set installer exit code 2.
- Uninstall stops/removes the kiosk and `GGClientAgent` service, and removes
  the `%ProgramFiles%\GGClient` agent binary/template, while preserving
  `%ProgramData%\GGClient` state and `agent.toml`.

The installer does not provision a device. Provision through the kiosk
first-run setup wizard or with the CLI while the service is stopped, then apply
lockdown (see below). Installer execution, window transition and service
startup still need verification on a real Windows host; Linux checks only
cover the Rust/Tauri code and workflow/YAML.

## First-run setup, café branding and filtered game library

The station can be set up from the kiosk itself; the `ggclient-agent provision`
CLI remains supported and writes the same provisioning + workspace cache.

1. **Startup routing and window mode.** The kiosk calls `get_setup_state` on
   launch. When `needs_setup` is true it shows the two-step `SetupWizard`;
   otherwise it shows customer sign-in. The window starts windowed with normal
   decorations/taskbar (closable during setup). Only after provisioning and
   setup completion does the shell switch the main window to borderless
   fullscreen, always-on-top, non-resizable, skip-taskbar locked presentation;
   that transition is monotonic and also polled in the background in case the
   agent becomes ready after launch. The `CloseRequested` guard applies only in
   kiosk mode. Once `setup_complete` succeeds, setup is permanently marked
   complete (idempotent on re-run) and the kiosk transitions to login.
   Maintenance/lockdown overlay restoration on reload is unchanged.
2. **Connect workspace.** Staff enter the workspace slug and either the
   short-lived 6-digit pairing code generated in GGDesk Panel (primary) or,
   behind the secondary **Use device token instead** toggle, the legacy device
   token. For a pairing code the agent calls unauthenticated
   `POST /device/pair` with `{workspace_slug, code}` and then runs the returned
   raw token through the same `GET /device/me` validation. The agent requires
   `tenant.slug` to match the slug case-insensitively and rejects any mismatch
   or invalid credential with the generic `workspace_connect_failed` without
   storing anything. On success the existing `provision()` flow persists the
   protected token and caches tenant slug/name/branch; the wizard shows the
   café name from the validated tenant. Pairing codes and tokens are never
   logged, journaled or echoed. `get_status` exposes `workspace_name`
   (café/tenant name, falling back to `GGDesk Station` only when unknown),
   `needs_setup` and `setup_completed`; sync refreshes the cached café name
   without overwriting local paths.
3. **Game paths.** Step 2 lists games from `get_setup_games`: when connected
   the agent calls `GET /device/workspace` and returns enabled panel games
   with `path_added` true when an effective executable path exists. When the
   panel list is empty it returns six curated default templates (Valorant,
   Counter-Strike 2, GTA V, Fortnite, Apex Legends, Dota 2) with
   `path_added: false` unless configured locally. Each card has an inline
   executable path input; Save validates the path (absolute Windows drive/UNC
   or POSIX for dev, 1–512 chars, no control chars or `..`, Windows existence
   check — compile-checked only here, with an injectable path checker tested
   portably). Panel-assigned games are forwarded to
   `PUT /device/games/{game_id}/installation` while connected and always kept
   as a local override (`path_source: "panel"`); default/local templates or
   offline saves persist locally (`path_source: "local"`). The stored path is
   never returned to the webview, logged or journaled. `Finish setup` stays
   disabled until at least one path is added; `setup_complete` requires a
   connected workspace and ≥ 1 added path.
4. **Customer library.** `list_games` returns only games with an added
   effective path — panel-assigned games with a panel/device/local path or
   locally configured template games. When none are configured the kiosk shows
   “No games configured yet, ask staff to add a game path in setup”.
5. **Kiosk UI.** The login screen is just the sign-in form on a plain dark
   background with a small muted **Super admin login** link under Sign in
   (password-only dialog using the GGDesk Panel super admin password, never
   configured locally) and a subtle Staff pill (maintenance reachable from
   sign-in).
   The home top bar shows the café name as plain words (no logo tile/image,
   truncated gracefully) from agent `workspace_name`; the library comes only
   from `list_games`. Red is reserved for genuine errors.

Full design and limitations: [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) §§3.5–3.6,
[`docs/IPC_CONTRACT.md`](docs/IPC_CONTRACT.md), and
[`docs/LOCAL_STATE.md`](docs/LOCAL_STATE.md).

## Kiosk lockdown, audited staff maintenance and admin CLI

### Requirements

- **Windows edition:** Enterprise, EnterpriseS, EnterpriseEval, Education,
  IoTEnterprise or IoTEnterpriseS (case-insensitive `EditionID`). Pro/Core/Home
  and unknown editions are rejected with `unsupported_edition` before any
  account/registry change is attempted. Linux development builds run the
  portable paths and return `unsupported_platform` for mutating actions; status
  reports `platform: "non_windows"`.
- **Agent:** Windows service installed and provisioned (`install` /
  `Start-Service GGClientAgent`); the API must be reachable for staff unlock.
  The CLI must run elevated so it can open the admin pipe as SYSTEM/Builtin
  Administrators and pass the agent-executable process check.
- **Maintenance sign-in:** staff unlock authorizes an audited maintenance
  window and removes autologon; it does **not** create a Windows account or
  Windows session. Someone must sign in at the Windows sign-in screen with an
  existing Windows account and Windows credentials (for example a local
  administrator).
- **Each PC needs kiosk and admin setup once:** the kiosk executable path must
  be an absolute `.exe` path on that PC (the installer installs
  `%ProgramFiles%\GGDesk Kiosk\ggclient-kiosk.exe` by default).

### Operator setup

```powershell
# Elevated PowerShell, on a supported Windows edition.
# 0. Run the all-in-one installer first: it installs the kiosk under
#    %ProgramFiles%\GGDesk Kiosk, installs %ProgramFiles%\GGClient\ggclient-agent.exe,
#    seeds %ProgramData%\GGClient\agent.toml and starts GGClientAgent.
#    Complete first-run setup either in the windowed kiosk wizard (recommended)
#    or via CLI provisioning below (stop the running service first).

# 1. Optional CLI provisioning (token via stdin; see Commands above).
Stop-Service GGClientAgent
Get-Content .\device-token.txt -Raw | "$env:ProgramFiles\GGClient\ggclient-agent.exe" provision
Remove-Item .\device-token.txt
Start-Service GGClientAgent

# 2. Apply kiosk lockdown using the installed kiosk path (customize if you
#    chose a different install directory). Default maintenance is 15 minutes.
& "$env:ProgramFiles\GGClient\ggclient-agent.exe" lockdown apply --kiosk-exe "$env:ProgramFiles\GGDesk Kiosk\ggclient-kiosk.exe" --maintenance-minutes 15

# 3. Inspect status; reboot when reboot_required is true (first Keyboard Filter
#    enable may land in needs_reboot with keyboard_filter_pending).
& "$env:ProgramFiles\GGClient\ggclient-agent.exe" lockdown status
Restart-Computer
```

Expected after reboot: Windows autologs on the standard local user `GGKiosk`;
Assigned Access Shell Launcher starts only the kiosk executable; Keyboard
Filter blocks `Ctrl+Alt+Del`, `Ctrl+Shift+Esc`, `Alt+Tab`, `Alt+F4` and
`Win+L`; the agent reconciles startup (re-applies pending WEKF rules if
needed). `lockdown status` returns state, snapshots present/pending flags,
maintenance state/expiry, last apply/error and platform — never passwords.

### Audited staff maintenance flow

1. Kiosk calls IPC `staff_unlock {email, password, reason?}`. The agent calls
   `POST /api/v1/device/staff-unlock` with `X-Device-Token`, the configured
   `maintenance_duration_s`, and an 8 s timeout. The API verifies the active
   user, password, active membership in the PC's tenant (and branch for
   branch-scoped memberships) and permission `pcs.manage` or `devices.manage`
   (owner/manager/technician allowed; cashier forbidden). Wrong/invalid/
   inactive/missing/branch-mismatch => `401 invalid_credentials`; no permission
   => `403 forbidden`; rate limit => `429 rate_limited`; network/5xx =>
   `api_unreachable`. The API audits `device.staff_unlock` or
   `device.staff_unlock.denied` with a reason category only, never the password,
   and creates no auth session or token.
2. On success the agent persists `authorized`, journals
   `maintenance.unlock_requested`, and returns
   `{authorization_id, staff_name, expires_at, duration_s, state:
   "maintenance_pending"}` to the kiosk **before** the OS side effect. The
   background worker sets `AutoAdminLogon=0`, logs off kiosk sessions, marks
   the state `active`, journals `maintenance.started` and reports
   `maintenance_event started` to the API.

   The kiosk login screen also offers a small muted **Super admin login**
   link. It opens a password-only dialog that sends kiosk IPC
   `superadmin_unlock {password}`; the Agent calls
   `POST /api/v1/device/superadmin-unlock` with the configured
   `maintenance_duration_s`. The single super admin password is set and
   updated in GGDesk Panel — nothing super-admin-related is configured or
   stored locally. The API audits `device.superadmin_unlock` or
   `device.superadmin_unlock.denied`, rate-limits attempts, and returns a
   `StaffUnlockResponse` with `staff_name: "Super admin"` (`staff_user_id` may
   be `null` when the tenant has no active owner). Wrong passwords map to
   `401 invalid_credentials` → `invalid_credentials` with
   `Incorrect super admin password.`. On success the Agent runs the same
   maintenance state transition and overlay flow as `staff_unlock`, with the
   overlay showing **Super admin**; the password is never logged, journaled,
   stored or echoed.
3. Staff sign in with an existing Windows account, perform maintenance, then
   call `staff_lock` from the kiosk or run `ggclient-agent lockdown
   end-maintenance` from an elevated shell. The window also expires on its own.
4. Relock sets `AutoAdminLogon=1`, logs off non-kiosk interactive sessions,
   journals/API-reports `relocked` or `expired`, clears the maintenance marker
   **before** scheduling exactly one reboot. Startup reconciliation keeps an
   unexpired window active (autologon remains off) and clears an expired or
   interrupted `relocking` marker before rebooting, so it cannot boot-loop.

`staff_lock` / `end_maintenance` while maintenance is idle returns
`no_active_maintenance`; `staff_unlock` and `superadmin_unlock` require
installed lockdown and idle maintenance (`lockdown_not_installed` /
`maintenance_active` otherwise). `superadmin_unlock` is kiosk-channel only
(admin requests return `unsupported_method`), takes an object with only
`{password}` (1–256 chars, no control chars, accepted by the preview mock with
any non-empty password), and never appears in journal entries, persisted
state, errors or `Debug` output.
`get_lockdown_status` returns only `lockdown_state`, `maintenance_state`,
`maintenance_expires_at`, `kiosk_user`; admin methods are rejected on the kiosk
channel and kiosk methods on the admin channel.

### Remove, rollback and uninstall

```powershell
# Elevated PowerShell.
.\ggclient-agent.exe lockdown remove   # restores Shell Launcher/policy/WEKF snapshots, disables autologon, clears LSA secret
Restart-Computer

# Full service removal if needed:
Stop-Service GGClientAgent
.\ggclient-agent.exe uninstall
```

`lockdown remove` marks `inactive` with `reboot_required: true`. Manual
rollback is always possible for a local administrator: stop/remove the
service, clear the Assigned Access Shell Launcher CSP and Winlogon
`AutoAdminLogon` (and the LSA `DefaultPassword` secret if set), re-enable the
Explorer shell, optionally remove `GGKiosk`, and reboot. Safe Mode/recovery/
offline physical access is not blocked by this feature — use BitLocker,
firmware passwords and physical controls. Local administrators are trusted and
can undo lockdown. See the honest limitations list in `docs/ARCHITECTURE.md`
§3.5.

## Auto-update and GitHub releases

### Sources and selection

- **Custom manifest** (highest precedence): when `GGCLIENT_UPDATE_URL` (or
  `update_url` in `agent.toml`) is set, the updater `GET`s that URL and expects
  JSON `{"version":"x.y.z","exe_url":"https://.../ggclient-agent.exe","sha256":"<64 hex>"}`.
  `version` is strict SemVer, `exe_url` must pass the HTTPS/localhost policy,
  and `sha256` is normalized to 64 lowercase hex characters. The GitHub token
  is not sent to custom manifest or custom executable endpoints.
- **GitHub Releases latest stable** (default): `GET
  https://api.github.com/repos/GGDesk/GGClient/releases/latest` with
  `Accept: application/vnd.github+json` and
  `X-GitHub-Api-Version: 2022-11-28`, or the repository selected by
  `GGCLIENT_UPDATE_REPO=owner/repo`. Version comes from `tag_name` with one
  leading `v` stripped. Drafts, prerelease-flagged releases and prerelease tag
  versions are ignored (stable channel only).
- **Asset selection**: only the exact assets `ggclient-agent.exe` and its
  sibling `ggclient-agent.exe.sha256` are used. The checksum asset must contain
  a line of the form `<64 hex>  ggclient-agent.exe`. If the executable asset,
  checksum asset, acceptable URL, or valid checksum entry is missing, the
  release is ignored as no update (logged as `update.ignored`); nothing is
  downloaded or staged. GitHub asset API downloads request
  `Accept: application/octet-stream`.
- **Version comparison**: strict `major.minor.patch[-prerelease]` SemVer 2.0
  precedence (numeric vs alphanumeric prerelease identifiers, prerelease <
  release, build metadata ignored for precedence). Equal or older versions
  (including older releases) never update; only `latest > current` yields
  `update_available: true`.

### Security, limits and failure behavior

- **HTTPS only**, except development HTTP on `localhost`, `127.0.0.1` or
  `::1`. Embedded credentials in update URLs are rejected. Redirects are
  followed (up to 5) only when each redirect target passes the same HTTPS or
  localhost policy.
- **Mandatory SHA-256 before staging**: every download is streamed to
  `<state_dir>/updates/<version>/ggclient-agent.new.exe.part` while hashing.
  The file is renamed to `ggclient-agent.new.exe` only when the computed digest
  matches the manifest checksum or sibling `.sha256` asset. Mismatch logs
  `update.checksum_mismatch` and removes the partial/staged file; `staged_path`
  stays `null` and `update_available` is reported but not ready.
- **100 MB cap**: `Content-Length` above 104,857,600 bytes is rejected before
  reading, and the streaming loop also enforces the cap per chunk (including
  chunked responses without `Content-Length`) and deletes the partial file on
  overflow. The cap is compile-time `MAX_DOWNLOAD_BYTES` in production; the
  smaller test-only limit exists just for Linux unit tests.
- **Failure isolation**: network, HTTP status, invalid JSON, invalid SemVer,
  oversize download, checksum mismatch and filesystem errors are logged as
  structured events (`update.check_failed`, `update.ignored`,
  `update.stage_failed`, etc.) and recorded in the `error` field. They never
  replace or modify the running executable.
- **Token hygiene**: `GGCLIENT_GITHUB_TOKEN` is sent as
  `Authorization: Bearer <token>` only on GitHub API and API asset download
  requests (never custom manifest URLs). It is never logged, never written to
  config, never placed in URLs, and redacted in `Debug`; `UpdateSource` `Debug`
  also redacts the repo and manifest URL. The token check applies to the
  release API request, the `.sha256` asset request and the executable asset
  request.

### Staging, swap, rollback and Windows restart

- The portable updater crate (`ggclient-updater`) exposes `UpdateClient`,
  `swap_exe`, `rollback_swap`, `apply_staged_update` and the
  `ServiceRestarter` trait. `swap_exe` renames the current executable to
  `ggclient-agent.old-<current_version>` in the same directory, then renames
  the verified staged executable into place. If the second rename fails, the
  original executable is renamed back; the portable behavior is unit-tested on
  Linux with temp files.
- **Windows restart**: on Windows the update loop calls
  `apply_staged_update`, which swaps the executable and hands restart
  ownership to a detached helper (`ggclient-agent.exe __restart-helper`, a
  hidden internal subcommand with `CREATE_NEW_PROCESS_GROUP |
  CREATE_NO_WINDOW`). The handoff is needed because the service process cannot
  make SCM report `STOPPED` while its own task is awaiting `sc query`. The
  helper runs `sc.exe stop GGClientAgent`, polls `sc.exe query GGClientAgent`
  (`STATE : 1 STOPPED`) up to a bounded 30-second timeout at 500 ms intervals,
  then runs `sc.exe start GGClientAgent`.
- **Restart failure rollback**: if `sc start` fails while the service is
  stopped, the helper restores the previous executable (`rollback_swap`: new
  binary back to the staged path when possible, old
  `ggclient-agent.old-<current>` renamed back into place) and tries
  `sc.exe start` again. It appends loud `error`-level structured JSON records
  to `<state_dir>/logs/update-restart.jsonl` (`update.restart_helper_start_failed`,
  `update.rolled_back`, `update.rollback_restart_failed`,
  `update.rollback_failed`). A handoff spawn failure rolls back in-process and
  logs `update.restart_handoff_failed`/`update.rolled_back`. For unit tests and
  the portable path, `apply_staged_update` also rolls back and retries the
  restarter in-process when the restarter reports an error.
- **Non-Windows**: `PlatformServiceRestarter` logs `update.restart_windows_only`;
  the agent update loop stages the verified executable and logs
  `update.restart_windows_only` without swapping or restarting, so Linux dev
  binaries are not replaced. The hidden `__restart-helper` returns an explicit
  Windows-only error on non-Windows hosts.

### Periodic update loop

- Runs as a third isolated loop alongside heartbeat and sync (`run_agent`).
- When `auto_update` is true, the first check runs after roughly 10 seconds
  with the configured symmetric jitter (default ±20% of 10 s, i.e. about
  8–12 s), then every `update_interval_s` (default 86,400 s; minimum
  3,600 s). Shutdown interrupts both waits promptly.
- Kiosk launch requests an immediate check through the kiosk-only
  `check_for_updates` IPC method (`{}` → `{triggered: bool}`). The request
  only wakes the existing isolated update loop, skipping the remaining
  initial delay or interval wait, so the same configured source (GitHub
  latest stable release or custom manifest), HTTPS policy, SHA-256
  verification, staging and Windows swap/restart apply without blocking the
  kiosk IPC request. Requests that arrive while a check is already running
  coalesce into that check; with `auto_update = false` (or no updater wired)
  it returns `triggered: false` and the loop stays disabled. The kiosk Rust
  shell calls it at startup with only `agent_unreachable` retried, bounded to
  20 attempts 3 s apart, and never exposes it to the webview.
- A failed check/stage/apply is swallowed after structured logging and never
  cancels or delays the heartbeat or sync loops. When `auto_update` is false,
  the loop logs `update.disabled` and returns without checking.
- On Windows a successful swap/restart handoff logs `update.applied` and the
  service restarts into the new executable. On non-Windows only staging and
  the Windows-only log occur.

### `update-check` JSON contract

`ggclient-agent update-check` loads config, initializes the state dir/log,
runs only check + verified staging (never swap/restart), and prints exactly one
JSON object with these six keys:

```json
{
  "current_version": "0.2.0",
  "latest_version": "0.3.0",
  "update_available": true,
  "source": "custom_manifest",
  "staged_path": ".../state/updates/0.3.0/ggclient-agent.new.exe",
  "error": null
}
```

`latest_version`, `staged_path` and `error` are `null` when absent; `source`
is `custom_manifest` or `github_release`. Runtime/source failures appear in
`error` while the process still exits `0`; hard configuration/validation
errors exit nonzero. No `--apply` flag exists and extra arguments are rejected.

### Private repository tokens

For a private fork or private GitHub release assets, set
`GGCLIENT_GITHUB_TOKEN` in the service/process environment to a token with
read access to repository contents/releases (fine-grained `Contents: read` or
equivalent classic `repo` scope). The token is used as `Authorization: Bearer
<token>` for the GitHub release API request and for asset downloads (asset
`Accept: application/octet-stream`); without a token, public repositories work
subject to unauthenticated GitHub rate limits and private repositories return
HTTP errors reported in `error`. Never put the token in `agent.toml`, URLs,
command-line arguments or logs; `GGCLIENT_UPDATE_REPO` selects the fork/repo
without being logged or placed in output.

### Release workflow

`.github/workflows/release.yml` (new; `.github/workflows/windows.yml` untouched)
triggers on tags `v*.*.*` and `workflow_dispatch` with a required `tag` input.
It uses `windows-latest`, `permissions: contents: write`, checks out the tag,
installs stable Rust, builds `cargo build --release -p ggclient-agent`,
generates `target/release/ggclient-agent.exe.sha256` with PowerShell
`Get-FileHash -Algorithm SHA256` in `"<hex>  ggclient-agent.exe"` format, and
publishes `ggclient-agent.exe` plus the checksum asset via
`softprops/action-gh-release@v2` with `generate_release_notes: true` and
`fail_on_unmatched_files: true`. No commits, pushes or tags are made from this
workspace; the maintainer verifies, bumps/tags and pushes.

### Manual Windows verification steps

Run these in elevated PowerShell on a real Windows test host (all are
unverified here; see the Windows list below):

```powershell
# 1. Build and install the service.
cd C:\path\to\GGClient
cargo build --release -p ggclient-agent
$exe = (Resolve-Path .\target\release\ggclient-agent.exe).Path
& $exe install
Start-Service GGClientAgent

# 2. Create a staged fake release using a custom manifest, either served over
#    HTTPS or localhost HTTP for development. Use a higher version such as
#    0.2.1 with a copy of the built exe and its real SHA-256:
$new = "C:\temp\ggclient-agent-0.2.1.exe"
Copy-Item $exe $new
$hash = (Get-FileHash -Algorithm SHA256 $new).Hash.ToLowerInvariant()
# Serve manifest.json + the exe from an HTTPS origin (localhost HTTP is
# allowed only for development), e.g.:
# {"version":"0.2.1","exe_url":"https://host/ggclient-agent-0.2.1.exe","sha256":"<hash>"}
$env:GGDESK_API_BASE_URL = 'https://ggdesk.example.test/api/v1'
$env:GGCLIENT_UPDATE_URL = 'https://host/manifest.json'
# Verify staging and the one-object JSON report (exit 0; no swap):
& $exe update-check

# 3. Or test GitHub Releases on a fork: push/publish a stable tag v0.2.1 with
#    ggclient-agent.exe and ggclient-agent.exe.sha256 assets, then set:
$env:GGCLIENT_UPDATE_REPO = 'your-fork/GGClient'
# Private fork only: $env:GGCLIENT_GITHUB_TOKEN = '<read token>'
# Remove GGCLIENT_UPDATE_URL so GitHub Releases is selected; run update-check.

# 4. Automatic service update/restart: config/env visible to the service must
#    enable auto_update (default true) and point at the fake release. Leave
#    update_interval_s at 3600+; wait for the ~10 s first check (or launch the
#    kiosk, which requests an immediate check). Expect
#    logs\agent.*.jsonl events update.swapped, update.restart_helper_spawned,
#    update.applied, logs\update-restart.jsonl update.restart_completed, and
#    the service running the new executable (check Get-Service, file hash/version).

# 5. Rollback behavior check: after confirming the service is running and the
#    release is staged, set the service disabled before the first/next check
#    so the post-swap sc start must fail, then allow the check/apply:
sc.exe config GGClientAgent start= disabled
# Wait for auto update. Expect update.restart_helper_start_failed,
# update.rolled_back, update.rollback_restart_failed in
# logs\update-restart.jsonl; ggclient-agent.exe restored to the previous
# build and ggclient-agent.old-0.2.0 removed. Re-enable and start:
sc.exe config GGClientAgent start= auto
Start-Service GGClientAgent
```

### Deferred / out of scope

- **Code signing is deferred**: the release executable is unsigned (no
  Authenticode/SmartScreen signing); add signing to release.yml in a future
  task. Agents still verify release assets by SHA-256 from the release/manifest.
- No kiosk/Tauri updater, downgrade installs, API/Panel/Landing changes, or
  automatic rollback of config/state. Out of scope here.

## Phase 1 behavior

### Heartbeat and backoff

- Healthy cadence: `heartbeat_interval_s` (30 s default) with symmetric jitter
  `±jitter_fraction` (default ±20%).
- Failures use exponential backoff
  `min(max_backoff_s, min_backoff_s * 2^(failures-1))` (1 s → 60 s default)
  with symmetric jitter and a cap that never exceeds `max_backoff_s`.
- A server `Retry-After` (delta seconds or HTTP-date) is honoured and clamped
  to 24 hours.
- `401 Unauthorized` sets `credential_state = invalid` and schedules
  `credential_invalid_backoff_s` (5 min default); the stored snapshot is kept.
- `consecutive_failures`, `next_retry_at`, `last_heartbeat_at` and credential
  state are persisted in `api_state`, so restarts resume backoff rather than
  resetting it.

### Sync and commands

Each sync cycle reconciles the ack outbox first (ack-only, no re-execution),
then calls `GET /device/me`, upserts the PC snapshot/game assignments and
pending commands, executes pending commands, then drains the outbox. A failed
cycle does not execute pending commands beyond what the cycle already reached,
and the next cycle retries from persisted state.

- Phase 1 allowlist: only `sync_games`, acknowledged as success with
  `result: {"assignments": <count>, "command_type": "sync_games"}`.
- Every other command type (including unknown strings and future types) is
  acknowledged as failed with
  `result: {"error": "unsupported_in_phase_1", "command_type": "...", "message": "..."}`
  and is never executed.
- Execution is execute-once: `record_execution` atomically marks the command
  `executed_at` and inserts its outbox row. Re-delivery after a crash/restart
  sees the executed marker, does not execute again, and only retries the ack.
- Ack success removes the outbox row (marks acknowledged); ack `404` drops the
  stale outbox row; ack `401` marks the credential invalid via the same path as
  heartbeat/sync; network/5xx failures stay in the outbox with retry counters.

### IPC

- Protocol 1, 4-byte little-endian length prefix + UTF-8 JSON, 64 KiB frame cap.
- Handshake: client sends `{"protocol":1,"client_kind":"kiosk"}` (existing
  kiosk clients keep this default); the admin CLI sends `client_kind: "admin"`.
  The server requires the kind matching its endpoint and rejects mismatches.
- Kiosk channel: `ping`, `get_status`, `list_games` (only games with an added
  effective path), `launch_game`, `get_setup_state`, `get_setup_games`,
  `setup_connect_workspace`, `setup_set_game_path`, `setup_complete`,
  `staff_unlock`, `superadmin_unlock`, `staff_lock`, `get_lockdown_status`.
  All five `setup_*` /
  `get_setup_*` methods are kiosk-only.
- Admin channel: `ping`, `lockdown_status`, `lockdown_apply`, `lockdown_remove`,
  `end_maintenance`. Admin methods on the kiosk channel and kiosk-only methods
  on the admin channel return `unsupported_method`.
- `get_status`/`get_lockdown_status` return `agent_not_ready` unless
  provisioning and the protected token are readable; all parameter sets are
  strict allowlisted DTOs (`deny_unknown_fields`, length/range checks).
- Linux dev transport: Unix domain sockets `<state_dir>/agent.sock` (kiosk) and
  `<state_dir>/admin.sock` (admin), mode `0600`; connections are accepted only
  when the peer UID matches the agent's effective UID.
- Windows transport: named pipes `\\.\pipe\ggclient-agent` (kiosk; DACL
  allows SYSTEM, Builtin Administrators and kiosk SID) and
  `\\.\pipe\ggclient-agent-admin` (DACL SYSTEM and Builtin Administrators
  only). Each client's process image path is resolved and checked against the
  kiosk executable (from persisted lockdown state when installed, else config)
  or, on the admin pipe, the running agent executable. Rejected peers are
  journaled and disconnected without a handshake. (Written for Windows; see
  untested list.)

## Security invariants

- Token sent only in the `X-Device-Token` HTTP header; error messages and
  `Debug` output redact it and URLs.
- Token plaintext is never written to SQLite, `agent.toml`, token files (the
  file holds ciphertext) or JSONL logs. Tests assert the raw token bytes are
  absent from the database and token file; logs record only non-secret
  metadata/fingerprints.
- On Windows the token ciphertext is produced with `CryptProtectData` using
  fixed application entropy (`APP_ENTROPY`) and machine scope
  (`CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN`) so the service
  running as LocalSystem can decrypt a token provisioned by an elevated
  administrator. Any account on that machine that can read the ciphertext and
  supply the embedded entropy can decrypt it, so at-rest access control is the
  protected state-directory DACL (SYSTEM, Administrators, provisioning/service
  account); a blob copied to another machine cannot be decrypted.
  `CryptUnprotectData` reads both machine-scoped and legacy user-scoped blobs
  (the latter only for the Windows account that created them). On Linux only
  the feature-gated `dev-secret-file` fallback exists (0600 file, startup
  warning, never enabled for Windows target builds).
- On Windows the state directory gets a protected DACL with explicit allow
  ACEs only for LocalSystem, Builtin Administrators and the current process
  token user SID (see [Windows state-directory ACL hardening](#windows-state-directory-acl-hardening));
  the DPAPI-encrypted `device-token.dpapi` inherits that restricted DACL.
  Non-Windows builds log `harden_directory_acl` as a Windows-only no-op.
- SQLite uses WAL mode, foreign keys, `busy_timeout`, and transactional
  schema migrations via `PRAGMA user_version` (current v3 matches
  `docs/LOCAL_STATE.md`). Game executable paths live only in local SQLite
  (`game_paths`/`workspace_games`/`game_assignments`) and are never returned
  over IPC or written to logs/journal. First-run `setup_set_game_path` is the
  single write-only path-bearing IPC request; its responses carry only
  `path_added`/`path_source`. The pairing code or device token submitted to
  `setup_connect_workspace` is validated and exchanged (for pairing codes)
  without logging or journaling either secret; only the resulting raw device
  token is stored via the existing protected token file and then dropped.
- Staff passwords are never logged, audited, journaled, stored in SQLite or
  included in `Debug`/IPC errors. The `GGKiosk` account password is generated
  from the OS RNG, passed only to `NetUserSetInfo` and the LSA `DefaultPassword`
  secret, and never persisted in SQLite/config/logs/journal or PowerShell
  arguments. Denial journals/audit rows carry a reason category only.
- The admin IPC channel is restricted to SYSTEM and Builtin Administrators and
  the agent executable; the kiosk channel cannot call admin methods, and the
  admin channel cannot call kiosk-only methods. `lockdown_apply` is confined to
  an absolute `.exe` kiosk path; there is no generic exec/shell IPC method.
- API base URL validation rejects embedded credentials, query strings,
  fragments and paths other than empty/`/api/v1`.
- Update traffic is HTTPS-only except localhost dev HTTP, rejects embedded URL
  credentials, refuses redirects off HTTPS, caps streaming downloads at
  100 MB, and requires SHA-256 verification before a staged file is considered
  ready. `GGCLIENT_GITHUB_TOKEN` is sent only as a bearer header on GitHub API
  and asset requests, never in URLs/config/logs/Debug or update-check output.
- Running executables are left untouched on every check/stage failure; swap
  and Windows restart failures trigger portable rollback to the previous
  executable and attempt to restart the previous version with loud structured
  logs.

## Known limitations / Phase 1 deviations

- **Linux dev fallback is not production security.** `dev-secret-file` is
  compiled only for non-Windows builds/tests; the ciphertext file is mode 0600
  and a warning is logged, but it is not DPAPI.
- **Windows state-directory ACL hardening is implemented but not yet
  exercised on a real Windows host.** Linux tests cover the portable SID/ACE
  planner and failure policy; the `SetNamedSecurityInfoW` call is
  cross-checked for `x86_64-pc-windows-gnu` only. The actual `icacls` result,
  inherited `device-token.dpapi` ACL, and standard-user access denial remain
  on the manual Windows verification list above.
- **Windows auto-update apply/swap/restart/rollback is implemented and
  cross-checked but not yet exercised on a real Windows host.** Portable
  manifest/GitHub parsing, SemVer, HTTPS policy, download/checksum/limit,
  staging, swap/rollback and update-loop isolation are tested on Linux; the
  Windows `sc.exe` stop/poll/start, detached `__restart-helper` spawn, running
  executable rename, service restart and rollback behavior remain on the manual
  Windows verification list above and in the unverified list below.
- **Update executable code signing is deferred.** The release workflow does not
  Authenticode-sign `ggclient-agent.exe`; release integrity comes from the
  GitHub release `.sha256` asset verified by the agent. Downgrade installs are
  not implemented (only `latest > current` SemVer updates).
- **`status` prints `ping` only; `lockdown` subcommands print their full JSON
  result.** `get_status` is implemented on the IPC protocol/handler and covered
  by tests, but the CLI `status` subcommand deliberately prints the `ping`
  result as required by the Phase 1 task.
- **`sync_games` is the only device-command executable path.** Kiosk
  `list_games`/`launch_game` exist separately; the agent still does not install,
  monitor or stop games.
- **Kiosk lockdown Windows OS behavior is implemented and cross-checked but
  not exercised on a real Windows host.** Shell Launcher CSP/WMI, Keyboard
  Filter/WEKF rules and feature enable, `NetUserAdd`/`NetUserSetInfo`, LSA
  `DefaultPassword`, Winlogon autologon, WTS logoff, `InitiateSystemShutdownExW`
  reboot, admin named-pipe DACL/process check, and admin CLI against a real
  pipe are on the manual Windows verification list below. Portable builders,
  XML escaping, snapshot codecs, path/edition validation, storage migration,
  API client, IPC isolation, admin kiosk handlers and the maintenance state
  machine (including startup reconciliation and expiry) are tested on Linux
  with fake clock/controller/API.
- **Lockdown limitations:** Safe Mode/recovery/offline physical access is not
  blocked; local administrators are trusted (can undo lockdown, read/reset the
  LSA secret or disable the service); staff maintenance needs existing real
  Windows credentials at the sign-in screen; staff and super admin unlocks
  require a reachable API (no offline unlock); apply/remove/relock can require reboots; first
  Keyboard Filter enable may require one reboot before WEKF rules apply; the
  kiosk UI for staff dialogs/status is separate work in `apps/ggclient-kiosk`.
- **No host-side game monitoring/stop, Tauri updater kiosk flow, offline
  enforcement, code signing or MSI/MSIX packaging.** A Windows NSIS all-in-one
  kiosk + agent installer and bundler hooks now exist in
  `apps/ggclient-kiosk/src-tauri/` and `windows-kiosk.yml`, but have not been
  executed or verified on a real Windows host.
- **No .NET/C#/Electron artifacts.** The API gained the two device-token
  endpoints (`POST /device/staff-unlock`, `POST /device/maintenance-event`);
  `GGDesk/Panel`, Landing and `apps/ggclient-kiosk/**` were not modified by
  this backend work.
- **Optional live smoke against the Python API + pgserver was not run** with
  the agent binary; the binary was smoke-tested end to end against a local
  stub HTTP server instead, and the API routes are covered by pytest.
- **Windows CI workflow is defined but has not run**, because the workspace
  has not been committed/pushed. It will run after the maintainer pushes it.

## Windows-only behavior not yet verified on Windows

The following code is implemented and type-checked for
`x86_64-pc-windows-gnu` (including `cargo check --workspace --all-targets
--target x86_64-pc-windows-gnu` and `cargo clippy --workspace --all-targets
--target x86_64-pc-windows-gnu -- -D warnings` on this Linux host), but has
**not been executed on a real Windows host** and must be treated as written,
not verified until a Windows run/CI confirms it:

1. DPAPI `CryptProtectData`/`CryptUnprotectData` round-trip, machine-scope
   flags, tamper rejection and legacy user-scoped compatibility for the same
   user are covered by Windows-only unit tests in
   `ggclient-platform-windows/src/protector.rs`; Linux tests only verify the
   explicit unsupported path and the dev fallback protector. The
   cross-account path that matters in production (elevated-admin `provision`,
   then LocalSystem service decrypt) was broken on a clean Windows 11
   Enterprise VM on 2026-12-21 (user-scoped blobs, `0x80070003`), fixed to
   machine-scoped DPAPI, and must be re-verified on a real Windows VM via the
   installer / provision -> service start steps above (especially 3b) after
   this change. The kiosk setup wizard persists the token inside the running
   LocalSystem service; the CLI path requires stopping the service first.
2. SCM service host: `windows-service` dispatcher, start/stop/shutdown control
   handling, status reporting, `install`/`uninstall` via `sc.exe`, failure
   restart actions, and service-account config/state paths.
3. Windows named pipe server/client: SDDL DACL creation incl. optional
   `kiosk_sid`, pipe creation flags, client PID → image-path verification,
   allowed-client rejection, and pipe round-trip (`WindowsPipeServer`,
   `WindowsPipeClient`, `status` over the pipe).
4. Global named mutex `Global\GGClient.Agent` single-instance guard.
5. `GetNativeSystemInfo` hardware fields (`windows_arch`, `page_size`,
   `processor_count`) in heartbeats.
6. Final Windows executable link and all Windows unit/integration tests
   (`windows-latest` workflow); Linux cross-linking stopped at missing MinGW
   runtime/import-library support in the local Zig setup, so the `.exe` was not
   produced here.
7. State-directory ACL hardening on Windows:
   `OpenProcessToken`/`GetTokenInformation(TokenUser)` +
   `ConvertSidToStringSidW`, `SetEntriesInAclW`, `SetNamedSecurityInfoW`
   with a protected DACL, propagation of the restricted ACL to
   `device-token.dpapi`/logs/database, the expected `icacls` output, failure
   fail-fast/warn-continue behavior, and standard-user access denial. Linux
   tests cover only the portable SID bytes, ACE list selection, and failure
   policy.
8. Windows auto-update apply path: renaming the running service executable to
   `ggclient-agent.old-<version>`, renaming the verified staged executable into
   place, spawning the detached `__restart-helper` with Windows creation flags,
   `sc.exe stop GGClientAgent`, bounded `sc.exe query` polling for
   `STATE : 1 STOPPED`, `sc.exe start GGClientAgent`, rollback to the previous
   executable when start fails, restarting the previous version, and the JSONL
   `logs/update-restart.jsonl` evidence. Linux tests cover portable swap,
   rollback, handoff-failure rollback, `sc query` state parsing, and the
   non-Windows Windows-only logs only; no `sc.exe` or service restart ran here.
9. Windows release workflow (`.github/workflows/release.yml`): tag push /
   `workflow_dispatch` checkout at tag, `windows-latest` release build,
   PowerShell SHA-256 file generation, and `softprops/action-gh-release@v2`
   publication with `contents: write`. It has not run because no commit/tag
   was pushed by this workspace task.

10. Kiosk lockdown Windows implementation: `LookupAccountNameW` SID lookup,
    edition detection, `NetUserAdd`/`NetUserSetInfo` for `GGKiosk`, LSA
    `DefaultPassword` store/clear, Winlogon autologon, `Client-KeyboardFilter`
    feature enable (DISM / `Enable-WindowsOptionalFeature`), WEKF WMI rules and
    snapshot restore, Shell Launcher WMI bridge apply/remove, WTS session
    logoff, `InitiateSystemShutdownExW` reboot, agent startup reconciliation and
    relock effects, admin pipe DACL (SYSTEM + Administrators only) and client
    process check, and the `lockdown` CLI over a real Windows admin pipe. On
    Linux only the portable builders/validators/snapshots/tests and a
    cross-target compile check ran; non-Windows mutating actions report
    `unsupported_platform`.

## Verification performed on Linux (Phase 1 + ACL + auto-update follow-up)

**Current first-run setup / café branding / filtered library / super admin login / Windows CI fix verification (2026-12-21):**

- `cargo fmt --all -- --check` — clean.
- `cargo clippy --workspace --all-targets -- -D warnings` — clean; `cargo clippy -p ggclient-platform-windows --target x86_64-pc-windows-gnu -- -D warnings` — clean (covers the Windows-only `lockdown_windows.rs` redundant-slicing / redundant-closure fixes; no other `cfg(windows)` file in the workspace matched those patterns).
- `cargo test --workspace` — all suites green (8 + 66 + 13 + 14 + 10 + 22 + 13 = 146 tests), including API `superadmin_unlock` request/redaction/error-mapping/`staff_user_id: null`, IPC `superadmin_unlock` kiosk-only allowlist + strict validation + redaction, and agent-core super admin unlock success/wrong-password/API-error-categories/provisioning tests asserting the password never reaches journals, persisted state, disk or errors.
- `cargo test -p ggclient-updater` — 13 passed, including `swap_exe_success_and_rollback_on_rename_failure` which now injects the failing second rename on every platform via the internal `swap_exe_with_rename` helper (public `swap_exe` signature unchanged).
- `cargo check --workspace --target x86_64-pc-windows-gnu` — passed (Windows-only compile check, not Windows-tested).
- Kiosk `pnpm typecheck && pnpm lint && pnpm build` — passed (49 modules).
- Tauri `cargo check --manifest-path apps/ggclient-kiosk/src-tauri/Cargo.toml` and `cargo test --manifest-path apps/ggclient-kiosk/src-tauri/Cargo.toml --lib` — passed, 14/14 tests (including `superadmin_unlock` password validation/strict params and error sanitizing).
- Headless Chromium preview against `dist/` on `127.0.0.1:4174` (server stopped, port closed): the earlier 59/59 checks plus 90/90 new checks at 1270×715 and 960×600 with no page overflow and no console errors; `?preview=setup` full wizard flow then `Super admin login` dialog → maintenance overlay (`Authorized for Super admin`, 15:00), `?preview=home` seeded artwork actually loaded (six CDN thumbnails + backdrop, `naturalWidth 1920`, no fallback covers) then Logout → super admin unlock → relock → second unlock, default `/` minimal login with subtle Staff pill and muted `Super admin login` link; no localStorage/sessionStorage/cookie values and password absent from DOM. See `apps/ggclient-kiosk/README.md` for details.

The historical phase verification below is kept as originally recorded:
- `cargo clippy --workspace --all-targets -- -D warnings` — clean.
- `cargo test --workspace` — 73 tests passed (0 failed, 0 ignored):
  - `ggclient-agent` binary: 4 (ACL failure policy: provision/service
    fail-fast, console warn-continue; state-dir error propagation; `update-check`
    one-JSON report shape with stubbed custom manifest + verified staging).
  - `ggclient-agent-core`: 25 (config/Toml/env validation, update defaults,
    min-3600 clamp, invalid env hard errors, redacted `Config`/`UpdateSource`
    `Debug`; dev single-instance lock, heartbeat
    cadence/jitter/backoff/Retry-After/401, provisioning and no-plaintext-token,
    IPC handler ping/get_status, allowlist, command execute-once, ack
    retry/404/401, sync + ack retry across simulated restart without
    re-execution, sync 401 snapshot retention/recovery, network failure, loops
    shutdown; initial update delay jitter table, disabled auto-update loop,
    failed update checks not disturbing heartbeat/sync loops).
  - `ggclient-agent-storage`: 8 (fresh/migration, v0 upgrade, corruption
    move-aside/recreate, snapshot/assignments upsert, execute-once + outbox,
    provisioning ciphertext/fingerprint/plaintext absence, dev protector).
  - `ggclient-api`: 6 (in-test TCP stub only, no external network: heartbeat,
    me, ack, 401/404/422/429/500, Retry-After, network/malformed, Debug
    redaction).
  - `ggclient-ipc`: 5 on Linux (frame codec/64 KiB cap, dispatch allowlist and
    validation, Unix socket handshake/round-trip/journal, peer-UID rejection,
    malformed frame error; Unix-only tests are `cfg(unix)` and skipped on
    Windows targets).
  - `ggclient-platform-windows`: 12 portable tests (hardware info shape,
    non-Windows explicit unsupported service install/DPAPI, SID binary
    encoding/validation, ACE selection/deduplication/inheritance flags,
    non-Windows logged no-op ACL hardening, `sc query` state parsing, and
    non-Windows logged no-op restart).
  - `ggclient-updater`: 13 (in-test TCP stubs only, no external network:
    custom manifest parse/validation, GitHub release parse + exact asset
    selection incl. missing `.sha256` => no update and prerelease/draft
    ignored, SemVer table incl. prerelease/equal/older and tag `v` stripping,
    HTTPS enforcement/localhost exception/redirect policy/URL credential and
    repo validation, mandatory checksum mismatch rejected before staging,
    over-100 MB rejected by `Content-Length` and streaming cap incl. chunked,
    bearer token sent on GitHub API + checksum + executable asset requests
    (`Accept: application/octet-stream`) and absent from logs/Debug/report,
    custom manifest staging path/no-newer skip, `swap_exe` success and
    rollback on rename failure, `apply_staged_update` restart-failure rollback
    and second restart, handoff-failure rollback, exact `UpdateCheckReport`
    JSON keys/nulls).
- Linux `update-check` CLI smoke against a localhost stub manifest
  (version `0.2.1`, real SHA-256, temp state dir): printed one JSON object
  (`current_version` `0.2.0`, `update_available` true, `source`
  `custom_manifest`, `staged_path` ending
  `updates/0.2.1/ggclient-agent.new.exe`, `error` null) with exit code `0`;
  the staged file held the downloaded bytes and `/manifest.json` +
  `/exe` received `application/json` + `application/octet-stream` Accept
  headers. A non-localhost HTTP `GGCLIENT_UPDATE_URL` produced exit code `1`
  with an `update_url is invalid` config error on stderr and no stdout.
- Linux binary smoke test (local stub API, temp state dir) from Phase 1:
  `ggclient-agent provision` read the token from stdin and printed the JSON
  summary; `ggclient-agent run` sent `GET /device/me`, `POST
  /device/heartbeat`, executed `sync_games`, and sent `POST .../ack` with
  `{"success":true,"result":{"assignments":1,"command_type":"sync_games"}}`;
  `ggclient-agent status` returned `{"enrolment":"provisioned","pc_id":
  "11111111-1111-4111-8111-111111111111",...}` over the Unix socket; a
  revoked-token re-provision failed with exit code 1 (`unauthorized: Invalid
  device token`) without changing stored state; token file mode was `0600`,
  the raw token was absent from `agent.db`, `device-token.dpapi` and
  `logs/agent.*.jsonl`, and the JSONL log was valid structured output.
- Windows target (cross): `cargo check --workspace --all-targets --target
  x86_64-pc-windows-gnu` and `cargo clippy --workspace --all-targets --target
  x86_64-pc-windows-gnu -- -D warnings` — clean. Native Windows
  build/test/CI execution, Windows runtime ACL verification and Windows
  auto-update/restart/rollback verification remain unverified.

## Next steps

1. Push and let `.github/workflows/windows.yml` run on `windows-latest`;
   resolve any Windows-native runtime failures. Tag a release or run
   `.github/workflows/release.yml` via `workflow_dispatch` after a maintainer
   version bump/verification to verify the exe + `.sha256` publish path.
2. Manually verify DPAPI, service install/start/stop/uninstall + SCM recovery,
   named-pipe status/DACL (kiosk and admin), process-path enforcement, global
   mutex, and the Windows state-directory ACL checks above (`icacls`, inherited
   `device-token.dpapi`, standard-user `Access is denied`) on a Windows VM.
3. Manually verify auto-update on a Windows VM: custom manifest and fork GitHub
   release staging via `update-check`, automatic service swap + detached
   `__restart-helper` stop/poll/start, and disabled-service rollback/restart
   with `logs/update-restart.jsonl` evidence. Add Authenticode code signing to
   the release workflow in a future task.
4. Manually verify kiosk lockdown end to end on a Windows Enterprise/Education
   VM: edition gating, `lockdown apply/status/remove`, Shell Launcher autologon
   into `GGKiosk`, WEKF shortcut blocking, staff unlock/active/expiry/manual
   lock/relock reboot, startup reconciliation, admin pipe permission/process
   checks, and rollback/uninstall.
5. Run an integration smoke against the real Python API + pgserver for
   device provisioning/heartbeat/sync/ack and staff-unlock/maintenance-event
   authorization/audit (API routes themselves are covered by pytest).
6. Host-side game monitoring/stop and session integration; kiosk UI wiring for
   staff unlock/lockdown status; later: offline enforcement.
