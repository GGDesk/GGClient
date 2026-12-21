# GGDesk Kiosk

Customer-facing kiosk app for GGDesk station PCs: customer sign-in, wallet time, station status and a game launcher. It is a standalone app in `apps/ggclient-kiosk` — it is **not** a member of the GGClient root Cargo workspace and does not modify the API, Panel, Landing or Agent apps.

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

The webview never gets a generic IPC passthrough. Only these six commands are registered in `src-tauri/src/lib.rs`; every failure is a typed `{ code, message }` error. Tauri commands use `rename_all = "snake_case"`, so argument keys match the JavaScript contract (`game_id`, `installation_id`).

| Command | JS arguments | Behaviour and result |
| --- | --- | --- |
| `login_customer` | `{ identifier, password }` | `POST {API_BASE}/auth/customer/login` with JSON `{ tenant_slug, identifier, password }`. On success stores `access_token` in managed in-memory state only and returns `{ customer }`. API errors (`{ error: { code, message } }`) are returned as typed errors. |
| `logout_customer` | none | Clears the in-memory token and resolves `{}`. |
| `refresh_customer` | none | `GET {API_BASE}/auth/customer/me` with `Authorization: Bearer <token>`. Returns `{ customer }`; a `401` clears the token and returns a typed error (`unauthorized` from the API envelope or fallback `session_expired`). |
| `get_agent_status` | none | Sends agent IPC method `get_status` with literal `{}` params. Maps the agent status (`pc_name`, `pc_status`) to `{ station_name, status }`, where status is normalized to `available`, `occupied`, `offline`, `maintenance` (or `unknown` when the agent reports none/unrecognised). |
| `list_games` | none | Sends agent IPC method `list_games` with literal `{}` params. Returns `{ games: [{ game_id, installation_id, name, artwork_url, description, enabled, health }] }`; `health` is one of `unknown`, `valid`, `missing`, `invalid_path`. |
| `launch_game` | `{ game_id, installation_id }` | Validates both IDs in Rust (non-empty, length-bounded, no `/`, `\`, `..` or control characters) and sends agent IPC method `launch_game` with only those two IDs. The agent revalidates the cached assignment and the game files on disk, then launches the approved game detached, returning `{ launched: true, game_id }`. Failures come back as typed `{ code, message }` errors: `game_not_found`, `installation_not_found`, `game_disabled`, `game_not_installed`, `launch_failed`, `agent_not_ready`, `agent_unreachable` or `invalid_request`. Older agents may still answer `unsupported_method`, which the UI shows as “Launching isn't available on this station yet.” |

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

## Security notes

- **No device token.** The kiosk only handles the customer's bearer session token returned by the customer login endpoint. Device credentials belong to the Agent and are never read or forwarded by the kiosk.
- **Token stays in memory.** It lives in `AppState { access_token: Mutex<Option<String>> }` inside the Rust process. It is never written to disk, never logged, never serialized to the webview and never placed in `localStorage`/`sessionStorage`/cookies. Logout and a `401` on refresh clear it. The frontend receives only `customer`.
- **Password is transient.** The password is validated and forwarded once in the login request body. It is never logged, stored, cached, echoed back in errors, or persisted anywhere. The webview holds the input value only while the form is on screen and clears it after a failed attempt.
- **No paths cross the boundary.** The kiosk sends only validated `game_id` / `installation_id` values to the agent and receives only the safe `ListGamesResult` subset (executable paths, launch arguments and working directories are never exposed). Frontend `artwork_url` handling accepts `https:` URLs and root-relative paths on the API origin; blank, protocol-relative or unsupported schemes, and remote images that fail to load, fall back to deterministic local CSS gradient/monogram covers in the Panel palette.
- **No arbitrary execution.** There are no shell/command plugins and no generic agent passthrough command. Only the six commands above exist.
- Agent transport failures (connect/IO/frame/config/timeout) map to `{ code: "agent_unreachable", message }`; agent JSON errors pass through as `{ code, message }`.

## Preview mode

When `window.__TAURI_INTERNALS__` is absent (plain browser), `src/lib/backend.ts` selects `MockBackend` from `src/lib/mock.ts`, an in-memory transport that mirrors the six-command contract with realistic latencies. It needs no Tauri runtime and no network.

- The browser starts at **Login**. Any non-empty username/email and non-empty password sign in.
- A subtle hint and an **Open sample station** link appear on Login only outside Tauri. Inside Tauri `?preview=home` is ignored and the app always starts at Login.
- `/?preview=home` boots to the seeded session: customer **Alex Morgan**, wallet `2h 47m`, station **GGDesk · Station 04** (`available`), and six installed games: Counter-Strike 2, EA SPORTS FC 25, Apex Legends, Grand Theft Auto V, Rust and Rainbow Six Siege. Each preview game carries a real Steam CDN banner (`https://cdn.cloudflare.steamstatic.com/steam/apps/<id>/library_hero.jpg`); if the network or image host is unreachable the hero and thumbnail fall back to the local CSS gradient/monogram cover. Production `artwork_url` values come from the API, not from this seed list.
- In preview, **Play** resolves after a short “Launching…” state with a toast: “Preview: launch is handled by the Agent on Windows.”
- Loading skeletons, the station-status checking pill, launch spinner, error/toast states, logout and session expiry are implemented in both transports. No preview footnote or debug chrome is rendered on the main screen.

## Verification record and honest gaps

Performed locally on Linux on 2026-12-21:

- `pnpm install` — resolved 259 packages, added 190, generated `pnpm-lock.yaml` (pnpm 9.15.9, Node 22.12.0).
- `pnpm typecheck`, `pnpm lint`, `pnpm build` — all passed with no TypeScript or ESLint errors; build transformed 45 modules and emitted `dist/index.html`, local WOFF2, CSS and JS.
- `pnpm preview --host 127.0.0.1 --port 4174` — `/` and `/?preview=home` both returned HTTP 200.
- Headless Chromium smoke — login validation, show/hide password, sign-in loading state, skeleton → seeded home, preview Play toast, toast dismissal, logout back to Login, and `?preview=home` boot screen → home. At 1280×715 the home showcase fills the viewport with no vertical scroll and the rail stays inside the stage; the login card bottom sits at 623. Earlier grid-layout checks at 1440×900 also had no overflow. Local “Inter Tight” loaded.
- `cargo metadata --no-deps` — manifest resolved, including the path dependency `../../../crates/ggclient-ipc`.
- Native Linux `cargo check` — **failed** before compiling this crate because the host has no `pkg-config`/glib development libraries (`glib-sys` build script: “The pkg-config command could not be found”). No Linux/WebKit runtime was tested.
- Cross-target static check `cargo check --target x86_64-pc-windows-gnu` — **passed** (Tauri 2.13.1, ggclient-ipc 0.2.0) only after pointing `RC` at a static-check-only `windres` stand-in, because the real `x86_64-w64-mingw32-windres` resource compiler is not installed here. This type-checks the Rust shell, `#[tauri::command]` macros, config, capabilities and the Windows IPC branch, but it does not compile Windows resources, link a binary or prove runtime behaviour.

Not verified / still open:

- Native Tauri build, runtime, linking and installer packaging (NSIS/MSI, real `.ico` resource embedding) on Windows and Linux.
- Real API login/refresh end to end against the live API, including token expiry over time.
- Real agent IPC end to end over the Windows named pipe and Unix socket, including `list_games` health values and `launch_game` success and typed-error responses. Only transport compilation and the mapped-contract paths are covered statically; the launch feedback copy is covered in preview only for `preview_mode` and by code inspection for the other error codes.
- Windows service interactive-session launching: the agent starts the approved game detached in the station's interactive session, but that flow has not been exercised from this host.
- Visual rendering in WebView2/WebKitGTK. Browser verification used headless Chromium, with the real Steam CDN banners loading under the preview CSP; a native Tauri window screenshot is still pending.
- Automated unit/component/E2E tests are not included; verification was manual smoke testing plus the checks above.
