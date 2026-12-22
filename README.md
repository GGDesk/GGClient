# GGClient

GGClient is the Windows client for [GGDesk](https://ggdesk.cloud) gaming cafés. It has two parts:

- **Agent** (`ggclient-agent`) — a Windows service that connects a café PC to GGDesk, reports status, receives commands, and manages updates/lockdown.
- **Kiosk** (`GGDesk Kiosk`) — the customer-facing app for signing in, seeing the library, and launching games.

> **Status:** active development. Core flows work, but Windows lockdown/service behavior should still be treated as “verify on a real Windows PC” before production rollout.

## Download

Get the latest Windows installer and binaries from [GitHub Releases](https://github.com/GGDesk/GGClient/releases/latest).

- `GGDesk.Kiosk_0.1.0_x64-setup.exe` — installer (bundles kiosk + agent, registers/starts the agent service)
- `ggclient-agent.exe` — standalone agent binary
- `ggclient-kiosk.exe` — standalone kiosk binary

Each asset has a matching `.sha256` checksum.

## What it does

- **Pair a PC to GGDesk** with a short-lived 6-digit pairing code from the Panel (or a device token fallback).
- **First-run setup** in the kiosk: connect workspace, add game paths, then switch to kiosk mode.
- **Heartbeat & sync** with the GGDesk API (PC status, assignments, commands).
- **Auto-updates** from GitHub releases (agent checks on startup and periodically; kiosk launch triggers a check).
- **Staff/super-admin maintenance unlock** through the local agent (audited).
- **Windows kiosk lockdown** primitives (Shell Launcher / keyboard filter / autologon) behind an explicit admin command.

## Install (Windows)

1. Run the installer as Administrator.
2. Open GGDesk Kiosk and complete setup.
3. In the GGDesk Panel, open the PC and click **Generate pairing code**.
4. Enter the workspace slug and the 6-digit code in the kiosk setup screen.

The installer places the agent in `C:\Program Files\GGClient\`, seeds config in `C:\ProgramData\GGClient\agent.toml` (first install only), and registers the `GGClientAgent` Windows service.

## Build from source

Prerequisites: Rust stable, Node.js 22 + pnpm 9 (for the kiosk), and a C compiler for bundled SQLite.

```bash
# agent
cargo build --release -p ggclient-agent

# tests / checks
cargo test --workspace
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

For the kiosk app and Windows installer, see [`apps/ggclient-kiosk/README.md`](apps/ggclient-kiosk/README.md).

## Configuration

The agent reads config from `GGDESK_CONFIG`, `./agent.toml`, or `C:\ProgramData\GGClient\agent.toml`.

```toml
api_base_url = "https://ggapi.sparklee.space/api/v1"
# state_dir = 'C:\ProgramData\GGClient'
auto_update = true
update_interval_s = 86400
# kiosk_exe = 'C:\Program Files\GGDesk Kiosk\ggclient-kiosk.exe'
```

Auto-updates always check GitHub Releases for [`GGDesk/GGClient`](https://github.com/GGDesk/GGClient/releases/latest). Environment overrides: `GGDESK_API_BASE_URL`, `GGDESK_STATE_DIR`, `GGCLIENT_AUTO_UPDATE`, `GGCLIENT_UPDATE_INTERVAL_S`, and `GGCLIENT_GITHUB_TOKEN`. Device tokens are stored protected (Windows DPAPI, machine scope) — never in config or logs.

## Repository layout

```text
apps/
  ggclient-agent/      Windows service/console agent binary
  ggclient-kiosk/      Tauri 2 + React/TypeScript kiosk app
crates/
  ggclient-api/        GGDesk device API client
  ggclient-agent-core/ agent logic (sync, commands, IPC handlers, updates)
  ggclient-agent-storage/ local SQLite state + protected token storage
  ggclient-updater/    update check/download/verify/apply
  ggclient-ipc/        local IPC (Windows named pipe / Unix dev socket)
  ggclient-platform-windows/ Windows DPAPI, service, lockdown
docs/                  architecture, IPC contract, local state, API audit
```

## Security notes

- No custom kernel driver, no bypassing Windows security.
- Device tokens and passwords are never logged; tokens are stored encrypted at rest.
- Local IPC is allowlisted and validated; kiosk/agent pipes use Windows ACLs.
- Updates are checked against GitHub releases and verified before apply.

## License

Licensed under the [Apache License 2.0](LICENSE).
