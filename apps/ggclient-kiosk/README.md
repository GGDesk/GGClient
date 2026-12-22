# GGDesk Kiosk

Customer-facing kiosk app for GGDesk station PCs: a first-run setup wizard (connect workspace + add game paths), a minimal customer sign-in, wallet time, station status and a game launcher whose library is filtered to games with configured paths, plus a discreet staff access entry for unlocking Windows maintenance on the station. It is a standalone app in `apps/ggclient-kiosk` — it is **not** a member of the GGClient root Cargo workspace and does not modify the API, Panel, Landing or Agent apps.

## Stack

- **Frontend:** React 19, strict TypeScript, Vite 6, Tailwind CSS 4 (`@import "tailwindcss"` for preflight only; the visual system is original CSS in `src/styles/`, using the GGDesk Panel dark palette: neutral ink surfaces and white primary actions, with green success, amber warning and blue info; red is reserved for error and alert states only). The setup wizard uses neutral white/grey/black chrome, the login screen is a plain dark form, and the home screen is a full-bleed selected-game hero with a translucent right-side game rail and floating dark pills.
- **Shell:** Tauri 2 (Rust) in `src-tauri/`, with its own `[workspace]` table.
- **Local agent IPC:** path dependency on `../../../crates/ggclient-ipc` (`WindowsPipeClient` on Windows, `UnixIpcClient` on Unix).
- **Font:** self-hosted Inter Tight variable font copied from `Landing/assets/fonts/` (`src/assets/fonts/inter-tight-latin-var.woff2` + `OFL.txt`, SIL OFL 1.1).
- **Preview transport:** dependency-free in-memory mock when running in a plain browser. No Electron, .NET, remote scripts or remote fonts. Preview game heroes and rail thumbnails use real Steam CDN game banners (`https:` images); if one fails to load it falls back to a local CSS gradient/monogram cover.

## Commands

Run from `apps/ggclient-kiosk` (Node 22+, pnpm 9; `pnpm-lock.yaml` is included):

```bash
pnpm install
pnpm dev          # Vite dev server on http://127.0.0.1:1420 (strict port, used by Tauri)
pnpm typecheck    # tsc --noEmit
pnpm lint         # eslint .
pnpm build        # tsc --noEmit && vite build -> dist/
pnpm preview --host 127.0.0.1 --port 4174
```

Preview URLs:

- `http://127.0.0.1:4174/` — starts at the login screen (preview mock reports setup already complete).
- `http://127.0.0.1:4174/?preview=setup` — first-run setup wizard (`needs_setup: true`, no workspace connected yet).
- `http://127.0.0.1:4174/?preview=home` — seeded signed-in main screen (café **Neon Arcade**, skips setup).

Native development requires the Tauri 2 CLI and platform prerequisites (on Windows: WebView2 + MSVC build tools; on Linux: `pkg-config`, GTK 3, WebKitGTK 4.1 and related dev packages). The Tauri config uses `beforeDevCommand: pnpm dev`, `devUrl: http://127.0.0.1:1420`, `beforeBuildCommand: pnpm build` and `frontendDist: ../dist`. The Tauri CLI is not added as a project dependency; install it separately and point it at `src-tauri/` (for example `cargo install tauri-cli --version "^2"` and run `cargo tauri dev` / `cargo tauri build` from `src-tauri/`).

## Tauri command contract

The webview never gets a generic IPC passthrough. Only the fifteen commands registered in `src-tauri/src/lib.rs` are exposed; every failure is a typed `{ code, message }` error. Tauri commands use `rename_all = "snake_case"`, so argument keys match the JavaScript contract (`game_id`, `installation_id`, `workspace_slug`, `pairing_code`, `device_token`). The staff, super admin and setup commands define their own local serde request/result structs in the kiosk crate, validate inputs in Rust, sanitize agent errors and send over the same agent pipe (`client_kind: "kiosk"`, via the existing `UnixIpcClient` / `WindowsPipeClient` transport).

| Command | JS arguments | Behaviour and result |
| --- | --- | --- |
| `login_customer` | `{ identifier, password }` | `POST {API_BASE}/auth/customer/login` with JSON `{ tenant_slug, identifier, password }`. On success stores `access_token` in managed in-memory state only and returns `{ customer }`. API errors (`{ error: { code, message } }`) are returned as typed errors. |
| `logout_customer` | none | Clears the in-memory token and resolves `{}`. |
| `refresh_customer` | none | `GET {API_BASE}/auth/customer/me` with `Authorization: Bearer <token>`. Returns `{ customer }`; a `401` clears the token and returns a typed error (`unauthorized` from the API envelope or fallback `session_expired`). |
| `get_agent_status` | none | Sends agent IPC method `get_status` with literal `{}` params. Maps the agent status (`pc_name`, `pc_status`, `workspace_name`, `needs_setup`, `setup_completed`) to `{ station_name, status, workspace_name, needs_setup, setup_completed }`, where status is normalized to `available`, `occupied`, `offline`, `maintenance` (or `unknown` when the agent reports none/unrecognised) and `workspace_name` falls back to `GGDesk Station` only when blank. |
| `list_games` | none | Sends agent IPC method `list_games` with literal `{}` params. Returns `{ games: [{ game_id, installation_id, name, artwork_url, description, enabled, health }] }`; `health` is one of `unknown`, `valid`, `missing`, `invalid_path`. The agent returns only games with an added effective executable path (panel-assigned games with a path or locally configured template games). |
| `get_setup_state` | none | Sends agent IPC method `get_setup_state` with literal `{}` params. Returns `{ needs_setup, workspace: { slug?, name? } \| null, games: [{ game_id, installation_id, name, artwork_url, description, enabled, path_added, path_source }] }`. Responses are normalized to kiosk-safe shapes; paths, arguments and tokens are never present. |
| `get_setup_games` | none | Sends agent IPC method `get_setup_games` with literal `{}` params. Returns `{ games: [...] }` (same safe card shape): enabled panel games when connected, or curated default templates when the panel list is empty. |
| `setup_connect_workspace` | `{ workspace_slug, pairing_code }` or `{ workspace_slug, device_token }` (exactly one; the other sent as `null`) | Validates the slug (`^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$`) and exactly one credential in Rust, drops the local pairing-code/token copies, and sends agent IPC `setup_connect_workspace`. `pairing_code` must be exactly 6 ASCII digits; `device_token` remains the trimmed, non-empty, ≤ 4096-byte, control-free fallback. Returns `{ connected: true, workspace: { name, slug }, station_name }`. Agent errors are re-worded with fixed safe copy while preserving the code; mismatch/invalid credentials yield `workspace_connect_failed` and secrets are never stored or echoed. |
| `setup_set_game_path` | `{ game_id, exe_path, working_dir?, launch_args? }` | Validates `game_id`, an absolute executable path (Windows drive/UNC or POSIX for dev, ≤ 512 chars, no control chars, no `.`/`..`, no trailing separator) and optional directory/args in Rust before sending agent IPC `setup_set_game_path`. Returns `{ game_id, saved: true, path_source: "panel"\|"local" }`; the stored path is never echoed, logged or returned. Errors use fixed safe copy with codes preserved (`path_not_found`, `invalid_path`, `game_not_assigned`, `setup_save_failed`, …). |
| `setup_complete` | `{ game_ids?: string[] \| null }` | Validates up to 200 game IDs in Rust and sends agent IPC `setup_complete` with `{ game_ids }` or `{}`. Returns `{ completed: true }`. Agent errors (`workspace_not_connected`, `setup_incomplete`, …) are sanitized with codes preserved. |
| `launch_game` | `{ game_id, installation_id }` | Validates both IDs in Rust (non-empty, length-bounded, no `/`, `\`, `..` or control characters) and sends agent IPC method `launch_game` with only those two IDs. The agent revalidates the cached assignment and the game files on disk, then launches the approved game detached, returning `{ launched: true, game_id }`. Failures come back as typed `{ code, message }` errors: `game_not_found`, `installation_not_found`, `game_disabled`, `game_not_installed`, `launch_failed`, `agent_not_ready`, `agent_unreachable` or `invalid_request`. Older agents may still answer `unsupported_method`, which the UI shows as “Launching isn't available on this station yet.” |
| `staff_unlock` | `{ email, password, reason? }` | Validates in Rust: trimmed email non-empty and ≤ 255 characters, password non-empty and ≤ 256 bytes without trimming, optional reason trimmed to ≤ 200 characters. Sends agent IPC method `staff_unlock` with strict params `{ email, password, reason? }` (reason omitted when empty) using the default 10 s request timeout. Returns `{ authorization_id, staff_name, expires_at, duration_s, state }` (`state: "maintenance_pending"`). The password is never logged, stored or returned; the local copy is dropped after building the one-shot IPC payload. Agent errors are re-worded in Rust with fixed user-safe strings while preserving the code. |
| `superadmin_unlock` | `{ password }` | Validates in Rust: non-empty, 1–256 characters (not trimmed), no control characters. Sends agent IPC method `superadmin_unlock` with strict params `{ password }` (object only) using the default 10 s request timeout. Returns the same `{ authorization_id, staff_name: "Super admin", expires_at, duration_s, state: "maintenance_pending" }` shape as `staff_unlock` and feeds the same `onStaffUnlocked` maintenance overlay path. The super admin password is set/updated in GGDesk Panel, never configured locally; it is never logged, stored, returned or echoed, and the local copy is dropped after building the one-shot IPC payload. Errors are sanitized like staff errors, with `invalid_credentials` mapped to `Incorrect super admin password.` |
| `staff_lock` | none | Sends agent IPC method `staff_lock` with literal `{}` params. Returns `{ state: "relocking" }`. |
| `get_lockdown_status` | none | Sends agent IPC method `get_lockdown_status` with literal `{}` params. Returns `{ lockdown_state, maintenance_state, maintenance_expires_at, kiosk_user }`, where `lockdown_state` is `inactive`, `installed`, `needs_reboot` or `error` and `maintenance_state` is `idle`, `authorized`, `active` or `relocking`. Blank optional fields are normalized to `null`; unknown enum values are rejected as `invalid_agent_response`. |

`customer` has the shape:

```json
{
  "id": "…",
  "full_name": "Alex Morgan",
  "username": "alex.morgan",
  "email": "alex@example.com",
  "wallet": {
    "available_seconds": 10020,
    "reserved_seconds": 0,
    "total_seconds": 10020,
    "currency": "time"
  }
}
```

The API's customer wallet serializer currently omits `currency`, so the shell defaults it to `"time"` and derives `total_seconds` from `available_seconds + reserved_seconds` if it is absent. Wallet values come from the server only; the UI never runs a local countdown. `reserved_seconds > 0` shows **Reserved time** (amber); otherwise **Wallet time** shows `available_seconds` (green), formatted as `h m` (for example `10020` → `2h 47m`).

### Environment

| Variable | Default | Used by |
| --- | --- | --- |
| `GGDESK_API_BASE_URL` | `https://ggapi.sparklee.space/api/v1` | Rust shell: API origin for login/refresh. Trailing slash is stripped; only `http`/`https` URLs are accepted. |
| `GGDESK_TENANT_SLUG` | `ggdesk` | Rust shell: `tenant_slug` sent in the login body. |
| `GGDESK_STATE_DIR` | `./state` | Unix only: agent socket is `<GGDESK_STATE_DIR>/agent.sock`. Windows always uses the named pipe `\\.\pipe\ggclient-agent`. |
| `VITE_GGDESK_API_BASE_URL` | same as the default API base | Frontend build-time only: origin used to resolve root-relative `artwork_url` values and allow same-origin `http` artwork. It does not change what the Rust shell calls. |

If `GGDESK_API_BASE_URL` / `VITE_GGDESK_API_BASE_URL` is pointed at a different origin, update `connect-src` in `app.security.csp` and `app.security.devCsp` in `src-tauri/tauri.conf.json` to match (no wildcard origins are used there).

### CSP and capabilities

`src-tauri/tauri.conf.json` sets:

- `default-src 'self'`
- `connect-src 'self' ipc: http://ipc.localhost https://ggapi.sparklee.space` (dev CSP additionally allows the Vite dev origin + WebSocket on `127.0.0.1:1420`)
- `img-src 'self' data: blob: https:` (allows admin-supplied and preview HTTPS game banners; images are loaded with `referrerPolicy="no-referrer"` and a failed load falls back to the local cover)
- `font-src 'self'`; `style-src 'self' 'unsafe-inline'` (inline style props carry per-card cover theme variables)
- `script-src 'self'`, `object-src 'none'`, `base-uri 'self'`, `frame-ancestors 'none'`

`src-tauri/capabilities/default.json` applies only to the `main` window and grants only `core:default`. No shell, filesystem, HTTP-plugin or generic IPC permissions are enabled, and no Tauri plugins are installed.

### Window modes (windowed setup → locked kiosk)

The single Tauri window in `src-tauri/tauri.conf.json` starts as a normal window
so first-run setup is usable:

- `title: "GGDesk Kiosk"`, `width: 1280`, `height: 715`, `minWidth: 960`,
  `minHeight: 600`, `center: true`
- `fullscreen: false`, `decorations: true`, `resizable: true`,
  `skipTaskbar: false`, `alwaysOnTop: false`

`src-tauri/src/lib.rs` manages `WindowModeState` and only enters locked kiosk
presentation when `setup_completed && !needs_setup` (provisioned station with
first-run setup finished). The transition is monotonic and applied from
`get_setup_state`, `setup_complete` and `get_agent_status`; a background
watcher re-checks `get_setup_state` every 3 s while windowed so a kiosk launched
before the service is ready still locks once ready. Locked kiosk mode sets
borderless, non-resizable, skip-taskbar, always-on-top, fullscreen; startup and
setup states reset to the normal window (centered).

The Tauri 2 `on_window_event` close guard calls `api.prevent_close()` for
`WindowEvent::CloseRequested` **only while kiosk mode is active**, so the
window can be closed during windowed setup but not after setup completes. Staff
leave the locked kiosk through maintenance relock rather than closing the
window. The CSP is unchanged: staff commands go through Tauri's own command
channel and add no external connections.

### Windows installer bundle

`src-tauri/tauri.windows.conf.json` (merged only for Windows builds) enables
the NSIS `perMachine` installer with `windows/installer-hooks.nsh` and bundles
two resources: the staged `resources/ggclient-agent.exe` and
`resources/agent.toml.example`. The agent binary is gitignored and staged by
`.github/workflows/windows-kiosk.yml` after building it with the static CRT;
local Windows Tauri builds must stage it first. The hook installs the agent and
template into `%ProgramFiles%\GGClient`, seeds
`%ProgramData%\GGClient\agent.toml` on first install only (including
`kiosk_exe` and the installing user's `kiosk_sid` for first-run pipe access),
registers/starts `GGClientAgent`, and on uninstall stops/removes the service
and deletes the Program Files agent files while preserving ProgramData state.
See the root README for the full installer flow and verification status.

## First-run setup wizard and café branding

`App.tsx` has four phases: `booting | setup | login | home`. On startup (except the `?preview=home` browser preview, which restores its seeded session exactly as before) it calls `get_setup_state`:

- `needs_setup: true` → windowed `SetupWizard` (`src/components/SetupWizard.tsx` + `src/styles/setup.css`) with normal decorations/taskbar; the shell remains windowed and closable during setup.
- `needs_setup: false` → customer login, and the shell transitions to locked fullscreen kiosk mode once `setup_completed && !needs_setup` is observed (or if setup state can't be read, it stays windowed on login).

**Step 1 — Connect workspace.** Workspace slug and a numeric 6-digit pairing code (primary) with helper text explaining where to generate the short-lived code in GGDesk Panel; a secondary **Use device token instead** toggle reveals the existing password-style device token field with show/hide as a fallback. Inline validation, disabled controls while connecting, and an inline error on invalid slug/code/token. On success the returned café name is shown (`Connected to <café name>`) and the wizard advances to game paths. If the station is already connected (setup was interrupted before completion) it resumes at Step 2 and refreshes games via `get_setup_games`.

**Step 2 — Game paths.** A step indicator reads `1 Connect workspace` / `2 Game paths`. Games from `get_setup_games` render as cards with artwork (`GameThumb`), name, description, and a `Path added` or `Add path` badge. Each unconfigured card has an inline executable path input with the neutral example placeholder `e.g. C:\Games\Valorant\valorant.exe` (never a stored path), a **Save** button, and inline errors mapped by `describeSetupError` from the error code. Configured cards show `Executable path saved` with an optional **Change path** flow. A `Refresh games` ghost button reloads the list. The footer shows how many games have a path added and the primary **Finish setup** button, disabled until at least one game has `path_added`; it calls `setup_complete` with the configured IDs, then transitions to customer login. Server paths are never rendered into the form or DOM.

Layout: full-screen, neutral white/grey/black chrome, red only for genuine inline errors (no red glows/gradients), internal scrolling in the game list with no page overflow, readable at 1270×715 and 960×600.

**Café branding and library on Home.** The top bar replaces the GGDesk logo/wordmark/tile with the café name as plain words only, taken from agent status `workspace_name` (fallback `GGDesk Station`) and truncated with an ellipsis plus a `title` attribute for long names. The library comes only from `list_games`; when empty it shows “No games configured yet, ask staff to add a game path in setup”.

**Simplified customer login.** `LoginScreen.tsx` renders only the sign-in form (username/email, password with show/hide, inline notice/errors, **Sign in**) centred on a plain dark background, a small muted **Super admin login** link centred under the Sign in button, plus a very subtle **Staff** pill in the bottom-right corner that opens the same `StaffAccessDialog` maintenance flow. Marketing hero, artwork panels, glows/grid/sweep, demo links and brand clutter are removed.

## Super admin access

The muted `Super admin login` text button on the customer login screen opens `src/components/SuperAdminDialog.tsx`, a password-only modal sharing the staff modal layout:

- **Fields:** a single Password input (`type="password"` toggled with show/hide, `maxLength=256`, `autoFocus`, `autoComplete="off"`), **Cancel**, **Unlock station**, and a close button. The heading is `Super admin access` and the copy reads `Enter the super admin password set in GGDesk Panel to unlock this station.`
- **Password source:** the super admin password is configured and updated only in GGDesk Panel. The kiosk never stores, configures or caches it locally; the input lives in React state while the dialog is open and is cleared after every submit attempt and on close.
- **Validation and errors:** empty submit shows `Enter the super admin password.` inline; over-long or control-character passwords show fixed copy and are rejected again in Rust and in the agent. `describeSuperAdminError` in `src/lib/errors.ts` maps `invalid_credentials` → `Incorrect super admin password.`, `forbidden`, `invalid_request`, `api_unreachable`, `rate_limited`, `maintenance_active` and `lockdown_not_installed` to fixed copy, falling back to the staff-unavailable message for unknown codes. Raw agent text is never shown.
- **Interaction:** identical to `StaffAccessDialog` — `Esc` and backdrop clicks close unless submitting, Tab is trapped inside the card, and a failed attempt refocuses the password field (now empty).
- **Successful unlock:** the dialog closes and calls the same `onStaffUnlocked(result)` path as staff unlock, so `MaintenanceScreen.tsx` replaces the launcher showing **Super admin** as the staff name and a countdown from `duration_s`. The Tauri command `superadmin_unlock` and preview `MockBackend.superadminUnlock` return the same `StaffUnlockResult` shape; the mock accepts any non-empty password with demo authorization id `00000000-0000-4000-8000-000000000002`.

## Staff maintenance access

The launcher home top bar includes a discreet, neutral **Staff** pill (lock glyph + text) next to the station pill, separate from the customer wallet / profile / Logout controls; the subtle Staff pill on the login screen opens the same dialog. It opens `src/components/StaffAccessDialog.tsx`, a dark glass modal over the launcher:

- **Fields:** Email, Password (`type="password"`, `autoComplete="off"`), and optional Reason (`maxLength=200`). Email and password are required; validation is repeated in Rust.
- **Interaction:** `Esc` and backdrop clicks close the dialog unless a request is in flight. Focus starts on Email, Tab cycles inside the dialog, and a failed attempt clears the password and returns focus to it. The password is cleared after every submit attempt and on close; nothing is written to `localStorage`, `sessionStorage`, cookies, URLs or the console.
- **Errors:** `describeStaffError` in `src/lib/errors.ts` maps `invalid_credentials`, `forbidden`, `api_unreachable`, `rate_limited`, `maintenance_active`, `no_active_maintenance` and `lockdown_not_installed` to fixed user-facing copy; `agent_not_ready`, `unauthorized_client`, `unsupported_method` and any other code show “Staff access is unavailable right now. Ask an administrator.” Red is used only for the inline error text and border accent.
- **Successful unlock:** the dialog closes and `MaintenanceScreen.tsx` replaces the launcher. It shows **Maintenance authorized**, the staff name from `staff_unlock`, short instructions (the station is locking and signing out for Windows maintenance; sign in with the Windows maintenance account; the station returns to kiosk mode automatically), and an `MM:SS` countdown derived from local elapsed time and `duration_s` — never from the server's `expires_at` wall clock.
- **`00:00`:** the overlay shows “Ending maintenance…” and calls `staff_lock()` exactly once. Failures there are silent and never retried; the agent's own auto-expiry remains authoritative.
- **Lock kiosk now:** calls `staff_lock()`, shows a “Relocking kiosk” state on success, or a friendly inline error on failure. In browser preview only, it returns to the launcher home after briefly showing relocking (customer state preserved). Inside Tauri the real agent handles Windows relock/sign-out.
- **Reload recovery:** on app load the frontend calls `get_lockdown_status()`. If `maintenance_state` is `authorized`, `active` or `relocking`, the maintenance overlay is shown immediately so a surviving/reloaded webview stays out of customer UI. If the status call fails, the launcher keeps its normal behaviour. A restored session has no staff name in the status payload, so it shows “Staff maintenance session” and approximates the countdown from `maintenance_expires_at`.

### Preview test steps

Run `pnpm build && pnpm preview --host 127.0.0.1 --port 4174` and open `http://127.0.0.1:4174/?preview=home`:

1. Confirm the home screen loads normally and a subtle **Staff** pill sits beside the station pill.
2. Click **Staff** → the dialog opens focused on Email. Submit empty → “Enter your staff email to continue.”
3. Enter email `not-an-email` and password `1234` → after ~350 ms the inline red error reads “Email or password is incorrect.”, the password field is cleared and the email input gets a red error border.
4. `Esc` (not submitting) or a backdrop click closes the dialog; reopening shows empty fields.
5. Enter any email containing `@` (for example `staff@ggdesk.test`) and a password of 4+ characters → the maintenance overlay appears: “Maintenance authorized”, “Alex Morgan”, countdown starting at `15:00` and ticking down.
6. Click **Lock kiosk now** → “Relocking kiosk” shows briefly, then the launcher home returns with Alex still signed in.
7. Optional: click the mid-submit window (~350 ms) with `Esc` or the backdrop to confirm the dialog ignores both while submitting.
8. Open `http://127.0.0.1:4174/` to confirm preview login, Play toast, logout, the subtle Staff pill on Login (opening the Staff dialog) and the muted `Super admin login` link under Sign in (opening the password-only Super admin dialog; any non-empty password shows the maintenance overlay as `Super admin`).
9. Open `http://127.0.0.1:4174/?preview=setup` to exercise the first-run wizard: Step 1 connects with slug `neon-arcade` + pairing code `123456` (the secondary **Use device token instead** toggle still accepts `preview-device-token`) and shows `Connected to Neon Arcade`; Step 2 lists six default templates, **Finish setup** is disabled until a path is saved, saving `C:\Games\Valorant\valorant.exe` marks Valorant `Path added`, and **Finish setup** transitions to Login.

## Security notes

- **Device token handling.** Device credentials belong to the Agent and are never read from or written to storage by the kiosk frontend. During first-run setup the webview holds the staff-entered pairing code or fallback token only in React state for the one-shot `setup_connect_workspace` call; Rust validates it, forwards it once to the agent, and the agent exchanges a pairing code through the unauthenticated `POST /api/v1/device/pair` endpoint before storing the returned raw token via the existing protected provisioning flow. Pairing codes and tokens are never logged, journaled, echoed, or written to `localStorage`/`sessionStorage`/cookies, and the agent rejects mismatched slugs or failed pairing responses without storing anything.
- **Token stays in memory.** It lives in `AppState { access_token: Mutex<Option<String>> }` inside the Rust process. It is never written to disk, never logged, never serialized to the webview and never placed in `localStorage`/`sessionStorage`/cookies. Logout and a `401` on refresh clear it. The frontend receives only `customer`.
- **Password is transient.** Customer, staff and super admin passwords are validated and forwarded once in the login / `staff_unlock` / `superadmin_unlock` request body. They are never logged, stored, cached, echoed back in errors, or persisted anywhere. The webview holds the input value only while the form is on screen and clears it after every attempt and on close. The Rust `staff_unlock` and `superadmin_unlock` commands drop their local password copies before awaiting the agent; only the one-shot IPC payload carries it, and that payload is dropped when the request settles. The agent forwards the super admin password once to `POST /api/v1/device/superadmin-unlock`, never journals, logs or persists it, and records only the denied category and `Super admin` staff name on success.
- **Staff and super admin IPC errors are sanitized.** `sanitize_staff_ipc_error` and `sanitize_superadmin_ipc_error` map every agent/transport error for the staff/super admin commands to a fixed user-safe message while preserving the code for frontend copy mapping (`invalid_credentials` becomes `Incorrect super admin password.` for super admin). Raw agent messages, paths or stack traces are not forwarded. `staff_unlock` / `superadmin_unlock` / `staff_lock` results are shape-checked and trimmed or rejected as `invalid_agent_response`; `get_lockdown_status` rejects unknown enum values.
- **No stored paths cross the boundary.** For launch/list the kiosk sends only validated `game_id` / `installation_id` values and receives only the safe `list_games` subset (executable paths, launch arguments and working directories are never exposed). `setup_set_game_path` is the single write-only exception: the validated path is forwarded once to the agent (and Panel installation API) and never echoed; setup responses carry only `path_added`/`path_source`. Setup inputs are not logged and error copy is fixed per code (`sanitize_setup_ipc_error`). Frontend `artwork_url` handling accepts `https:` URLs and root-relative paths on the API origin; blank, protocol-relative or unsupported schemes, and remote images that fail to load, fall back to deterministic local CSS gradient/monogram covers in the Panel palette.
- **No arbitrary execution.** There are no shell/command plugins and no generic agent passthrough command. Only the fifteen commands above exist; the five setup commands are kiosk-only on the agent side and unknown/malformed params are rejected with `invalid_request`.
- Agent transport failures (connect/IO/frame/config/timeout) map to `{ code: "agent_unreachable", message }` for the customer commands; agent JSON errors pass through as `{ code, message }`. For staff commands those transport errors are re-worded as the staff-unavailable message while keeping their code.

## Preview mode

When `window.__TAURI_INTERNALS__` is absent (plain browser), `src/lib/backend.ts` selects `MockBackend` from `src/lib/mock.ts`, an in-memory transport that mirrors the fifteen-command contract with realistic latencies. It needs no Tauri runtime and no network.

- `/?preview=home` boots to the seeded session: customer **Alex Morgan**, wallet `2h 47m`, café/workspace name **Neon Arcade**, station **GGDesk · Station 04** (`available`), and six installed games: Counter-Strike 2, EA SPORTS FC 25, Apex Legends, Grand Theft Auto V, Rust and Rainbow Six Siege. Each preview game carries a real Steam CDN banner (`https://cdn.cloudflare.steamstatic.com/steam/apps/<id>/library_hero.jpg`); if the network or image host is unreachable the hero and thumbnail fall back to the local CSS gradient/monogram cover. Production `artwork_url` values come from the API, not from this seed list. Setup is skipped in this preview exactly as before.
- `/` (default preview) reports setup already complete (`needs_setup: false`) and starts at **Login**. Any non-empty username/email and non-empty password sign in. The subtle Staff pill on Login opens the staff maintenance dialog, and the muted `Super admin login` link under Sign in opens the password-only super admin dialog (any non-empty password unlocks in preview and shows the maintenance overlay as **Super admin**).
- `/?preview=setup` starts with `needs_setup: true` and no connected workspace. Step 1 accepts any valid slug matching `[A-Za-z0-9][A-Za-z0-9._-]{0,99}` and a token of at least 8 characters (token `invalid-token` or shorter triggers the invalid-credentials error) and returns café **Neon Arcade**. Step 2 lists the default templates Valorant, Counter-Strike 2, GTA V, Fortnite, Apex Legends and Dota 2 with `path_added: false`. Saving a valid absolute path (for example `C:\Games\Valorant\valorant.exe`) marks the card `Path added`; **Finish setup** stays disabled until at least one path is added, then completes and moves to the login screen.
- `?preview=setup|home` are ignored inside Tauri (the app always uses the real agent IPC and starts from `get_setup_state`).
- Setup preview errors mirror the agent codes: `invalid_request`, `workspace_connect_failed`, `workspace_not_connected`, `path_not_found`/`invalid_path` style copy via `describeSetupError`, `setup_incomplete`.
- In preview, **Play** resolves after a short “Launching…” state with a toast: “Preview: launch is handled by the Agent on Windows.”
- **Mock staff behaviour:** `staffUnlock` waits ~350 ms, accepts any trimmed email containing `@` with a password of 4+ characters, and returns staff **Alex Morgan**, a demo authorization id `00000000-0000-4000-8000-000000000001`, `duration_s: 900`, and sets the mock maintenance state to `authorized`. Emails without `@` or passwords under 4 characters throw `invalid_credentials`; unlocking while already unlocked throws `maintenance_active`. `superadminUnlock` waits ~350 ms, accepts any non-empty password (no minimum length), returns `staff_name: "Super admin"`, demo authorization id `00000000-0000-4000-8000-000000000002`, `duration_s: 900` and sets the mock maintenance state to `authorized`; an empty password throws `{ code: "invalid_credentials", message: "Incorrect super admin password." }` and unlocking while already unlocked throws `maintenance_active`. `staffLock` waits ~420 ms, resets maintenance to `idle` and returns `{ state: "relocking" }` (or throws `no_active_maintenance` when idle). `getLockdownStatus` returns `{ lockdown_state: "installed", maintenance_state, maintenance_expires_at, kiosk_user: "GGKiosk" }` from the mock state.
- Loading skeletons, the station-status checking pill, launch spinner, error/toast states, logout and session expiry are implemented in both transports. No preview footnote or debug chrome is rendered on the main screen.

## Verification record and honest gaps

### First-run setup / café branding / simplified login / super admin login verification (2026-12-21, current)

Performed locally on Linux on 2026-12-21 after the setup and super admin work (never committed/pushed):

- Root workspace (Rust): `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (all suites green: 8 + 66 + 13 + 14 + 10 + 22 + 13 = 146 tests) and `cargo check --workspace --target x86_64-pc-windows-gnu` — all passed. `cargo test -p ggclient-updater` — 13 passed (portable rollback test). Windows-only `cargo clippy -p ggclient-platform-windows --target x86_64-pc-windows-gnu -- -D warnings` — clean.
- Kiosk frontend: `pnpm typecheck`, `pnpm lint`, `pnpm build` (strict TypeScript, ESLint clean; build transformed 49 modules) — all passed.
- Tauri shell: `cargo check --manifest-path src-tauri/Cargo.toml` and `cargo test --manifest-path src-tauri/Cargo.toml --lib` (14 Rust unit tests, including `superadmin_unlock` password validation, strict params and error sanitizing) — passed, 14/14 tests. Native runtime/WebKitGTK was not launched.
- Headless Chromium preview (`pnpm preview --host 127.0.0.1 --port 4174`, server and child Vite process stopped afterwards, port 4174 closed) against `dist/`:
  - Original 59 automated checks all still passing, plus 90 new super admin / artwork checks all passing at 1270×715 and 960×600, zero console errors and no page overflow.
  - `/?preview=setup` complete wizard → Login now shows the centered muted `Super admin login` text link (`12px`, rgba white 0.42) under Sign in; opening it shows `SuperAdminDialog` with exact heading/copy, single auto-focused password input (`type=password`, `maxLength=256`), show/hide toggle, Tab focus trap, `Esc`/backdrop close and password clearing on every close. Empty submit shows `Enter the super admin password.` and refocuses the field. Submitting any non-empty password (mock accepts 1 character) closes the dialog and shows the maintenance overlay `Maintenance authorized` / `Authorized for Super admin` with countdown at `15:00`; the password is absent from the DOM afterwards; `localStorage`/`sessionStorage`/cookies are empty.
  - `/?preview=home` seeded artwork verification: six `.game-thumb img.cover__img` thumbnails and the selected-game backdrop all load (`complete: true`, `naturalWidth 1920×620`, no failed requests, zero fallback `.cover` replacements); the earlier empty-thumbnail screenshot was a capture-timing artifact (lazy images not yet painted when the screenshot was taken), not a loading/CSP bug. Logout → Login → `Super admin login` → maintenance overlay works in the seeded home preview too; **Lock kiosk now** → `Relocking kiosk` → overlay exits to Login and a second super admin unlock succeeds (mock state reset to idle). No storage values, zero console errors.
  - Default `/` at 1270×715 and 960×600: sign-in still accepts any non-empty credentials and reaches Home with café name `Neon Arcade`, Staff pill still opens `StaffAccessDialog`, `Super admin login` link is centered under Sign in, both dialogs fit with no overflow.
  - Screenshots at 1270×715 and 960×600 inspected: login with super admin link, settled super admin dialog, maintenance overlay `Super admin`, home with loaded CDN artwork.
- Earlier staff-maintenance verification below is retained as history; where it says there is no Staff pill on Login, that is superseded (Login now has the subtle Staff pill opening the same dialog), the previous 9 Rust unit tests became 12 after setup and 14 after super admin, and the preview check count grew from 59 to 59 + 90.

### Earlier staff-maintenance verification (history)

Performed locally on Linux on 2026-12-21:

- `pnpm install` — resolved 259 packages, added 190, generated `pnpm-lock.yaml` (pnpm 9.15.9, Node 22.12.0).
- `pnpm typecheck`, `pnpm lint`, `pnpm build` — all passed after the staff maintenance work (strict TypeScript, ESLint with no warnings; build transformed 47 modules and emitted `dist/index.html`, local WOFF2, CSS and JS).
- Linux `cargo check --manifest-path apps/ggclient-kiosk/src-tauri/Cargo.toml` (with the musl/sysroot toolchain env: `PKG_CONFIG`, `CC`/`CXX`, target linker, `LIBRARY_PATH`) — **passed**, including the `#[tauri::command]` macros, the updated `tauri.conf.json` window config, the `on_window_event` close-prevention handler and the local staff DTO helpers. `cargo test --lib --manifest-path apps/ggclient-kiosk/src-tauri/Cargo.toml` ran the Rust unit tests for staff validation, reason omission, error sanitizing and response normalization — all passed (9 at the time; now 12 including setup validators/normalization). Native runtime/WebKitGTK was not launched.
- Headless Chromium preview (`pnpm preview --host 127.0.0.1 --port 4174`, server stopped afterwards) against `dist/`:
  - `/?preview=home`: Staff pill renders in the top bar; dialog opens with `aria-modal="true"` and focus on Email; empty submit shows the required-email error; `not-an-email` / `1234` shows “Email or password is incorrect.”, clears the password, sets `aria-invalid` / red border and focuses Password; `Esc` and backdrop close when idle, while both are ignored during the ~350 ms submit window; reopening shows empty fields.
  - Valid `staff@ggdesk.test` / `secret123` → “Maintenance authorized”, “Authorized for Alex Morgan”, countdown `15:00` → `14:58` after 1.6 s, badge `AUTHORIZED`. **Lock kiosk now** → “Relocking kiosk” → returns to the home showcase with Alex still signed in. `localStorage`/`sessionStorage`/cookies are empty and there were no console errors.
  - 1270×715 and 1280×720: no page overflow (`scrollWidth == clientWidth`, `scrollHeight == clientHeight` at 715); Staff pill sits inside the left top-bar cluster; dialog card (~445×458) and maintenance card (~620×520) fit inside the viewport.
  - `/` (preview login): no Staff pill on Login; preview sign-in still reaches Home with the Staff pill, and preview **Play** still shows its toast.
- Earlier baseline checks still relevant: `pnpm preview` on `/` and `/?preview=home` returned HTTP 200; `cargo metadata --no-deps` resolved the manifest and `../../../crates/ggclient-ipc` path dependency; a cross-target `cargo check --target x86_64-pc-windows-gnu` type-checked the Windows IPC branch with a static-check-only `windres` stand-in (not repeated after the staff changes).
- The automatic `00:00` “Ending maintenance…” → single `staff_lock()` path and the reload/`get_lockdown_status()` recovery path were verified by code inspection and pure-helper logic only; they were not exercised by waiting 15 minutes or by reloading inside a live Tauri webview during real maintenance.

Not verified / still open:

- **Real Windows lockdown flow.** The staff unlock/relock and Windows maintenance session lifecycle depend on Engineer Backend's agent and on Windows itself (lockdown policy, `GGKiosk`, sign-out/sign-in, auto-expiry, reboot states). This crate only implements the kiosk UI and agent IPC contract; nothing here proves the real Windows lockdown end to end.
- Real agent IPC end to end over the Windows named pipe and Unix socket, including the new `staff_unlock` / `staff_lock` / `get_lockdown_status` responses and their error codes (`invalid_credentials`, `forbidden`, `api_unreachable`, `rate_limited`, `maintenance_active`, `no_active_maintenance`, `lockdown_not_installed`, `invalid_request`, `agent_not_ready`, `unauthorized_client`, `unsupported_method`). Only the mapped paths are covered in preview (`invalid_credentials`) and by Rust unit tests for sanitizing/normalization.
- Native Tauri runtime window-mode transitions (windowed setup to fullscreen/decorations-off/skipTaskbar/alwaysOnTop kiosk), the kiosk-only close-request guard, WebView2/WebKitGTK rendering, and the NSIS installer execution/service seeding on Windows. Browser verification used headless Chromium against the built `dist/`; a native Tauri window screenshot and installer run are still pending on a real Windows VM.
- Real API login/refresh end to end against the live API, including token expiry over time.
- Windows service interactive-session launching: the agent starts the approved game detached in the station's interactive session, but that flow has not been exercised from this host.
- Real agent first-run setup end to end against the live GGDesk API (`GET /device/me`, `GET /device/workspace`, `PUT /device/games/{id}/installation`) and the Windows executable-existence check were not exercised on this host; they are covered by unit/integration tests with fake APIs/path checkers and cross-compile checks only. The kiosk preview covers the setup UI flow with the in-memory mock.
- Automated component/E2E tests are not included; verification was headless-browser smoke testing, 14 Rust unit tests and the checks above.
