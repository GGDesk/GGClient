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
     SID when configured.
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
`session_expired`. The Kiosk UI must render these codes without crashing; no
raw paths, stack traces or OS error details cross IPC.

## Methods

### Shared

| Method | Params | Result |
|---|---|---|
| `ping` | `{}` | `{agent_version, pc_id\|null, enrolment: "provisioned"\|"needs_provisioning"\|"credential_invalid"\|"admin", api_reachable: bool}` |

### Kiosk channel (implemented)

| Method | Params | Result |
|---|---|---|
| `get_status` | `{}` | `{pc_id, tenant_id, branch_id, pc_name, pc_status, last_heartbeat_server_time, next_heartbeat_in_s, api_reachable, games_cached: int, pending_commands: int}` (requires provisioning + readable token) |
| `list_games` | `{}` | `{games: [{game_id, installation_id, name, artwork_url, description, enabled, health: "unknown"\|"valid"\|"missing"\|"invalid_path"}]}` from the cached server snapshot; never includes executable paths/arguments |
| `launch_game` | `{game_id, installation_id}` | `{launched: true, game_id}`; the agent revalidates against its snapshot + filesystem and launches only assigned executables |
| `staff_unlock` | `{email, password, reason?}` | `{authorization_id, staff_name, expires_at, duration_s, state: "maintenance_pending"}` |
| `staff_lock` | `{}` (literal empty object) | `{state: "relocking"}` |
| `get_lockdown_status` | `{}` (literal empty object) | `{lockdown_state: "inactive"\|"installed"\|"needs_reboot"\|"error", maintenance_state: "idle"\|"authorized"\|"active"\|"relocking", maintenance_expires_at: string\|null, kiosk_user: string\|null}` |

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

- IPC can never request a path for games (only admin `lockdown_apply` supplies
  the absolute kiosk executable), launch arguments, a shell command, a wallet
  credit or a balance. There is no generic `exec`.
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
