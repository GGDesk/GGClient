# GGClient IPC Contract — Kiosk / Admin CLI ⇄ Agent

Two local IPC endpoints are exposed by the GGClient Agent:

| Endpoint | Peer | Windows transport | Linux dev transport |
|---|---|---|---|
| Kiosk channel | GGClient Kiosk | Named pipe `\\.\pipe\ggclient-agent` (`pipe_name` configurable) | `<state_dir>/agent.sock` (mode `0600`) |
| Admin channel | `ggclient-agent` CLI, run by an elevated administrator | Named pipe `\\.\pipe\ggclient-agent-admin` | `<state_dir>/admin.sock` (mode `0600`) |

One connection = one client session. Framing is a 4-byte little-endian length
prefix followed by UTF-8 JSON, max frame 64 KiB, per-request timeout 10 s
(the CLI uses a longer timeout for admin operations). No TCP port is opened.

## Authentication (defence in depth)

1. **Pipe DACL / socket permissions.**
   - Kiosk pipe: SYSTEM, Builtin Administrators, and the configured kiosk user
     SID when configured. The all-in-one installer seeds `kiosk_sid` (installing
     user) and `kiosk_exe` on first install so an unelevated kiosk can complete
     first-run setup against the LocalSystem service; once lockdown is applied,
     the persisted lockdown `kiosk_sid`/`kiosk_exe` (dedicated `GGKiosk`
     account and installed kiosk path) override config.
   - Admin pipe: SYSTEM and Builtin Administrators **only**; the kiosk SID is
     never granted access.
   - Linux development sockets: mode `0600`, and every accepted connection is
     checked against the agent's effective UID (`peer_cred`); mismatches are
     rejected before the handshake and journaled as `ipc.peer_rejected`.
2. **Process identity.** The server calls `GetNamedPipeClientProcessId`,
   opens the process and reads its executable path.
   - Kiosk pipe: must equal the registered kiosk binary (`kiosk_exe` from the
     persisted lockdown state when installed, otherwise config).
   - Admin pipe: must equal the running agent executable (`ggclient-agent.exe`
     CLI). Mismatch → disconnect + `ipc.peer_rejected` journal entry.
3. **Handshake.** Client sends `hello {protocol: 1, client_kind}`; server
   replies `welcome {protocol: 1, session_id, agent_version}`. Existing kiosk
   clients omit nothing and keep the default `client_kind: "kiosk"`; the admin
   CLI sends `client_kind: "admin"`. The server requires the `client_kind`
   matching its handler (`kiosk` on the kiosk endpoint, `admin` on the admin
   endpoint). A mismatch is rejected with `unauthorized_client`; the kiosk
   cannot connect to the admin endpoint and the admin client cannot connect to
   the kiosk endpoint. Requests without a live session are never dispatched.
4. **Per-request revalidation.** Every method and parameter set is
   schema-checked against strict DTOs in `ggclient-ipc`
   (`deny_unknown_fields`, length ranges, path validation). Unknown methods and
   malformed frames return an error response and never execute.
5. **Channel isolation.** The dispatcher checks the method against the
   handler's `client_kind`: the kiosk endpoint rejects admin methods, and the
   admin endpoint rejects kiosk-only methods (`unsupported_method`, message
   ``Method '<name>' is not supported on the <kiosk|admin> channel``). `ping`
   is shared.

## Message shape

- Request: `{"id": "<uuid>", "method": "<name>", "params": {...}}`
- Success: `{"id": "<uuid>", "ok": true, "result": {...}}`
- Error: `{"id": "<uuid>", "ok": false, "error": {"code": "<snake_case>", "message": "<text>"}}`

Error codes: `invalid_request`, `unauthorized_client`, `unsupported_method`,
`agent_not_ready`, `api_unreachable`, `invalid_credentials`, `forbidden`,
`rate_limited`, `no_active_maintenance`, `maintenance_active`,
`lockdown_not_installed`, `unsupported_platform`, `unsupported_edition`,
`invalid_kiosk_exe`, `lockdown_error`, plus the existing
`no_active_session`, `game_not_found`, `game_not_installed`, `launch_failed`,
`session_expired`, and the first-run setup codes
`workspace_connect_failed`, `workspace_not_connected`, `workspace_unavailable`,
`path_not_found`, `invalid_path`, `game_not_assigned`, `setup_save_failed`,
`setup_incomplete`, `setup_unavailable`. The Kiosk UI must render these codes
without crashing; no raw paths, stack traces or OS error details cross IPC.

## Methods

### Shared

| Method | Params | Result |
|---|---|---|
| `ping` | `{}` | `{agent_version, pc_id\|null, enrolment: "provisioned"\|"needs_provisioning"\|"credential_invalid"\|"admin", api_reachable: bool}` |

### Kiosk channel (implemented)

| Method | Params | Result |
|---|---|---|
| `get_status` | `{}` | `{pc_id, tenant_id, branch_id, pc_name, pc_status, last_heartbeat_server_time, next_heartbeat_in_s, api_reachable, games_cached: int, pending_commands: int, workspace_name, needs_setup: bool, setup_completed: bool}` (requires provisioning + readable token). `workspace_name` is the cached café/tenant name and falls back to `GGDesk Station` only when unknown; `needs_setup` is derived from persisted setup state |
| `list_games` | `{}` | `{games: [{game_id, installation_id, name, artwork_url, description, enabled, health: "unknown"\|"valid"\|"missing"\|"invalid_path"}]}` — **only games with an added effective executable path** (panel-assigned games with a path from panel/device/local override, or local template games staff configured). Cached server/library metadata; never includes executable paths/arguments |
| `get_setup_state` | `{}` | `{needs_setup: bool, workspace: {slug?, name?}\|null, games: [{game_id, installation_id, name, artwork_url, description, enabled, path_added: bool, path_source: "panel"\|"device"\|"local"\|null}]}`. Every setup state call is kiosk-safe: no executable paths, working directories, launch arguments or tokens |
| `get_setup_games` | `{}` | `{games: [...]}` with the same safe card shape. Requires a connected workspace (`workspace_not_connected`). Calls `GET /device/workspace` when connected: returns enabled panel games (with `path_added` true when an effective `exe_path` exists, `path_source` `panel` or `device`) plus local template games with a saved path; if the panel list is empty it returns default templates (Valorant, Counter-Strike 2, GTA V, Fortnite, Apex Legends, Dota 2; ids `default-valorant`, `default-cs2`, `default-gtav`, `default-fortnite`, `default-apex-legends`, `default-dota-2`) with `path_added` false unless configured locally. Offline/unreachable API falls back to the local cache (`workspace_unavailable`/`api_unreachable` when no cache is available) |
| `setup_connect_workspace` | `{workspace_slug, pairing_code}` or `{workspace_slug, device_token}` — exactly one; `deny_unknown_fields` | For a pairing code, first calls unauthenticated `POST /device/pair` with `{"workspace_slug":"...","code":"123456"}` (no `X-Device-Token` header), requires a usable `token` in the response while tolerating extra fields, then uses that returned raw token for the existing flow. Both forms then validate via `GET /device/me`: the returned `tenant.slug` must match `workspace_slug` case-insensitively. Pairing/credential failures map to generic `workspace_connect_failed` errors and **nothing is stored**. Success stores provisioning + raw token via the existing `provision()` / secret protector, caches tenant slug/name/branch, journals `setup.workspace_connected` and returns `{connected: true, workspace: {name, slug}, station_name}`. Pairing codes and tokens are never logged or echoed |
| `setup_set_game_path` | `{game_id, exe_path, working_dir?, launch_args?}` (`deny_unknown_fields`) | Validates `game_id` and an absolute executable path (`X:\...`/`X:/...`, UNC `\\server\share\...` or POSIX `/...` for dev), 1–512 chars, no control chars, no `.`/`..` components, no trailing separator; optional `working_dir` (absolute dir) and `launch_args` (≤1024 chars, no control chars). On Windows checks the executable exists (`path_not_found`); portable tests inject a path checker. Connected + panel-assigned game → forwards `PUT /device/games/{game_id}/installation` (404 → `game_not_assigned`, 422 → `invalid_path`, `accepted: false` → `setup_save_failed`), persists the local override and returns `{game_id, saved: true, path_source: "panel"}`. Default/local template or offline → persists a local game entry + path locally and returns `path_source: "local"`. The stored path is **never** returned |
| `setup_complete` | `{}` (or `{game_ids?: [string]}`; `deny_unknown_fields`) | Requires a connected workspace (`workspace_not_connected`) and at least one game with an added path (`setup_incomplete`); when `game_ids` is supplied every ID must have an added path. Persists the completed flag, journals `setup.completed`, returns `{completed: true}`. Idempotent when re-run |
| `launch_game` | `{game_id, installation_id}` | `{launched: true, game_id}`; the agent revalidates against its snapshot + filesystem and launches only assigned executables |
| `staff_unlock` | `{email, password, reason?}` | `{authorization_id, staff_name, expires_at, duration_s, state: "maintenance_pending"}` |
| `superadmin_unlock` | `{password}` (`deny_unknown_fields`; object only, arrays rejected) | Same `{authorization_id, staff_name: "Super admin", expires_at, duration_s, state: "maintenance_pending"}` result and maintenance overlay flow as `staff_unlock`, using the single Panel-managed super admin password. Kiosk-channel only |
| `staff_lock` | `{}` (literal empty object) | `{state: "relocking"}` |
| `get_lockdown_status` | `{}` (literal empty object) | `{lockdown_state: "inactive"\|"installed"\|"needs_reboot"\|"error", maintenance_state: "idle"\|"authorized"\|"active"\|"relocking", maintenance_expires_at: string\|null, kiosk_user: string\|null}` |
| `check_for_updates` | `{}` (literal empty object) | `{triggered: bool}`. Non-blocking wake-up for the agent's isolated update loop (kiosk startup calls it once the agent is reachable); `true` when the request woke the loop, `false` when `auto_update` is disabled or no update loop is configured. It returns no update result and never blocks on GitHub. Kiosk-channel only; not a Tauri/webview command |

Not yet implemented (return `unsupported_method`):
`stop_game`, `get_session`, `start_session`, `end_session`,
`enter_maintenance`.

### Admin channel (implemented)

| Method | Params | Result |
|---|---|---|
| `lockdown_status` | `{}` (literal empty object) | `{lockdown_state, reboot_required, kiosk_user, kiosk_sid, kiosk_exe, maintenance_state, maintenance_expires_at, maintenance_duration_s, policy_snapshot_present, keyboard_filter_snapshot_present, keyboard_filter_pending, last_applied_at, last_error, platform}` |
| `lockdown_apply` | `{kiosk_exe, maintenance_duration_s?}` | `{state: "installed"\|"needs_reboot", reboot_required, kiosk_user: "GGKiosk", kiosk_sid, kiosk_exe, maintenance_duration_s, actions: [string]}` |
| `lockdown_remove` | `{}` (literal empty object) | `{state: "inactive", reboot_required: true, actions: [string]}` |
| `end_maintenance` | `{}` (literal empty object) | `{state: "relocking"}`, or `no_active_maintenance` when idle |

## Parameter and behavior rules

### `staff_unlock`

- `email`: trimmed, 1–255 characters, no control characters.
- `password`: 1–256 characters, non-empty; never logged, audited, stored or
  included in journal details (`Debug` prints `<redacted>`). Never create an
  auth session or token.
- `reason`: optional, at most 200 characters; stored locally for the audit
  record and forwarded to the API (never into journal details).
- Requires a provisioned agent with a readable device token
  (`agent_not_ready` otherwise) and an installed lockdown record with idle
  maintenance (`lockdown_not_installed` / `maintenance_active` otherwise).
- Calls `POST /api/v1/device/staff-unlock` with `X-Device-Token`, the configured
  `maintenance_duration_s` (default 900 s, 300–3600) and an 8 s timeout. API
  error mapping:
  - 401 `invalid_credentials` → `invalid_credentials` (generic message)
  - 403 `forbidden` → `forbidden`
  - 429 → `rate_limited`
  - 5xx / network / timeout → `api_unreachable`
- On success, persists maintenance state `authorized` (authorization id, staff
  id/name, expiry, start time, reason — no password), journals
  `maintenance.unlock_requested`, and returns `maintenance_pending` before the
  OS side effect runs. The background worker then disables Winlogon autologon and
  logs off kiosk sessions, marks the state `active`, journals
  `maintenance.started`, and reports `started` to the API.
- On denial, journals `maintenance.denied` with `{category}` only and returns
  the mapped error code; maintenance state remains `idle`.
- Requesting unlock while maintenance is already authorized/active/relocking
  returns `maintenance_active`.

### `superadmin_unlock`

- `password`: exactly the single field (`deny_unknown_fields`, must be a JSON
  object); 1–256 characters, non-empty, no control characters; never trimmed,
  logged, audited, stored, journaled, returned or included in `Debug` output
  (prints `<redacted>`). Never creates an auth session or token. The password
  itself is set and updated in GGDesk Panel — never configured locally.
- Kiosk-channel only: admin-channel requests, and kiosk methods on the admin
  channel, return `unsupported_method`. Synchronous `dispatch_request` rejects
  it as requiring async dispatch; `dispatch_request_async` validates the params
  before invoking the handler.
- Requires a provisioned agent with a readable device token
  (`agent_not_ready` otherwise) and an installed lockdown record with idle
  maintenance (`lockdown_not_installed` / `maintenance_active` otherwise).
- Calls `POST /api/v1/device/superadmin-unlock` with `X-Device-Token`, the
  configured `maintenance_duration_s` (default 900 s, 300–3600) and an 8 s
  timeout. The API verifies the tenant's super admin password (rate-limited);
  it returns `StaffUnlockResponse` with `staff_name: "Super admin"` and
  `staff_user_id` possibly `null` when the tenant has no active owner. API
  error mapping:
  - 401 `invalid_credentials` → `invalid_credentials`, message
    `Incorrect super admin password.`
  - 403 `forbidden` → `forbidden` (super-admin-specific copy)
  - 429 → `rate_limited`
  - 5xx / network / timeout → `api_unreachable`
  - other validation/contract errors → `invalid_request` / shared mapping
- On success, follows the same maintenance state transition as `staff_unlock`:
  persists `authorized` (authorization id, optional staff id, staff name
  `Super admin`, expiry, start time — no password, no reason), journals
  `maintenance.unlock_requested` (never the password), returns
  `maintenance_pending`, then the background worker enters maintenance.
- On denial, journals `maintenance.denied` with `{category}` only (never the
  password) and returns the mapped error code; maintenance state remains
  `idle`.

### `staff_lock`

- Requires authorized or active maintenance. Transitions to `relocking` and
  schedules the relock worker (restore autologon, log off non-kiosk sessions,
  clear the maintenance marker, journal `maintenance.relocked`, report
  `relocked`, reboot once). Already `relocking` is idempotent and returns
  `relocking`; idle/absent returns `no_active_maintenance` or
  `lockdown_not_installed`.
- No active maintenance window returns `no_active_maintenance`.

### `get_lockdown_status`

- Requires provisioning + readable token. Reads the persisted lockdown record
  only; never exposes `kiosk_exe`, `kiosk_sid`, snapshots or errors.

### `check_for_updates`

- Kiosk-channel only and requires a literal `{}` (null, arrays, strings and
  extra keys are rejected as `invalid_request`); it never accepts an update
  source, URL, version or force flag.
- The handler only marks the shared update-loop trigger pending and wakes the
  loop; it performs no network, filesystem or swap work on the IPC request.
  `triggered: false` is returned when `auto_update` is disabled or the runtime
  has no update client/loop wired, so older or disabled agents are a safe
  no-op. Parameters and results are fixed shapes; no token or path is read.
- Kiosk startup sends this after launch, retrying only transient
  `agent_unreachable` failures while the Windows service starts (bounded to
  20 attempts, 3 s between retries), then stops on success, `triggered: false`,
  `unsupported_method` (older agent) or any other error. The method is
  internal to the Tauri Rust shell and is not exposed in `invoke_handler`.

### First-run setup rules

- All five setup methods are **kiosk-channel only** (kiosk `client_kind`);
  the admin channel rejects them as `unsupported_method`. Parameter structs use
  `deny_unknown_fields`; `Debug` redacts the device token, pairing code and all
  path/arg fields; error messages never echo supplied secrets or paths.
- `setup_connect_workspace` accepts exactly one of `pairing_code` or
  `device_token`; missing or ambiguous forms are rejected as `invalid_request`.
- `workspace_slug`: trimmed 1–100 chars, starts with an ASCII letter/digit and
  contains only ASCII letters, digits, `.`, `_` or `-`.
- `pairing_code`: exactly 6 ASCII digits (no whitespace or trim). The Agent
  exchanges it unauthenticated at `POST /device/pair`; the code is not stored.
- `device_token`: trimmed, non-empty, ≤ 4096 bytes, no control characters.
  This legacy fallback skips pairing and uses the token directly with
  `GET /device/me`.
- `setup_set_game_path` path rules: absolute Windows drive (`X:\` or `X:/`),
  UNC (`\\server\share\...`) or POSIX (`/...`) path accepted for development;
  must include at least one path component (drive/UNC root alone rejected),
  no `.`/`..` components, no control characters, `exe_path` ≤ 512 chars and
  must not end with a separator. `working_dir` follows the same rules as a
  directory (`require_file = false`). `launch_args` is trimmed, optional,
  ≤ 1024 chars, no control characters. On non-Windows hosts the real
  filesystem existence check is a no-op; on Windows missing executables return
  `path_not_found`. The portable validation and injected path checker are
  unit-tested on Linux.
- `setup_set_game_path` panel-assigned game IDs come from the live
  `/device/workspace` list or cached `workspace_games`; default/local template
  IDs (`default-*` or `local_games`) are saved locally. Unknown IDs →
  `game_not_found`.
- Journal events for setup (`setup.workspace_connected`,
  `setup.game_path_saved`, `setup.completed`, `setup.workspace_games_cached`,
  `workspace.cache_updated`) record IDs, sources, counts and flags only —
  never tokens, executable paths or launch arguments.
- Sync (`GET /device/me`) caches tenant slug/name/branch from `tenant`/`branch`
  (preserving any previously cached value when the API omits it) and updates
  `workspace_name` in `get_status`. Sync never overwrites locally saved
  `game_paths` overrides.

### `lockdown_apply`

- `kiosk_exe`: absolute Windows path (`X:\...` or `X:/...`), 1–512 characters,
  must name a `.exe` file, no `..`, quotes or control characters. Failures are
  rejected as `invalid_request` before reaching the OS controller.
- `maintenance_duration_s`: default `900`, inclusive range `300..=3600`.
- Rejected with `maintenance_active` while maintenance is not idle.
- Returns `unsupported_platform` on non-Windows hosts, `unsupported_edition` on
  unsupported Windows editions, `invalid_kiosk_exe` for path failures,
  `lockdown_error` for sanitized OS/script failures. A failed apply persists
  `lockdown_state = "error"` and `last_error` and journals
  `lockdown.apply_failed` with `{category}` only.

### `lockdown_remove`

- Requires an installed lockdown (`lockdown_not_installed` otherwise).
  Restores the policy/keyboard-filter snapshots, clears Shell Launcher, turns
  off autologon and clears the LSA `DefaultPassword` secret. Always reports
  `reboot_required: true` and journals `lockdown.removed`.

### `end_maintenance`

- Same state transition as `staff_lock` (admin channel), returning
  `{state: "relocking"}` while authorized/active/relocking and
  `no_active_maintenance` when idle.

## Invariants

- IPC can never **return** a path for games, launch arguments, a shell command,
  a wallet credit or a balance. The single write-only exception is kiosk
  `setup_set_game_path`: staff may submit one absolute executable path during
  first-run setup, which is forwarded once to the agent (and `PUT
  /device/games/{id}/installation` when panel-assigned) and never echoed back —
  setup responses contain only `path_added`/`path_source` flags. Admin
  `lockdown_apply` still supplies the absolute kiosk executable. There is no
  generic `exec`.
- The Kiosk is treated as untrusted-but-authenticated: even if the kiosk
  process is replaced by malware running as the kiosk user, the pipe DACL,
  process-identity check, channel isolation and allowlist confine it to the
  kiosk methods above. It can never call admin lockdown methods.
- The admin pipe is restricted to SYSTEM and Builtin Administrators and to the
  agent executable, so only an elevated administrator on the PC can change
  lockdown configuration.
- All IPC calls are journaled locally (method, outcome, IDs — never passwords,
  emails, tokens or paths beyond IDs / the admin kiosk executable recorded in
  the dedicated lockdown state).
