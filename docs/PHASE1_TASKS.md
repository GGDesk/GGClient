# GGClient — Phase 1 Task Breakdown (Agent foundation, Rust)

Owner: **Engineer Backend** (sole coder for Phase 1). Engineer Frontend joins at Phase 3 (Tauri/React Kiosk). No code before the revised architecture in `docs/ARCHITECTURE.md` is approved.

Read first: `docs/ARCHITECTURE.md`, `docs/API_AUDIT.md`, `docs/IPC_CONTRACT.md`, `docs/LOCAL_STATE.md`, and the API contracts in `GGDesk/API/docs/API_CONTRACTS.md` (§ PCs/devices) + `FUTURE_KIOSK_CONTRACT.md`.

## Toolchain on this host

- Rust is **not installed yet**: install stable via rustup into `/tmp/opencode/rust` (`export RUSTUP_HOME=/tmp/opencode/rust/rustup CARGO_HOME=/tmp/opencode/rust/cargo`), then verify `cargo --version`. All builds/tests run on this Linux host for portable crates.
- Windows-only code (`cfg(windows)` modules) must be structured so portable crates compile on Linux. Attempt `cargo check --target x86_64-pc-windows-gnu` only if the target installs cleanly; otherwise clearly report Windows-target compilation as **unverified** — never claim it.

## Deliverables (Phase 1 only)

1. **Workspace**: Cargo workspace, crates per `ARCHITECTURE.md` §6, `.gitignore` (done), `rustfmt`/`clippy` clean, README with build/run/provision instructions.
2. **ggclient-api**: typed client — `heartbeat`, `me`, `ack_command`; `X-Device-Token` header; error mapping from the `{error:{code,message}}` envelope into a typed error enum (`Unauthorized`, `NotFound`, `RateLimited`/`Server`, `Network`, `Validation`) with `Retry-After` awareness.
3. **ggclient-agent-storage**: SQLite WAL + `user_version` migrations implementing `LOCAL_STATE.md` v1 schema; `installation_id` generation; provisioning record with DPAPI-protected token file (`device-token.dpapi`) + fingerprint; corruption recovery (move-aside + recreate); unit tests with tempdir DBs incl. "plaintext token never appears in DB or files" assertion (dev fallback protector).
4. **ggclient-agent-core**: config (`agent.toml`, env overrides `GGDESK_API_BASE_URL`, `GGDESK_STATE_DIR`), heartbeat loop (30s ± jitter, exp backoff 1s→60s, persisted failure count, credential-invalid state on 401), sync loop (`/device/me` → snapshot + assignments upsert), command pipeline (allowlist `sync_games`; others ack-failed `unsupported_in_phase_1`; execute-once store + ack outbox with retry), single-instance guard abstraction, graceful cancellation.
5. **ggclient-ipc**: DTOs + framing + length-prefixed JSON codec (64 KiB cap), server trait with Unix-socket dev implementation (peer-uid check) and Windows named-pipe implementation behind `cfg(windows)` using pipe DACL + client process/path verification per `IPC_CONTRACT.md`; Phase 1 methods `ping`, `get_status` only (others → `unsupported_method`, never executed).
6. **ggclient-platform-windows**: DPAPI protector (CryptProtectData, fixed app entropy), SCM service host glue (`windows-service` crate), install/uninstall/provision subcommand plumbing, hardware-info provider (portable fields now; Windows fields cfg-gated).
7. **ggclient-agent binary**: service mode + console dev mode + `provision` (token from stdin) + `status` (prints `ping` result) subcommands. Logs via `tracing` rolling JSONL in the state dir; secrets never logged.
8. **Tests**: `cargo test` green — api client against a local stub HTTP server (wiremock or tiny in-test server; no external network), storage migrations/fresh+upgrade, heartbeat/backoff state machine with fake clock/transport, command execute-once + ack-retry across simulated restart, IPC round-trip on Unix socket, config validation. Integration smoke against the real Python API is optional here (live on this host if easy: `GGDesk/API` + pgserver) — if done, report exact steps; if not, say so.
9. **Windows CI workflow** (`.github/workflows/windows.yml`): `windows-latest` runner, `cargo test` + build the agent binary. It will only run after push; do not claim it passed from Linux.

## Explicitly out of scope for Phase 1

Game launching/monitoring (Phase 2), kiosk UI (Phase 3), staff access (Phase 4), offline enforcement beyond storing state (Phase 5), installers, Shell Launcher config, any API changes, any .NET/C#/Electron artefacts.

## Definition of done (Phase 1)

- `cargo test` passes on Linux; `cargo clippy` clean (no warnings); `cargo fmt --check` clean.
- Agent provisions against a stub or real API, heartbeats, syncs assignments, acks `sync_games` and unsupported commands correctly, survives restart without double-executing, and the token is provably absent from plaintext storage.
- README documents: build, test, provision, run (console + service install on Windows), state-dir layout, and the honest list of Windows-only parts **not yet tested on Windows**.
- Delivery report to Dr. Eggbot: implemented features, exact test commands + output, known gaps, next steps. Dr. Eggbot reviews, then commits/pushes to `GGDesk/GGClient` `main` as `Sparkleeop <sparshbobade2911@gmail.com>`. Agents never commit/push.
