# GGClient — Architecture (Revised)

Status: **for review — no code written yet.** This revision replaces the earlier draft stack entirely: **Rust + Tauri 2**, no .NET/C# and no Electron anywhere in this repository.

## 1. Components and trust boundaries

GGClient is the Windows component of GGDesk and the third system alongside `GGDesk/API` (cloud API) and `GGDesk/Panel` (Next.js staff dashboard). It is the `GGDesk/GGClient` repository and has two executables:

| Component | Form | Runs as | Talks to API | Privilege |
|---|---|---|---|---|
| **GGClient Agent** | Native Rust Windows Service (`ggclient-agent.exe`) | LocalSystem in dev; dedicated virtual/service account in production | Yes — device token only (`X-Device-Token`) | Minimal: its state directory, reading approved game installs, launching/stopping approved games (Phase 2+), named-pipe server |
| **GGClient Kiosk** | **Tauri 2** desktop app, **React + TypeScript** UI | Standard interactive kiosk user (auto-logon) | Customer login only | No admin rights; no device token; no process launching; IPC client only |

Hard rules preserved from the original brief:

- The Agent owns **all** game launching, process monitoring, session enforcement and device communication. The Kiosk never launches processes and never decides balances.
- The API remains authoritative for session accounting and wallet balances. The Kiosk displays server values; it cannot compute or invent them.
- The Kiosk never holds the device token and never receives executable paths it can influence. IPC carries IDs (game/installation), never paths, args or commands from the customer side.
- No arbitrary command execution anywhere. Every Agent operation — API command or IPC request — passes an allowlist and parameter validation.
- No driver work, no bypassing Windows security, no unsupported lockdown tricks.

```mermaid
flowchart LR
    Panel["Panel (staff)"] -->|PC, credential, commands,<br/>game assignments| API["GGDesk API"]
    API -->|pending commands, PC,<br/>game assignments| Agent["GGClient Agent<br/>Rust Windows Service"]
    Agent -->|heartbeat, acks| API
    Agent -->|approved exe only, Phase 2+| Games["Game processes<br/>(monitored by Agent)"]
    Kiosk["GGClient Kiosk<br/>Tauri 2 + React/TS (Phase 3+)"] -->|customer login| API
    Kiosk <-->|"authenticated named pipe<br/>allowlisted IPC"| Agent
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
| Credential protection | **Windows DPAPI** (`CryptProtectData`/`CryptUnprotectData` via the `windows` crate) | Token ciphertext at rest bound to the machine with a fixed application entropy; file ACLs limit reads to SYSTEM/Administrators/service account. Plaintext token is never written to disk, logs or SQLite. A non-Windows fallback exists **only** so unit tests can run on Linux (0600 file, feature-gated `dev-secret-file`, loud warning; never the production path) |
| IPC | **Windows Named Pipes**, length-framed JSON (see `IPC_CONTRACT.md`) | Authenticated by pipe DACL (SYSTEM, Administrators, designated kiosk SID) **plus** client-process verification (`GetNamedPipeClientProcessId` + executable-path allowlist of the installed kiosk binary). No TCP listener |
| Logging | `tracing` + `tracing-appender` (rolling JSON-lines file in the state dir; Event Log in service mode later if needed) | Structured, greppable, rotation/size-capped; token values are never logged (only a short non-secret fingerprint) |
| Config | `agent.toml` (serde TOML) for non-secret settings (API base URL, intervals, log paths) under `ProgramData\GGClient` | Secrets never in TOML |
| Kiosk (Phase 3+) | **Tauri 2** shell with **React + TypeScript** (Vite) frontend | Native Rust backend commands for the few privileged client actions (IPC, fullscreen); frontend is sandboxed web content with a strict CSP, Tauri capability permissions scoped to explicit commands only, **no shell/fs plugins** beyond need |
| Tests | `cargo test` for portable crates on Linux; Windows-only modules compile-checked for `x86_64-pc-windows-gnu`/MSVC on a Windows host or CI `windows-latest` runner and **labelled untested until run on Windows** | Honest verification: the current dev host is Linux, so WinUI-equivalent UI, DPAPI, SCM and Shell Launcher behaviour cannot be claimed verified from here |
| Packaging (later) | MSI/MSIX via Tauri bundler for the kiosk; service registered by installer/`--install` | Not Phase 1 |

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
      ├─ ipc_server            authenticated named pipe (ping/get_status in Phase 1)
      └─ state_store           rusqlite WAL: provisioning, snapshots, commands, outbox, journal
```

- Single-instance guard (global named mutex `Global\GGClient.Agent`) so two services/hosts never share one SQLite file.
- Graceful shutdown: service stop cancels loops, in-flight HTTP aborts quickly, SQLite closes cleanly; state is durable after every transaction, so kill/power loss mid-write is recovered by SQLite WAL + the startup recovery rules in `LOCAL_STATE.md`.
- Device identity: persisted installation GUID + server `pc_id` from first successful `/device/me`. Hardware info collector (portable parts: OS/machine/agent version; Windows parts later): reported in heartbeats as the API's `hardware_info` object.

### 3.2 Enrolment (matches the real API — there is no claim endpoint)

1. Staff create the real PC in Panel and issue a device credential; raw token shown once, handed to the technician.
2. Technician provisions: `ggclient-agent.exe provision` reads the token from stdin (never argv, never logged), or a one-time protected import file; Agent validates via `GET /device/me`, then stores DPAPI ciphertext + snapshot (pc/tenant/branch/name).
3. First heartbeat sets server-side `enrolled_at`. Revoked token → 401 → state `credential_invalid`, long backoff, snapshot retained, re-provisioning required. Agent never fabricates a new identity.

### 3.3 API sync and commands (Phase 1)

- Heartbeat ≤30s keeps the PC `available` inside the server's 120s offline threshold.
- Sync cycle stores: PC snapshot (incl. `active_session` for later phases), game assignments (`game_id`, per-install `exe_path`/`launch_args`/`working_dir`, `enabled`, `is_installed`), pending commands.
- Command allowlist in Phase 1: `sync_games` → ack success with assignment count. Everything else (`launch_game`, `close_game`, `lock`, `unlock`, `topup_prompt`, `end_session`, unknown strings) → ack **failed** with `result: {"error":"unsupported_in_phase_1", ...}` so Panel shows a truthful failure instead of a forever-pending command. Server command types are free-form, so the Agent allowlist is the security boundary.
- Execute-once + ack-outbox: ack HTTP failure leaves the command `pending` server-side and re-delivered; local execution store prevents double execution, outbox retries acks (see `LOCAL_STATE.md`).

### 3.4 Game execution (Phase 2+, designed now)

- Only executables from the latest server assignment snapshot (per-PC install config), resolved and validated (exists, inside the configured path, regular file) by the Agent. Kiosk/IPC/Panel payloads never supply a path at launch time.
- Agent launches in the interactive session, tracks PID + start time, monitors exit, stops (graceful then force) on `close_game`, session end or expiry — confirming exit **before** any session-end call releases reserved time (ordering rule in `LOCAL_STATE.md` §5).
- Installation health = Agent-side validation outcome stored locally and reported in ack `result` payloads; a server health field is a later API change (tracked, not invented).

## 4. Kiosk design (Tauri 2 + React/TS, Phase 3+)

- Premium gaming-launcher look (not an admin dashboard): dark-first, restrained GGClient red accent, strong typography, real game artwork from assignments, clean library grid, prominent remaining-time indicator. Brand-consistent with Panel, visually distinct.
- React/TS frontend talks **only** to Tauri commands (`login_customer`, `get_status`, `list_games`, `launch_game`, `logout`, `get_session`) implemented in `src-tauri`; those commands are the only ones in the Tauri capability allowlist. No Tauri shell plugin, no arbitrary fs access, strict CSP, no remote content.
- Customer auth: username/password via existing `POST /auth/customer/login` (password held in memory only, never persisted; token likewise in memory / OS-protected storage if caching is ever needed). QR/PIN is an extension point for a future API credential type — not built against a nonexistent endpoint.
- **Blocker for real sessions:** device-authenticated session start/end endpoints do not exist yet (API gap #1 in `API_AUDIT.md`). Kiosk Phase 3 can build UI + login + catalogue display, but launching into a billable session needs that API work; staff session endpoints must never be called with a customer token.
- Lockdown (Phase 5): Windows Shell Launcher or assigned-access kiosk config via supported mechanisms, custom shell = the Tauri app, keyboard/OS shortcuts restricted by policy, Staff Access (separate staff auth, auditable, IPC `staff_*` methods) as the only exit to maintenance, secure return to kiosk mode. No kernel driver, no unsupported hacks.

## 5. Key invariants (all phases)

1. API is authoritative for money, time and session state; client clocks/traces are advisory.
2. Reserved time is never released while a game the customer can still access is running (stop → confirm exit → end session).
3. Offline: an already-authorised session may continue only within its locally recorded reserved allowance (Phase 5 design, `LOCAL_STATE.md` §6); no new logins/spending/credits offline; queued events reconcile idempotently using server timestamps.
4. Customers cannot bypass enforcement by closing the kiosk: the Agent monitors processes independently and holds the session state; kiosk restart reattaches to Agent state (Phase 3/5).
5. Secrets: device token DPAPI-only at rest; customer password never persisted; nothing secret in logs, SQLite plaintext, crash dumps or IPC.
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
| **1. Agent foundation** | Workspace + crates above; service skeleton (SCM + console dev mode); provisioning with DPAPI storage; heartbeat + backoff; `/device/me` sync incl. assignments; command store/outbox (`sync_games`); IPC server (`ping`, `get_status`); SQLite WAL + migrations + recovery; tracing JSON logs; `cargo test` green on Linux; Windows-target compile check | This architecture reviewed ✅ pending |
| 2. Game execution | Assignment validation, health reporting, launch/monitor/stop approved games, process tree handling | Windows host available |
| 3. Kiosk foundation | Tauri 2 + React/TS UI, customer login, catalogue, launch via IPC, session display; **needs API device-session endpoints** | API gap #1 closed + Windows host |
| 4. Staff Access | Separate staff auth, maintenance IPC, audit trail, secure return | Phase 3 |
| 5. Resilience & lockdown | Offline allowance, ordered end-session, reconciliation, Shell Launcher/assigned access, security testing on Windows | Phase 3/4 |

Resourcing note: Phase 1 (Rust Agent) maps to **Engineer Backend**; the Tauri/React Kiosk (Phase 3+) maps to **Engineer Frontend**. No other agents write code in this repo.
