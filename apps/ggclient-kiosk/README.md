# GGDesk Kiosk

Customer-facing kiosk app for GGDesk station PCs: customer sign-in, wallet time, station status and a game launcher, plus a discreet staff access entry for unlocking Windows maintenance on the station. It is a standalone app in `apps/ggclient-kiosk` — it is **not** a member of the GGClient root Cargo workspace and does not modify the API, Panel, Landing or Agent apps.

## Stack

- **Frontend:** React 19, strict TypeScript, Vite 6, Tailwind CSS 4 (`@import "tailwindcss"` for preflight only; the visual system is original CSS in `src/styles/`, using the GGDesk Panel dark palette: neutral ink surfaces and white primary actions, with green success, amber warning and blue info; red is reserved for error and alert states only. The home screen is a full-bleed selected-game hero with a translucent right-side game rail and floating dark pills.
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

- `http://127.0.0.1:4174/` — starts at the login screen.
- `http://127.0.0.1:4174/?preview=home` — seeded signed-in main screen.

Native development requires the Tauri 2 CLI and platform prerequisites (on Windows: WebView2 + MSVC build tools; on Linux: `pkg-config`, GTK 3, WebKitGTK 4.1 and related dev packages). The Tauri config uses `beforeDevCommand: pnpm dev`, `devUrl: http://127.0.0.1:1420`, `beforeBuildCommand: pnpm build` and `frontendDist: ../dist`. The Tauri CLI is not added as a project dependency; install it separately and point it at `src-tauri/` (for example `cargo install tauri-cli --version "^2"` and run `cargo tauri dev` / `cargo tauri build` from `src-tauri/`).

## Tauri command contract

The webview never gets a generic IPC passthrough. Only these nine commands are registered in `src-tauri/src/lib.rs`; every failure is a typed `{ code, message }` error. Tauri commands use `rename_all = "snake_case"`, so argument keys match the JavaScript contract (`game_id`, `installation_id`). The three staff commands define their own local serde request/result structs in the kiosk crate and send them over the same agent pipe (`client_kind: "kiosk"`, via the existing `UnixIpcClient` / `WindowsPipeClient` transport).

| Command | JS arguments | Behaviour and result |
| --- | --- | --- |
| `login_customer` | `{ identifier, password }` | `POST {API_BASE}/auth/customer/login` with JSON `{ tenant_slug, identifier, password }`. On success stores `access_token` in managed in-memory state only and returns `{ customer }`. API errors (`{ error: { code, message } }`) are returned as typed errors. |
| `logout_customer` | none | Clears the in-memory token and resolves `{}`. |
| `refresh_customer` | none | `GET {API_BASE}/auth/customer/me` with `Authorization: Bearer <token>`. Returns `{ customer }`; a `401` clears the token and returns a typed error (`unauthorized` from the API envelope or fallback `session_expired`). |
| `get_agent_status` | none | Sends agent IPC method `get_status` with literal `{}` params. Maps the agent status (`pc_name`, `pc_status`) to `{ station_name, status }`, where status is normalized to `available`, `occupied`, `offline`, `maintenance` (or `unknown` when the agent reports none/unrecognised). |
| `list_games` | none | Sends agent IPC method `list_games` with literal `{}` params. Returns `{ games: [{ game_id, installation_id, name, artwork_url, description, enabled, health }] }`; `health` is one of `unknown`, `valid`, `missing`, `invalid_path`. |
| `launch_game` | `{ game_id, installation_id }` | Validates both IDs in Rust (non-empty, length-bounded, no `/`, `\`, `..` or control characters) and sends agent IPC method `launch_game` with only those two IDs. The agent revalidates the cached assignment and the game files on disk, then launches the approved game detached, returning `{ launched: true, game_id }`. Failures come back as typed `{ code, message }` errors: `game_not_found`, `installation_not_found`, `game_disabled`, `game_not_installed`, `launch_failed`, `agent_not_ready`, `agent_unreachable` or `invalid_request`. Older agents may still answer `unsupported_method`, which the UI shows as “Launching isn't available on this station yet.” |
| `staff_unlock` | `{ email, password, reason? }` | Validates in Rust: trimmed email non-empty and ≤ 255 characters, password non-empty and ≤ 256 bytes without trimming, optional reason trimmed to ≤ 200 characters. Sends agent IPC method `staff_unlock` with strict params `{ email, password, reason? }` (reason omitted when empty) using the default 10 s request timeout. Returns `{ authorization_id, staff_name, expires_at, duration_s, state }` (`state: "maintenance_pending"`). The password is never logged, stored or returned; the local copy is dropped after building the one-shot IPC payload. Agent errors are re-worded in Rust with fixed user-safe strings while preserving the code. |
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

### Window hardening

The single Tauri window in `src-tauri/tauri.conf.json` is configured as a kiosk frame:

- `title: "GGDesk Kiosk"`, `width: 1280`, `height: 715`, `center: true`
- `fullscreen: true`, `decorations: false`, `resizable: false`, `skipTaskbar: true`, `alwaysOnTop: true`
- No platform-specific (Windows-only) options are set, so the config stays valid on Linux.

In addition, `src-tauri/src/lib.rs` registers a Tauri 2 `on_window_event` handler on the `main` window that calls `api.prevent_close()` for `WindowEvent::CloseRequested`, so the window close control / Alt+F4 cannot dismiss the kiosk. Staff leave the kiosk through maintenance relock rather than closing the window. The CSP is unchanged: staff commands go through Tauri's own command channel and add no external connections.

## Staff maintenance access

The launcher home top bar includes a discreet, neutral **Staff** pill (lock glyph + text) next to the station pill, separate from the customer wallet / profile / Logout controls. It opens `src/components/StaffAccessDialog.tsx`, a dark glass modal over the launcher:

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
8. Open `http://127.0.0.1:4174/` to confirm preview login, Play toast, logout and the absence of the Staff pill on Login still work.

## Security notes

- **No device token.** The kiosk only handles the customer's bearer session token returned by the customer login endpoint. Device credentials belong to the Agent and are never read or forwarded by the kiosk.
- **Token stays in memory.** It lives in `AppState { access_token: Mutex<Option<String>> }` inside the Rust process. It is never written to disk, never logged, never serialized to the webview and never placed in `localStorage`/`sessionStorage`/cookies. Logout and a `401` on refresh clear it. The frontend receives only `customer`.
- **Password is transient.** Customer and staff passwords are validated and forwarded once in the login / `staff_unlock` request body. They are never logged, stored, cached, echoed back in errors, or persisted anywhere. The webview holds the input value only while the form is on screen and clears it after every attempt and on close. The Rust `staff_unlock` command drops its local password copy before awaiting the agent; only the one-shot IPC payload carries it, and that payload is dropped when the request settles.
- **Staff IPC errors are sanitized.** `sanitize_staff_ipc_error` maps every agent/transport error for the staff commands to a fixed user-safe message while preserving the code for frontend copy mapping. Raw agent messages, paths or stack traces are not forwarded. `staff_unlock` / `staff_lock` results are shape-checked and trimmed or rejected as `invalid_agent_response`; `get_lockdown_status` rejects unknown enum values.
- **No paths cross the boundary.** The kiosk sends only validated `game_id` / `installation_id` values to the agent and receives only the safe `ListGamesResult` subset (executable paths, launch arguments and working directories are never exposed). Frontend `artwork_url` handling accepts `https:` URLs and root-relative paths on the API origin; blank, protocol-relative or unsupported schemes, and remote images that fail to load, fall back to deterministic local CSS gradient/monogram covers in the Panel palette.
- **No arbitrary execution.** There are no shell/command plugins and no generic agent passthrough command. Only the nine commands above exist.
- Agent transport failures (connect/IO/frame/config/timeout) map to `{ code: "agent_unreachable", message }` for the customer commands; agent JSON errors pass through as `{ code, message }`. For staff commands those transport errors are re-worded as the staff-unavailable message while keeping their code.

## Preview mode

When `window.__TAURI_INTERNALS__` is absent (plain browser), `src/lib/backend.ts` selects `MockBackend` from `src/lib/mock.ts`, an in-memory transport that mirrors the nine-command contract with realistic latencies. It needs no Tauri runtime and no network.

- The browser starts at **Login**. Any non-empty username/email and non-empty password sign in.
- A subtle hint and an **Open sample station** link appear on Login only outside Tauri. Inside Tauri `?preview=home` is ignored and the app always starts at Login.
- `/?preview=home` boots to the seeded session: customer **Alex Morgan**, wallet `2h 47m`, station **GGDesk · Station 04** (`available`), and six installed games: Counter-Strike 2, EA SPORTS FC 25, Apex Legends, Grand Theft Auto V, Rust and Rainbow Six Siege. Each preview game carries a real Steam CDN banner (`https://cdn.cloudflare.steamstatic.com/steam/apps/<id>/library_hero.jpg`); if the network or image host is unreachable the hero and thumbnail fall back to the local CSS gradient/monogram cover. Production `artwork_url` values come from the API, not from this seed list.
- In preview, **Play** resolves after a short “Launching…” state with a toast: “Preview: launch is handled by the Agent on Windows.”
- **Mock staff behaviour:** `staffUnlock` waits ~350 ms, accepts any trimmed email containing `@` with a password of 4+ characters, and returns staff **Alex Morgan**, a demo authorization id `00000000-0000-4000-8000-000000000001`, `duration_s: 900`, and sets the mock maintenance state to `authorized`. Emails without `@` or passwords under 4 characters throw `invalid_credentials`; unlocking while already unlocked throws `maintenance_active`. `staffLock` waits ~420 ms, resets maintenance to `idle` and returns `{ state: "relocking" }` (or throws `no_active_maintenance` when idle). `getLockdownStatus` returns `{ lockdown_state: "installed", maintenance_state, maintenance_expires_at, kiosk_user: "GGKiosk" }` from the mock state.
- Loading skeletons, the station-status checking pill, launch spinner, error/toast states, logout and session expiry are implemented in both transports. No preview footnote or debug chrome is rendered on the main screen.

## Verification record and honest gaps

Earlier baseline verification (before staff maintenance) is kept below; the staff-maintenance verification on 2026-12-21 supersedes the command/build lines:

Performed locally on Linux on 2026-12-21:

- `pnpm install` — resolved 259 packages, added 190, generated `pnpm-lock.yaml` (pnpm 9.15.9, Node 22.12.0).
- `pnpm typecheck`, `pnpm lint`, `pnpm build` — all passed after the staff maintenance work (strict TypeScript, ESLint with no warnings; build transformed 47 modules and emitted `dist/index.html`, local WOFF2, CSS and JS).
- Linux `cargo check --manifest-path apps/ggclient-kiosk/src-tauri/Cargo.toml` (with the musl/sysroot toolchain env: `PKG_CONFIG`, `CC`/`CXX`, target linker, `LIBRARY_PATH`) — **passed**, including the `#[tauri::command]` macros, the updated `tauri.conf.json` window config, the `on_window_event` close-prevention handler and the local staff DTO helpers. `cargo test --lib --manifest-path apps/ggclient-kiosk/src-tauri/Cargo.toml` ran the 9 Rust unit tests for staff validation, reason omission, error sanitizing and response normalization — all 9 passed. Native runtime/WebKitGTK was not launched.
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
- Native Tauri runtime, fullscreen/decorations/skipTaskbar/alwaysOnTop behaviour, the close-request guard, WebView2/WebKitGTK rendering and installer packaging (NSIS/MSI, `.ico` resource embedding) on Windows and Linux. Browser verification used headless Chromium against the built `dist/`; a native Tauri window screenshot is still pending.
- Real API login/refresh end to end against the live API, including token expiry over time.
- Windows service interactive-session launching: the agent starts the approved game detached in the station's interactive session, but that flow has not been exercised from this host.
- Automated component/E2E tests are not included; verification was headless-browser smoke testing, 9 Rust unit tests and the checks above.
