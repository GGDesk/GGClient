# GGClient Local State — SQLite schema, recovery and offline design

Store: `rusqlite` (bundled SQLite), WAL journal mode, `foreign_keys = ON`, `busy_timeout = 5000`. File: `%ProgramData%\GGClient\agent.db` (dev override via config/env for tests). Migrations: `PRAGMA user_version` 0 → N applied in one transaction at startup; each migration is a Rust function in `ggclient-agent-storage`. Current schema version is **3**. No plaintext secrets (device token, kiosk or staff passwords) ever in this database. The Windows installer installs `agent.toml.example` to `%ProgramFiles%\GGClient` and seeds `%ProgramData%\GGClient\agent.toml` on first install only; existing config is never overwritten and ProgramData is preserved across upgrades/uninstall.

## Schema (v3)

### v3 — workspace cache, game paths and local setup games

v3 adds first-run setup + café branding state. A v2 database upgrades in place
via migration `2 → 3`, which creates the four tables below and preserves all
existing rows.

| Table | Purpose / key columns |
|---|---|
| `workspace_cache` | single row (`singleton = 1`): `tenant_slug`, `tenant_name`, `branch_name`, `pc_name`, `updated_at`. Cached café/workspace identity from provisioning, `GET /device/me` and `GET /device/workspace`; never holds a token. `get_status` reports `workspace_name` from `tenant_name` (falling back to the generic station label only when unknown). |
| `game_paths` | PK `game_id`: `exe_path`, `working_dir`, `launch_args`, `path_source` (`panel\|local\|device`), `updated_at`. Locally remembered executable paths for panel-assigned or local/default games. Staff-saved paths override panel values (`device`/`local`), and sync never overwrites them. Executable paths are never returned over IPC or written to logs/journal. |
| `local_games` | PK `game_id`: `installation_id`, `name`, `artwork_url`, `description`, `enabled`, `updated_at`. Metadata for default/local template games configured during setup. |
| `workspace_games` | PK `game_id`: panel/workspace metadata cached from `GET /device/workspace` — `installation_id`, `name`, `artwork_url`, `description`, `enabled`, `exe_path`, `working_dir`, `launch_args`, `path_source` (`panel\|device\|null`), `updated_at`. |

**Effective game view.** The storage layer merges these tables with `game_assignments`: panel-assigned games keep their server metadata, a cached workspace path is used only when no local/device override exists, and `game_paths` wins over server/sync values (`list_effective_games`). `list_games` (kiosk) exposes only games whose effective executable path is present, so unconfigured templates never reach customers.

**Setup state.** First-run setup is needed until `setup_complete` succeeds (derived from provisioning + at least one added path). `get_setup_state`, `get_setup_games`, `setup_connect_workspace`, `setup_set_game_path` and `setup_complete` operate on these tables; `setup_set_game_path` forwards panel-assigned games to `PUT /device/games/{game_id}/installation` when connected and always persists the local override. Journal events (`setup.workspace_connected`, `setup.game_path_saved`, `setup.completed`, `setup.workspace_games_cached`, `workspace.cache_updated`) contain IDs/sources/counts only — never tokens, executable paths or launch arguments.

### v2 — lockdown/maintenance

v2 adds the lockdown/maintenance tables below. Existing v1 databases upgrade
in place (migration `1 → 2` creates the new table and preserves all existing
rows; covered by `v1_database_upgrades_to_v2_preserving_data`).

| Table | Purpose / key columns |
|---|---|
| `meta` | `key` PK, `value` — `installation_id` (random UUID, created once), `agent_version_seen` |
| `provisioning` | single row: `pc_id`, `tenant_id`, `branch_id`, `pc_name`, `api_base_url`, `token_ciphertext` BLOB (machine-scoped DPAPI), `token_fingerprint` (first 16 hex of SHA-256(token) — diagnostics only, not usable as a credential), `provisioned_at`, `last_validated_at` |
| `api_state` | single row: `last_heartbeat_request_at`, `last_heartbeat_server_received_at` (from API `received_at` — the trusted clock anchor), `last_status`, `consecutive_failures`, `next_retry_at`, `credential_state` (`ok\|invalid\|unknown`) |
| `pc_snapshot` | single row: `raw_json` (last `/device/me` pc object), `status`, `active_session_json`, `received_at` |
| `game_assignments` | PK `(pc_id, game_id)`: `installation_id` (stable local id per pc+game, generated on first sight), `name`, `artwork_url`, `description`, `enabled`, `exe_path`, `launch_args`, `working_dir`, `is_installed_server`, plus Agent-observed `health_status` (`unknown\|valid\|missing\|invalid`) and `health_checked_at` (filled Phase 2; `unknown` in Phase 1) |
| `pending_commands` | PK `command_id`: `pc_id`, `command_type`, `payload_json`, `received_at`, `executed_at`, `execution_result_json` — the execute-once store |
| `command_outbox` | PK `command_id` FK: `success`, `result_json`, `ack_attempts`, `last_ack_at`, `acked_at` (null until server confirms) |
| `local_sessions` | PK `session_id`: `customer_id`, `pc_id`, `reserved_seconds`, `server_started_at`, `server_expires_at`, `state` (`active\|ending\|ended\|expired`), `allowance_anchor_server_time`, `anchor_monotonic_ms` — populated in Phase 3/5; table exists in v1 so recovery logic is exercised early |
| `offline_events` | queued outbound events awaiting reconciliation (Phase 5): `id` PK, `event_type`, `payload_json`, `idempotency_key` UNIQUE, `created_local_at`, `sent_at` |
| `journal` | autoincrement `id`, `event_type`, `entity_id`, `details_json` (no secrets; no passwords/emails), `created_at` — local operational audit trail; server `audit_logs` remain authoritative for staff actions |
| `lockdown_state` | single row (`singleton = 1`) storing kiosk lockdown + maintenance state as typed columns plus JSON snapshots — see below |

### `lockdown_state` (v2)

| Column | Meaning |
|---|---|
| `installed` | `1` when kiosk lockdown is installed on this PC |
| `lockdown_state` | `inactive`, `installed`, `needs_reboot`, or `error` |
| `kiosk_user`, `kiosk_sid`, `kiosk_exe` | kiosk account name (`GGKiosk`), resolved SID and absolute kiosk executable path |
| `maintenance_duration_s` | authorized staff maintenance window in seconds (`300..3600`, default `900`) |
| `policy_snapshot_json` | JSON snapshot of policy registry values captured before lockdown (`{version, entries:[{path,name,present,value,kind}]}`) for restore on removal |
| `keyboard_filter_snapshot_json` | JSON snapshot of WEKF settings/predefined/custom rules before lockdown (`{filter_enabled, predefined:[{id,enabled}], custom:[{id,enabled}]}`) |
| `reboot_required` | whether a reboot is needed for applied lockdown settings to take effect |
| `maintenance_state` | `idle`, `authorized`, `active`, or `relocking` |
| `maintenance_authorization_id` | API-issued authorization UUID for the current window |
| `maintenance_staff_user_id`, `maintenance_staff_name` | API-returned staff identity for the audit record (no email/password) |
| `maintenance_expires_at`, `maintenance_started_at` | RFC 3339 UTC timestamps (server-provided expiry, local start time) |
| `maintenance_reason` | optional staff-entered reason (trimmed, max 200 chars), shown locally only; never written to journal details/logs |
| `keyboard_filter_pending` | `1` when WEKF rules could not be applied before a required reboot |
| `last_applied_at`, `last_applied_actions_json` | last apply/remove/relock timestamp and sanitized action labels |
| `last_error` | sanitized last lockdown/maintenance error (no OS secrets/arguments) |
| `updated_at` | last mutation timestamp |

### Secrets policy for lockdown/maintenance state

- The `GGKiosk` local-account password is generated from the OS RNG
  (`BCryptGenRandom`) at apply time, passed only to the local account API and
  the LSA `DefaultPassword` secret (used by Winlogon autologon), and zeroized.
  It is **never** persisted in SQLite, the token file, config, logs, journal or
  PowerShell arguments.
- Staff passwords are never stored, journaled, logged or audited; only the
  staff user id/name, authorization id, expiry, duration, and optional reason
  are kept. The device token remains in the DPAPI-protected token file only.
- Lockdown apply snapshots capture existing registry/WEKF configuration values
  (not credentials). Shell Launcher XML and PowerShell scripts that carry the
  kiosk path are passed via `-EncodedCommand`; scripts never contain passwords.

### Maintenance state machine

`idle` → (`staff_unlock` API success) → `authorized` (response returned to
kiosk) → (worker disables autologon + logs off kiosk sessions) → `active` →
(`staff_lock`, admin `end_maintenance`, expiry tick, or startup reconciliation)
→ `relocking` → (controller restores autologon, logs off non-kiosk sessions,
schedules one reboot, marker cleared) → `idle`.

- The expiry loop runs every ~5 s and atomically flips `authorized|active` to
  `relocking` before acting so concurrent ticks cannot double-fire.
- Startup reconciliation: valid unexpired maintenance is kept active and
  autologon stays off; expired maintenance or an interrupted `relocking` state
  clears the marker **before** scheduling the reboot, so the next boot sees
  `idle` and never loops. Pending keyboard filter rules are re-applied and
  `keyboard_filter_pending` resets.
- Admin `lockdown_apply`/`lockdown_remove` are refused (`maintenance_active`)
  while maintenance is not idle.

### Local audit/journal events

| Event | When | Details (no secrets) |
|---|---|---|
| `lockdown.applied` | admin apply succeeds | state, reboot_required, kiosk_user, maintenance_duration_s, actions, keyboard_filter_pending |
| `lockdown.apply_failed` | controller apply fails | category |
| `lockdown.removed` | admin remove succeeds | reboot_required, actions |
| `lockdown.remove_failed` | controller remove fails | category |
| `lockdown.keyboard_filter_reapplied` | startup re-applied pending WEKF rules | action_count |
| `maintenance.unlock_requested` | staff unlock authorized by API | authorization_id, staff_name, expires_at, duration_s |
| `maintenance.denied` | API rejected/failed or state conflict | category (reason category only) |
| `maintenance.started` | autologon off + kiosk logoff done (or startup kept active) | authorization_id, staff_name, expires_at, actions / source |
| `maintenance.relocked` | manual lock / admin end / interrupted-relock recovery | authorization_id, reason |
| `maintenance.expired` | expiry tick or startup detection | authorization_id, reason |
| `maintenance.failed` | controller maintenance/relock failure | authorization_id, category, phase |

## Recovery model

Startup order: acquire single-instance mutex → open DB (WAL recovery automatic) → run migrations → load provisioning/snapshot → reconcile outbox (commands executed but unacked are re-acked before any new execution) → reconcile lockdown/maintenance state (valid maintenance stays active; expired/interrupted maintenance clears its marker before one relock; pending keyboard filter rules re-applied) → resume heartbeat/sync and maintenance expiry loops with backoff seeded from persisted `consecutive_failures`.

| Failure | Behaviour |
|---|---|
| Power loss / kill mid-write | SQLite WAL replays or rolls back the partial transaction; counters re-derive from server on next sync |
| DB file corrupt/unreadable | Move file to `agent.db.broken-<timestamp>`, start fresh, re-provision from stored DPAPI token (token file is separate: `device-token.dpapi` beside the DB), full re-sync from `/device/me`. Never guess state |
| Token file missing/corrupt, DB fine | State `needs_provisioning`; heartbeat loop idles; keep snapshot; technician re-provisions |
| Legacy v0.3.0 user-scoped `device-token.dpapi` after upgrade | LocalSystem service cannot decrypt it (`DPAPI CryptUnprotectData failed`, state stays `needs_provisioning`); stop `GGClientAgent`, re-run `provision` as elevated administrator with the same raw device token, and restart the service to overwrite the token file and provisioning row with machine-scoped ciphertext (or re-run the kiosk first-run setup wizard while the service runs). If the service runs under the same Windows account that provisioned, the legacy user-scoped blob still decrypts. No schema migration |
| 401 from API (revoked token) | `credential_invalid`: stop retrying hot, backoff to 5 min, error log + journal, UI status via IPC `ping`. Snapshot and assignments retained for diagnosis |
| Clock changed/skewed | Server `received_at` anchors are authoritative; elapsed-time math uses (server_anchor, monotonic elapsed) pairs, never wall-clock differences alone |
| Two agents started | Second instance exits immediately (mutex); journal the failed start |
| Command ack lost (network) | Command re-delivered by server; `pending_commands` shows executed → outbox retries ack only, no re-execution |
| `/device/me` unreachable at boot | Work from snapshot (status display + Phase 5 allowance), retry sync with backoff; never fabricate assignments |

## Offline behaviour (design; enforcement lands Phase 5)

Principles from the brief, made concrete:

1. An authorised session continues **only within its locally recorded reserved allowance**: allowance end (server time) = `server_started_at + reserved_seconds`, stored in `local_sessions` at start. While offline the Agent estimates elapsed from the monotonic anchor; local estimate is for *stopping*, never for billing truth.
2. No new customer logins, no new session starts, no wallet credits while offline. The API is the only source of credits and reservations.
3. Events generated offline (session end observed, game exit, expiry hit) go to `offline_events` with a stable `idempotency_key`; on reconnect they are sent in order and duplicates are absorbed by key + server-side idempotency.
4. Reconciliation trusts server timestamps: server computes consumed/released; the client submits observed monotonic durations as hints in `result` payloads only.
5. If the local allowance is exhausted while offline, the Agent stops the game (customer access ends first — invariant §5.2 of `ARCHITECTURE.md`) and queues the session-end event for reconciliation.

Failure cases explicitly designed for: API down at boot; heartbeat 401 mid-session; network loss exactly during ack; agent restart during an active offline session (allowance survives via `local_sessions` + anchor); kiosk killed while game runs (Agent keeps monitoring and enforces expiry); system sleep/hibernate (monotonic clock excludes suspend on Windows — treat wake-up gap as consumed-or-expired conservatively: if uncertain, end the allowance rather than grant free time, and let the server reconcile).

## Session end ordering (invariant for Phase 3/5)

Stop game → confirm process exited → Kiosk locks to login/top-up → API end-session → reserved remainder released by server. Reversing steps 2–4 (releasing before exit) is a correctness bug, not an optimisation.
