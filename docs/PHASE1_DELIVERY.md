# GGClient Phase 1 Delivery Report (2026-12-20)

Status: **delivered and verified on Linux; Windows-only parts written and cross-checked for the Windows target, not yet executed on Windows.**

## Implemented

- Cargo workspace (Rust stable): `ggclient-api`, `ggclient-agent-core`, `ggclient-agent-storage`, `ggclient-ipc`, `ggclient-platform-windows`, `apps/ggclient-agent`.
- Typed device API client (`heartbeat`, `me`, command ack) with `X-Device-Token`, error-envelope mapping incl. `Retry-After`.
- Enrolment by provisioned device credential: token read from stdin, validated via `GET /device/me`, stored protected (`device-token.dpapi`); DPAPI on Windows, feature-gated 0600 dev fallback on Linux only.
- SQLite WAL state (schema v1): provisioning, API state, PC snapshot, game assignments, command execute-once store + ack outbox, journal; corruption move-aside + recreate; single-instance guard.
- Heartbeat 30 s ± jitter with 1 s → 60 s exponential backoff, 401 → persisted `credential_invalid`.
- Sync from `/device/me` (snapshot, assignments, pending commands); Phase 1 command allowlist contains only `sync_games` (others acked failed `unsupported_in_phase_1`).
- Authenticated IPC (length-framed JSON, 64 KiB cap): `ping` + `get_status`; Unix-socket dev server with peer-UID check; Windows named-pipe server with DACL + client process/exe-path verification behind `cfg(windows)`.
- Windows Service host (SCM), install/uninstall subcommands, console dev mode, `provision`/`status` CLI; rolling JSONL logs via `tracing`.
- `.github/workflows/windows.yml` for `windows-latest` build/test (runs after push; not yet executed).

## Verification evidence (run by Dr. Eggbot, 2026-12-20)

- `cargo fmt --all -- --check` — exit 0.
- `cargo clippy --workspace --all-targets -- -D warnings` — exit 0.
- `cargo test --workspace` — **43 passed / 0 failed** (core 21, storage 8, api 6, ipc 5, platform-windows portable 3).
- Windows target: `cargo check` and `cargo clippy` for `x86_64-pc-windows-gnu` — exit 0 (per engineer evidence; final Windows `.exe` link requires a native Windows/MSVC host or CI).
- **Live smoke against the real GGDesk API** (fresh PostgreSQL + Alembic + uvicorn on this host): staff-created real PC + issued credential → agent `provision` (stdin) exit 0 → `run` → server shows `enrolled=true`, `status=available`, `agent_version=0.1.0`, fresh heartbeat → queued `sync_games` command `acknowledged` with `{assignments: 1}` → SQLite `game_assignments` contains the assigned game → `status` over IPC returned provisioned/`api_reachable:true` → raw device token absent from every state file (DB, token file, logs).

## Known gaps (honest list)

- Windows-only behaviour **not yet executed on Windows**: DPAPI round-trip, SCM lifecycle/install/uninstall, named-pipe DACL + client verification, `Global\GGClient.Agent` mutex, Windows hardware fields, native `.exe` link, Windows CI run.
- Windows state-directory ACL hardening is now implemented (protected DACL, SYSTEM/Administrators/service-token ACEs, applied before logging/store access; fail-fast for provision/service, warn-continue for console). Runtime behaviour on Windows is still unverified until run on a Windows host; see README manual icacls checks.
- Linux `dev-secret-file` fallback is for development/tests only and is not production credential protection.
- `status` CLI prints `ping` only; full `get_status` is available over IPC.
- Out of Phase 1 scope by design: game launching/monitoring (Phase 2), Tauri kiosk (Phase 3, also blocked on API device-session endpoints), staff access (Phase 4), offline enforcement + Shell Launcher lockdown (Phase 5).

## Next steps

1. First push runs the `windows-latest` workflow — confirm the native build/tests there.
2. Phase 2 (Agent game execution) once a Windows test host is available for launch/monitor verification.
3. API device-session endpoints (`POST /device/sessions` etc.) unblock kiosk Phase 3.
