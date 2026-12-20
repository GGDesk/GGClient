# GGClient Agent (Phase 1)

Rust Windows service / console agent for GGDesk client PCs. Phase 1 covers the
agent foundation only: device provisioning with protected credential storage,
heartbeating with backoff, `/device/me` state sync, the execute-once command
pipeline and local authenticated IPC. Game launching, the kiosk UI, staff
access, offline enforcement and installers are later phases.

## Workspace layout

```text
GGClient/
├── Cargo.toml / Cargo.lock        workspace (Rust stable, edition 2021)
├── apps/ggclient-agent/           binary: service/console host, provision, status, install
├── crates/
│   ├── ggclient-api/              typed /api/v1/device client (reqwest + rustls)
│   ├── ggclient-agent-core/       config, heartbeat/backoff, sync, command pipeline, IPC handler
│   ├── ggclient-agent-storage/    SQLite WAL state, migrations, token file, corruption recovery
│   ├── ggclient-ipc/              framing, dispatch, Unix dev socket, Windows named-pipe server
│   └── ggclient-platform-windows/ DPAPI, SCM service host, global mutex, hardware info
├── .github/workflows/windows.yml  Windows CI (fmt, clippy, test, release build)
└── docs/                          binding specification (read-only)
```

Portable crates build and are tested on Linux. Windows-only code is isolated
behind `cfg(windows)` and traits. `ggclient-agent-core` does not depend on
`ggclient-platform-windows`; the binary wires the platform pieces in.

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

## Configuration

The binary looks for configuration in this order:

1. `GGDESK_CONFIG` path, if set;
2. `./agent.toml` if it exists;
3. `%ProgramData%\GGClient\agent.toml` on Windows;
4. `./agent.toml` (missing file means defaults, but the API URL must still be
   supplied by the file or environment).

`agent.toml` is strict: unknown fields are rejected. Environment variables
`GGDESK_API_BASE_URL` and `GGDESK_STATE_DIR` override the file.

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
# pipe_name = '\\.\pipe\ggclient-agent'      # Windows named pipe (default shown)
# kiosk_sid = 'S-1-5-21-...'                 # optional SID granted access to the pipe
# kiosk_exe = 'C:\Program Files\GGClient\ggclient-kiosk.exe' # optional expected pipe client
```

Validation ranges: heartbeat/sync 1–3600 s, backoff 1–3600 s with
`max_backoff_s >= min_backoff_s`, credential-invalid backoff 1–86400 s,
`jitter_fraction` 0.0–0.5, `log_max_files` 1–365. `pipe_name` must start with
`\\.\pipe\`. `api_base_url` defaults to empty so an unconfigured install fails
clearly.

## Commands

| Command | Description |
| --- | --- |
| `ggclient-agent provision` | Read a device token from stdin, validate it with `GET /device/me`, then persist the encrypted token, snapshot and assignments. Stop the running agent first; the single-instance guard prevents provisioning while it runs. |
| `ggclient-agent status` | Send IPC `ping` and print the result as pretty JSON. Uses the Unix dev socket on Linux or the named pipe on Windows. |
| `ggclient-agent run` (alias `console`) | Run the agent in the foreground (Ctrl-C to stop). On Linux this is the development mode (Unix socket + `dev-secret-file` protector). |
| `ggclient-agent service` | Windows Service entry point (SCM dispatcher). On Linux returns an explicit unsupported error. |
| `ggclient-agent install` (alias `--install`) | Register the `GGClientAgent` Windows service (elevated). |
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
Get-Content .\device-token.txt -Raw | .\ggclient-agent.exe provision
Remove-Item .\device-token.txt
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

# Upgrade/re-provision: stop service, replace binary, provision, start again
Stop-Service GGClientAgent
.\ggclient-agent.exe uninstall
.\ggclient-agent.exe install
Start-Service GGClientAgent
```

Service registration uses `sc.exe` with `GGClientAgent` (`GGClient Agent`
display name) and `start= auto` (`"<exe path>" service` as binPath). SCM
failure/recovery actions are not configured in Phase 1. Service mode relies on
`%ProgramData%\GGClient\agent.toml` or `GGDESK_CONFIG`/environment overrides
visible to the service account.

## State directory

Default: `%ProgramData%\GGClient` on Windows, `./state` on Linux development.
Overridable by `state_dir` or `GGDESK_STATE_DIR`.

```text
state-dir/
├── agent.db                  SQLite database (WAL while open; schema v1)
├── agent.db-wal / -shm       SQLite WAL files while the agent is running
├── agent.db.broken-<UTC ts>  Corrupt database moved aside during recovery
├── device-token.dpapi        Protected token file: DPAPI ciphertext on Windows;
│                             gated dev-secret-file ciphertext on Linux only
├── agent.lock                Single-instance lock file (Linux dev only; Windows uses Global\GGClient.Agent)
├── agent.sock                Unix IPC socket (Linux dev only; removed on clean shutdown)
└── logs/
    └── agent.YYYY-MM-DD.jsonl Rolling structured JSON logs (daily rotation, max_log_files retained)
```

`agent.db` stores the provisioning record, PC snapshot, game assignments,
commands, ack outbox, `api_state` backoff counters, the local `journal` (audit
of lifecycle/IPC/command events) and key-value metadata including
`installation_id`. The raw device token is **never** stored in SQLite, config
or logs; only the protected file contains ciphertext and only its fingerprint
is shown/recorded. On Linux, the dev fallback writes its file with mode `0600`
and logs a loud startup warning; it is not production protection.

On startup, a corrupt/unreadable database is moved to
`agent.db.broken-<timestamp>` and a fresh database is created; the token file
is left in place so a provisioned token can still be read. A journal entry
`storage.corrupt_recovered` records the recovery.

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
- Handshake: client sends `{"protocol":1,"client_kind":"kiosk"}`; server
  replies `welcome`.
- Phase 1 methods: only `ping` and `get_status`. All other methods return
  `unsupported_method` and are never dispatched/executed. `get_status` returns
  `agent_not_ready` unless provisioning and the protected token are readable.
- Linux dev transport: Unix domain socket at `<state_dir>/agent.sock`, mode
  `0600`; connections are accepted only when the peer UID matches the agent's
  effective UID.
- Windows transport: named pipe (default `\\.\pipe\ggclient-agent`), created
  with a DACL allowing SYSTEM, Builtin Administrators and optionally the
  configured `kiosk_sid`; each client's process image path is resolved and
  checked against `kiosk_exe` when configured; rejected peers are journaled and
  disconnected without a handshake. (Written for Windows; see untested list.)

## Security invariants

- Token sent only in the `X-Device-Token` HTTP header; error messages and
  `Debug` output redact it and URLs.
- Token plaintext is never written to SQLite, `agent.toml`, token files (the
  file holds ciphertext) or JSONL logs. Tests assert the raw token bytes are
  absent from the database and token file; logs record only non-secret
  metadata/fingerprints.
- On Windows the token ciphertext is produced with `CryptProtectData` using
  fixed application entropy (`APP_ENTROPY`); decryption is machine/user-bound
  via DPAPI. On Linux only the feature-gated `dev-secret-file` fallback exists
  (0600 file, startup warning, never enabled for Windows target builds).
- SQLite uses WAL mode, foreign keys, `busy_timeout`, and transactional
  schema migrations via `PRAGMA user_version` (v1 matches `docs/LOCAL_STATE.md`).
- API base URL validation rejects embedded credentials, query strings,
  fragments and paths other than empty/`/api/v1`.

## Known limitations / Phase 1 deviations

- **Linux dev fallback is not production security.** `dev-secret-file` is
  compiled only for non-Windows builds/tests; the ciphertext file is mode 0600
  and a warning is logged, but it is not DPAPI.
- **Windows state-directory ACL hardening is not implemented.** The token file
  contains DPAPI ciphertext only, and the IPC pipe has an explicit DACL, but
  restricting `%ProgramData%\GGClient` to SYSTEM/Administrators is left to
  deployment/installer work (the future installer is out of scope here).
- **`status` prints `ping` only.** `get_status` is implemented on the IPC
  protocol/handler and covered by tests, but the CLI `status` subcommand
  deliberately prints the `ping` result as required by the Phase 1 task.
- **`sync_games` is the only executable command.** It updates cached
  assignments from `/device/me`; it does not launch, install or monitor games.
- **No game launch/monitoring, kiosk UI/Tauri, staff access, offline
  enforcement, Shell Launcher configuration, MSI/MSIX packaging or installer.**
- **No API changes, no .NET/C#/Electron artifacts.** `GGDesk/API`,
  `GGDesk/Panel` and `reference/` were not modified by this work.
- **Optional live smoke against the Python API + pgserver was not run** in
  this phase; the binary was smoke-tested end to end against a local stub HTTP
  server instead (see below).
- **Windows CI workflow is defined but has not run**, because the workspace
  has not been committed/pushed. It will run only after Dr. Eggbot pushes it.

## Windows-only behavior not yet verified on Windows

The following code is implemented and type-checked for
`x86_64-pc-windows-gnu` (including `cargo check --workspace --all-targets
--target x86_64-pc-windows-gnu` and `cargo clippy --workspace --all-targets
--target x86_64-pc-windows-gnu -- -D warnings` on this Linux host), but has
**not been executed on a real Windows host** and must be treated as written,
not verified until a Windows run/CI confirms it:

1. DPAPI `CryptProtectData`/`CryptUnprotectData` round-trip and persistence
   across restarts on Windows (`DpapiProtector`); Linux tests only verify the
   explicit unsupported path and the dev fallback protector.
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
7. File ACLs for `%ProgramData%\GGClient` (not implemented, see limitations).

## Verification performed on Linux (Phase 1 delivery)

- `cargo fmt --all -- --check` — clean.
- `cargo clippy --workspace --all-targets -- -D warnings` — clean.
- `cargo test --workspace` — 43 tests passed:
  - `ggclient-agent-core`: 21 (config/Toml/env validation, dev single-instance
    lock, heartbeat cadence/jitter/backoff/Retry-After/401, provisioning and
    no-plaintext-token, IPC handler ping/get_status, allowlist, command
    execute-once, ack retry/404/401, sync + ack retry across simulated restart
    without re-execution, sync 401 snapshot retention/recovery, network
    failure, loops shutdown).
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
  - `ggclient-platform-windows`: 3 portable tests (hardware info shape,
    non-Windows explicit unsupported service install/DPAPI).
- Linux binary smoke test (local stub API, temp state dir):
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
  build/test/CI execution remains unverified.

## Next steps

1. Push and let `.github/workflows/windows.yml` run on `windows-latest`;
   resolve any Windows-native runtime failures.
2. Manually verify DPAPI, service install/start/stop/uninstall, named-pipe
   status/DACL, process-path enforcement and global mutex on a Windows VM.
3. Run an integration smoke against the real Python API + pgserver for
   device provisioning/heartbeat/sync/ack.
4. Add Windows state-directory ACL setup during installation (future Phase).
5. Phase 2: game launching/monitoring and host-side allowlist work; Phase 3:
   Tauri kiosk + `launch_game`/session methods; later: offline enforcement.
