# GGClient IPC Contract — Kiosk ⇄ Agent (design for review)

Transport: Windows Named Pipe `\\.\pipe\ggclient-agent` (Rust `windows` crate `CreateNamedPipeW` server side in the Agent; Kiosk connects from its Tauri Rust backend). One connection = one client session. Framing: 4-byte little-endian length + UTF-8 JSON, max frame 64 KiB, per-request timeout 10 s. No TCP port is ever opened.

## Authentication (defence in depth — all layers required)

1. **Pipe DACL:** security descriptor grants access only to SYSTEM, Administrators, and the configured kiosk user SID (written at install/provisioning). Everyone else: `ACCESS_DENIED` at connect.
2. **Process identity:** server calls `GetNamedPipeClientProcessId`, opens the process, reads its executable path, and requires it to equal the registered kiosk binary path (and, for `staff_*` methods later, a registered staff-tool binary). Mismatch → disconnect + audit journal entry.
3. **Handshake:** client sends `hello {protocol: 1, client_kind: "kiosk"}`; server replies `welcome {protocol: 1, session_id, agent_version}`. Requests without a live session are rejected. (No shared secret is needed beyond layers 1–2; adding a DPAPI-sealed challenge token is a possible Phase 4 hardening for staff tools.)
4. **Revalidation per request:** every method/parameter is schema-checked against the DTOs in `ggclient-ipc`; unknown methods and malformed frames close or error the request — never execute.

On non-Windows dev hosts the same trait is implemented over a Unix socket with peer-UID checks so the protocol is testable on Linux; production is the Windows pipe only.

## Message shape

Request: `{"id": "<uuid>", "method": "<name>", "params": {...}}`
Success: `{"id": "<uuid>", "ok": true, "result": {...}}`
Error: `{"id": "<uuid>", "ok": false, "error": {"code": "<snake_case>", "message": "<text>"}}`

Error codes: `invalid_request`, `unauthorized_client`, `unsupported_method`, `agent_not_ready`, `api_unreachable`, `no_active_session`, `game_not_found`, `game_not_installed`, `launch_failed`, `session_expired`. The Kiosk UI must render these without crashing; no raw paths/stack traces cross IPC.

## Methods

### Phase 1 (implemented)
| Method | Params | Result |
|---|---|---|
| `ping` | `{}` | `{agent_version, pc_id|null, enrolment: "provisioned"\|"needs_provisioning"\|"credential_invalid", api_reachable: bool}` |
| `get_status` | `{}` | `{pc_id, tenant_id, branch_id, pc_name, pc_status, last_heartbeat_server_time, next_heartbeat_in_s, api_reachable, games_cached: int, pending_commands: int}` |

### Phase 2/3 (designed, return `unsupported_method` until then)
| Method | Params | Notes |
|---|---|---|
| `list_games` | `{}` | From Agent's last server snapshot: `game_id`, `installation_id`, name, artwork, enabled, health (`unknown\|valid\|missing\|invalid_path`). Never includes exe paths/args. |
| `launch_game` | `{game_id, installation_id}` | Agent revalidates against its snapshot + filesystem, then launches. Kiosk supplies IDs only. |
| `stop_game` | `{game_id}` | Agent stops + confirms exit. |
| `get_session` | `{}` | Server-backed snapshot relayed/stored by Agent: session id, reserved/consumed/released, `expires_at` (server time), live remaining. |
| `start_session` | `{customer_ref}` | Phase 3+, needs API device-session endpoints; Agent forwards customer token validity, never stores password. |
| `end_session` | `{reason: "logout"\|"expired"\|"staff"}` | Agent ordering: stop game → confirm exit → API end → return accounting. |
| `staff_unlock` / `staff_lock` / `enter_maintenance` | staff session proof | Phase 4; audited; separate staff authentication, never customer token. |

## Invariants

- IPC can never request: a path, launch arguments, a shell command, a wallet credit, or a balance. There is no such method and there must never be a generic `exec`.
- The Agent treats the Kiosk as untrusted-but-authenticated: if the Kiosk process is replaced by malware running as the kiosk user, layers 1–2 still limit it to the allowlist above (worst case: launching an approved game during no session — prevented in Phase 3+ by Agent-side session checks).
- All IPC calls are journaled locally (method, outcome, ids — never passwords/tokens/paths beyond game/installation IDs).
