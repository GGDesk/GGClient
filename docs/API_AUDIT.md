# API Audit — existing contracts the Windows Client must use

Audited 2026-12-20 against `GGDesk/API` (docs + code) and `GGDesk/Panel` usage. The API is authoritative; the Client adapts to it, never the reverse (in Phase 1).

## Device endpoints (implemented, Phase 1 uses these)

Auth: header `X-Device-Token: <raw token>`. Server stores only SHA-256 hash (`device_credentials.token_hash`), updates `last_used_at`, rejects revoked tokens with `401 {"error":{"code":"unauthorized","message":"Invalid device token"}}`. Missing header → 401.

### POST /api/v1/device/heartbeat

Request: `{"agent_version": string|null (max 80), "hardware_info": object|null}`

Response 200: `{"pc_id": uuid, "status": "available"|"occupied"|"maintenance"|"offline"|"disabled", "received_at": ISO-8601 UTC}`

Side effects server-side: sets `last_heartbeat_at`, `agent_version`, `hardware_info`; sets `enrolled_at` on first heartbeat; writes audit `pc.heartbeat`; emits `pc.heartbeat` (+ `pc.status_changed` on change) WebSocket events. PC `status` is derived: disabled > maintenance > offline (heartbeat age > `PC_OFFLINE_THRESHOLD_SECONDS`, default 120s) > occupied (active session) > available.

Agent implication: heartbeat at least every 30s keeps a healthy PC well inside the 120s window even with one missed beat. Include jitter; never burst.

### GET /api/v1/device/me

Response 200:
```json
{
  "pc": {
    "id", "tenant_id", "branch_id", "name", "status", "is_simulated", "enrolled",
    "hardware_info": {}, "agent_version", "last_heartbeat_at", "enabled",
    "maintenance_mode", "active_session": {"session_id","customer_id","customer_name","started_at"} | null,
    "created_at", "updated_at",
    "games": [
      {"pc_id","game_id","name","artwork_url","description","enabled",
       "exe_path","launch_args","working_dir","is_installed","updated_at"}
    ]
  },
  "pending_commands": [
    {"id","pc_id","command_type","payload":{},"status","created_at","sent_at","acknowledged_at","result"}
  ]
}
```

Notes: `games` are the per-PC assignments (PC override else game default for exe/args/working_dir). `pending_commands` are only `status="pending"`, oldest first. There is no separate "games changed" push — polling `/device/me` is the sync mechanism in Phase 1.

### POST /api/v1/device/commands/{command_id}/ack

Request: `{"success": bool, "result": object|null}` → 200 command with `status` = `acknowledged` (success) or `failed`, `acknowledged_at`, `result` echoed. Unknown/other-PC command → `404 {"error":{"code":"command_not_found"}}`. Writes audit `pc.command_acknowledged`.

Agent implication: ack is the only completion signal. If the ack HTTP call fails, the command stays `pending` server-side and will be re-delivered — hence the local execution store + ack outbox in `LOCAL_STATE.md` (execute once, ack until it sticks).

## Staff-side provisioning and commands (Panel → API, for context)

- Create real PC: `POST /tenants/{t}/pcs` with `is_simulated=false`.
- Issue credential: `POST /tenants/{t}/pcs/{id}/device-credentials` `{label?}` → `{credential:{id,label,created_at,revoked_at,last_used_at}, token}` — raw token once.
- Revoke: `DELETE .../device-credentials/{credential_id}` → 204, immediate effect.
- Queue command: `POST /tenants/{t}/pcs/{id}/commands` `{command_type (1-80 chars, free-form), payload}` → pending.
- Simulated PC heartbeat (`POST .../pcs/{id}/simulate/heartbeat`, DEV_MODE only) is for Panel demos and must never be used by a real Agent.

## Customer auth (implemented; kiosk Phase 3)

- `POST /api/v1/auth/customer/login` `{tenant_slug, identifier, password}` → customer-scattered token (separate namespace; rejected by staff endpoints with 401).
- `GET /api/v1/auth/customer/me` → `{customer}`.
- Customer passwords exist only as Argon2id hashes server-side. The Client must never persist a customer password (session tokens, if cached for reconnect, belong in protected storage and are Phase 3+).

## Sessions (staff endpoints exist; device endpoints do not yet)

Existing session flow (staff token): `POST /tenants/{t}/sessions` (Idempotency-Key, reserves full wallet balance), `POST .../sessions/{id}/end` (Idempotency-Key; server computes consumed = min(elapsed, reserved), released = remainder), `GET` list/detail with live accounting. The API is authoritative for all accounting; the Client displays `expires_at`/live values but never computes balances.

**Missing for the kiosk (Phase 3 prerequisite, API work):** device-authenticated session start/end/current. Until that lands, the kiosk cannot start a real session on its own. Any Phase 3 plan that calls staff endpoints with a customer token is wrong — customer tokens are rejected (verified live in Milestone 4 smoke tests).

## Error envelope and retry guidance

All errors: `{"error": {"code": string, "message": string, "details"?: [...]}}`.

| Situation | Agent behaviour (Phase 1) |
|---|---|
| 401 `unauthorized` | `credential_invalid`: long backoff, error log, keep snapshot, need re-provisioning. Never retry-loop tightly |
| 404 on ack (`command_not_found`) | Drop that outbox row, log warning (command belongs elsewhere/stale) |
| 429 / 5xx / network error | Exponential backoff with jitter (1s → 60s cap), heartbeat due-time slips; state persisted |
| 422 validation | Log payload shape error; treat as config/programming bug, backoff (should not happen with typed client) |

## WebSocket note

`/api/v1/ws` currently authenticates **staff** tokens only. The Agent must not depend on it in Phase 1; polling `/device/me` covers command delivery and sync. Device-token WebSocket auth is a possible later optimisation, not a Phase 1 requirement.
