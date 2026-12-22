import type {
  AgentStatus,
  Customer,
  Game,
  LockdownStatus,
  MaintenanceState,
  PcStatus,
  SetupConnectArgs,
  SetupConnectResult,
  SetupGame,
  SetupGamesResult,
  SetupState,
  SetupWorkspaceInfo,
  StaffLockResult,
  StaffUnlockArgs,
  StaffUnlockResult,
} from "./types";

/**
 * Preview-only in-memory transport. It mirrors the Tauri command contract so
 * the UI can run in a plain browser with no Tauri runtime and no network.
 */

const SEEDED_CUSTOMER: Customer = {
  id: "preview-customer-0001",
  full_name: "Alex Morgan",
  username: "alex.morgan",
  email: "alex@example.com",
  wallet: {
    available_seconds: 10020, // 2h 47m
    reserved_seconds: 0,
    total_seconds: 10020,
    currency: "time",
  },
};

const SEEDED_CAFE_NAME = "Neon Arcade";
const SEEDED_STATION_NAME = "GGDesk · Station 04";

const SEEDED_GAMES: Game[] = [
  {
    game_id: "counter-strike-2",
    installation_id: "inst-cs2-0001",
    name: "Counter-Strike 2",
    artwork_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/730/library_hero.jpg",
    description: "Tactical 5v5 shooter. Plant, defuse, and win the round with your squad.",
    enabled: true,
    health: "valid",
  },
  {
    game_id: "ea-sports-fc-25",
    installation_id: "inst-fc25-0004",
    name: "EA SPORTS FC 25",
    artwork_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/2669320/library_hero.jpg",
    description: "Step onto the pitch with the world's clubs in quick matches, tournaments, and career mode.",
    enabled: true,
    health: "valid",
  },
  {
    game_id: "apex-legends",
    installation_id: "inst-apex-0006",
    name: "Apex Legends",
    artwork_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/1172470/library_hero.jpg",
    description: "Squad-based hero battle royale. Choose a Legend, drop in, and outlast the lobby.",
    enabled: true,
    health: "valid",
  },
  {
    game_id: "grand-theft-auto-v",
    installation_id: "inst-gtav-0007",
    name: "Grand Theft Auto V",
    artwork_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/271590/library_hero.jpg",
    description: "Open-world crime saga. Switch between Michael, Franklin and Trevor across Los Santos.",
    enabled: true,
    health: "valid",
  },
  {
    game_id: "rust",
    installation_id: "inst-rust-0008",
    name: "Rust",
    artwork_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/252490/library_hero.jpg",
    description: "Hardcore multiplayer survival. Gather, build and defend your base before the wipe.",
    enabled: true,
    health: "valid",
  },
  {
    game_id: "rainbow-six-siege",
    installation_id: "inst-r6s-0009",
    name: "Rainbow Six Siege",
    artwork_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/359550/library_hero.jpg",
    description: "Destructible 5v5 tactical shooter. Breach walls, gather intel and defend the objective.",
    enabled: true,
    health: "valid",
  },
];

/** Default templates shown by the setup preview when the panel list is empty. */
const SETUP_TEMPLATES: SetupGame[] = [
  {
    game_id: "default-valorant",
    installation_id: "inst-default-valorant",
    name: "Valorant",
    artwork_url: "https://media.valorant-api.com/maps/7eaecc1b-4337-bbf6-6ab9-04b8f06b3319/splash.png",
    description: "Tactical 5v5 character-based shooter. Attack or defend with precise gunplay and abilities.",
    enabled: true,
    path_added: false,
    path_source: null,
  },
  {
    game_id: "default-cs2",
    installation_id: "inst-default-cs2",
    name: "Counter-Strike 2",
    artwork_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/730/library_hero.jpg",
    description: "Tactical 5v5 shooter. Plant, defuse, and win the round with your squad.",
    enabled: true,
    path_added: false,
    path_source: null,
  },
  {
    game_id: "default-gtav",
    installation_id: "inst-default-gtav",
    name: "GTA V",
    artwork_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/271590/library_hero.jpg",
    description: "Open-world crime saga. Switch between Michael, Franklin and Trevor across Los Santos.",
    enabled: true,
    path_added: false,
    path_source: null,
  },
  {
    game_id: "default-fortnite",
    installation_id: "inst-default-fortnite",
    name: "Fortnite",
    artwork_url: null,
    description: "Drop in, build, and battle to be the last one standing in this battle royale.",
    enabled: true,
    path_added: false,
    path_source: null,
  },
  {
    game_id: "default-apex-legends",
    installation_id: "inst-default-apex-legends",
    name: "Apex Legends",
    artwork_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/1172470/library_hero.jpg",
    description: "Squad-based hero battle royale. Choose a Legend, drop in, and outlast the lobby.",
    enabled: true,
    path_added: false,
    path_source: null,
  },
  {
    game_id: "default-dota-2",
    installation_id: "inst-default-dota-2",
    name: "Dota 2",
    artwork_url: "https://cdn.cloudflare.steamstatic.com/steam/apps/570/library_hero.jpg",
    description: "Two teams of five battle to destroy the enemy Ancient in this multiplayer strategy game.",
    enabled: true,
    path_added: false,
    path_source: null,
  },
];

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

const SETUP_SLUG_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/;

/** Portable preview-only absolute-path validation (mirrors the agent IPC). */
function isValidSetupPath(raw: string, requireFile: boolean): boolean {
  const value = raw.trim();
  if (!value || value.length > 512 || [...value].some((char) => char.charCodeAt(0) < 32 || char.charCodeAt(0) === 127)) {
    return false;
  }
  const driveAbsolute = /^[A-Za-z]:[\\/]/.test(value);
  const uncAbsolute = value.startsWith("\\\\") && value.length > 2;
  const posixAbsolute = value.startsWith("/");
  if (!driveAbsolute && !uncAbsolute && !posixAbsolute) return false;
  const parts = value.split(/[\\/]/).filter((part) => part.length > 0);
  const prefixOnly = parts.length === 0 || (driveAbsolute && parts.length <= 1) || (uncAbsolute && parts.length <= 1);
  if (prefixOnly) return false;
  if (parts.some((part) => part === "." || part === "..")) return false;
  if (requireFile && (value.endsWith("/") || value.endsWith("\\"))) return false;
  return true;
}

export interface MockBackendOptions {
  /** When true, starts on an already signed-in seeded session (`?preview=home`). */
  autoSession?: boolean;
  /** When true, starts with setup required (`?preview=setup`). */
  needsSetup?: boolean;
}

const PREVIEW_MAINTENANCE_DURATION_S = 900;
const PREVIEW_MAINTENANCE_AUTH_ID = "00000000-0000-4000-8000-000000000001";
const PREVIEW_SUPERADMIN_MAINTENANCE_AUTH_ID = "00000000-0000-4000-8000-000000000002";

export class MockBackend {
  readonly mode = "preview" as const;
  private signedIn: boolean;
  private customer: Customer;
  private maintenanceState: MaintenanceState = "idle";
  private maintenanceExpiresAt: string | null = null;
  private setupNeedsSetup: boolean;
  private setupCompleted: boolean;
  private setupWorkspace: SetupWorkspaceInfo | null = null;
  private setupPaths: Map<string, string> = new Map();

  constructor(options: MockBackendOptions = {}) {
    this.signedIn = options.autoSession === true;
    this.customer = clone(SEEDED_CUSTOMER);
    this.setupNeedsSetup = options.needsSetup === true;
    this.setupCompleted = !this.setupNeedsSetup;
    this.setupWorkspace = this.setupNeedsSetup ? null : { slug: "neon-arcade", name: SEEDED_CAFE_NAME };
  }

  async login_customer(args: { identifier: string; password: string }): Promise<{ customer: Customer }> {
    await wait(650);
    const identifier = args.identifier.trim();
    if (!identifier || !args.password) {
      throw { code: "invalid_request", message: "Enter your username or email and password." };
    }
    this.signedIn = true;
    this.customer = clone(SEEDED_CUSTOMER);
    return { customer: clone(this.customer) };
  }

  async logout_customer(): Promise<Record<string, never>> {
    await wait(220);
    this.signedIn = false;
    return {};
  }

  async refresh_customer(): Promise<{ customer: Customer }> {
    await wait(240);
    if (!this.signedIn) {
      throw { code: "session_expired", message: "Your session has expired. Sign in again." };
    }
    return { customer: clone(this.customer) };
  }

  async get_agent_status(): Promise<AgentStatus> {
    await wait(420);
    return {
      station_name: SEEDED_STATION_NAME,
      status: "available" as PcStatus,
      workspace_name: this.setupWorkspace?.name ?? SEEDED_CAFE_NAME,
      needs_setup: this.setupNeedsSetup,
      setup_completed: this.setupCompleted,
    };
  }

  async list_games(): Promise<{ games: Game[] }> {
    await wait(620);
    return { games: clone(SEEDED_GAMES) };
  }

  private setupGames(): SetupGame[] {
    return SETUP_TEMPLATES.map((template) => {
      const configured = this.setupPaths.has(template.game_id);
      return {
        ...clone(template),
        path_added: configured,
        path_source: configured ? "local" : null,
      };
    });
  }

  async get_setup_state(): Promise<SetupState> {
    await wait(260);
    const connected = this.setupWorkspace !== null;
    return {
      needs_setup: this.setupNeedsSetup,
      workspace: connected ? clone(this.setupWorkspace) : null,
      games: connected ? this.setupGames() : [],
    };
  }

  async get_setup_games(): Promise<SetupGamesResult> {
    await wait(420);
    if (!this.setupWorkspace) {
      throw { code: "workspace_not_connected", message: "Connect your workspace before continuing setup." };
    }
    return { games: this.setupGames() };
  }

  async setup_connect_workspace(args: SetupConnectArgs): Promise<SetupConnectResult> {
    await wait(620);
    const slug = args.workspace_slug.trim();
    const hasToken = typeof args.device_token === "string";
    const hasCode = typeof args.pairing_code === "string";
    if (hasToken === hasCode || !SETUP_SLUG_PATTERN.test(slug)) {
      throw { code: "invalid_request", message: "Check the workspace slug and connection details." };
    }
    if (hasCode) {
      const code = args.pairing_code ?? "";
      if (!/^[0-9]{6}$/.test(code)) {
        throw { code: "invalid_request", message: "Enter the 6-digit pairing code." };
      }
      if (code === "000000") {
        throw { code: "workspace_connect_failed", message: "Workspace or pairing code is invalid." };
      }
    } else {
      const token = (args.device_token ?? "").trim();
      if (!token || token.length > 4096) {
        throw { code: "invalid_request", message: "Check the workspace slug and device token." };
      }
      if (token.length < 8 || token.toLowerCase() === "invalid-token") {
        throw { code: "workspace_connect_failed", message: "Workspace or device token is invalid." };
      }
    }
    const normalizedSlug = slug.toLowerCase();
    this.setupWorkspace = { slug: normalizedSlug, name: SEEDED_CAFE_NAME };
    this.setupNeedsSetup = true;
    return {
      connected: true,
      workspace: { name: SEEDED_CAFE_NAME, slug: normalizedSlug },
      station_name: SEEDED_STATION_NAME,
    };
  }

  async setup_set_game_path(args: { game_id: string; exe_path: string }): Promise<{
    game_id: string;
    saved: boolean;
    path_source: string;
  }> {
    await wait(460);
    if (!this.setupWorkspace) {
      throw { code: "workspace_not_connected", message: "Connect your workspace before continuing setup." };
    }
    const template = SETUP_TEMPLATES.find((game) => game.game_id === args.game_id);
    if (!template) {
      throw { code: "game_not_found", message: "That game isn't available on this station." };
    }
    const exePath = args.exe_path.trim();
    if (!isValidSetupPath(exePath, true)) {
      throw { code: "invalid_request", message: "Enter a full path to the game executable." };
    }
    this.setupPaths.set(template.game_id, exePath);
    return { game_id: template.game_id, saved: true, path_source: "local" };
  }

  async setup_complete(args?: { game_ids?: string[] | null }): Promise<{ completed: boolean }> {
    await wait(440);
    if (!this.setupWorkspace) {
      throw { code: "workspace_not_connected", message: "Connect your workspace before continuing setup." };
    }
    const configured = new Set(this.setupPaths.keys());
    if (configured.size === 0) {
      throw { code: "setup_incomplete", message: "Add a game path before finishing setup." };
    }
    const selected = args?.game_ids?.filter((id) => id.trim().length > 0) ?? [];
    if (selected.length > 0 && selected.some((id) => !configured.has(id))) {
      throw { code: "setup_incomplete", message: "Add a game path before finishing setup." };
    }
    this.setupNeedsSetup = false;
    this.setupCompleted = true;
    return { completed: true };
  }

  async launch_game(args: { game_id: string; installation_id: string }): Promise<Record<string, unknown>> {
    await wait(520);
    if (!args.game_id.trim() || !args.installation_id.trim()) {
      throw { code: "invalid_request", message: "A game and installation are required." };
    }
    throw {
      code: "preview_mode",
      message: "Preview: launch is handled by the Agent on Windows.",
    };
  }

  async staffUnlock(args: StaffUnlockArgs): Promise<StaffUnlockResult> {
    await wait(350);
    const email = args.email.trim();
    // Easy to demo: any email containing "@" with a password of 4+ characters
    // unlocks; anything else exercises the inline invalid-credentials state.
    if (!email || !email.includes("@") || args.password.length < 4) {
      throw { code: "invalid_credentials", message: "Email or password is incorrect." };
    }
    if (this.maintenanceState !== "idle") {
      throw { code: "maintenance_active", message: "Maintenance access is already active." };
    }
    const expiresAt = new Date(Date.now() + PREVIEW_MAINTENANCE_DURATION_S * 1000).toISOString();
    this.maintenanceState = "authorized";
    this.maintenanceExpiresAt = expiresAt;
    return {
      authorization_id: PREVIEW_MAINTENANCE_AUTH_ID,
      staff_name: "Alex Morgan",
      expires_at: expiresAt,
      duration_s: PREVIEW_MAINTENANCE_DURATION_S,
      state: "maintenance_pending",
    };
  }

  async superadminUnlock(args: { password: string }): Promise<StaffUnlockResult> {
    await wait(350);
    // Demo-friendly: any non-empty password unlocks (the real API verifies it
    // against the password configured in GGDesk Panel).
    if (!args.password) {
      throw { code: "invalid_credentials", message: "Incorrect super admin password." };
    }
    if (this.maintenanceState !== "idle") {
      throw { code: "maintenance_active", message: "Maintenance access is already active." };
    }
    const expiresAt = new Date(Date.now() + PREVIEW_MAINTENANCE_DURATION_S * 1000).toISOString();
    this.maintenanceState = "authorized";
    this.maintenanceExpiresAt = expiresAt;
    return {
      authorization_id: PREVIEW_SUPERADMIN_MAINTENANCE_AUTH_ID,
      staff_name: "Super admin",
      expires_at: expiresAt,
      duration_s: PREVIEW_MAINTENANCE_DURATION_S,
      state: "maintenance_pending",
    };
  }

  async staffLock(): Promise<StaffLockResult> {
    await wait(420);
    if (this.maintenanceState === "idle") {
      throw { code: "no_active_maintenance", message: "No maintenance session is active." };
    }
    this.maintenanceState = "idle";
    this.maintenanceExpiresAt = null;
    return { state: "relocking" };
  }

  async getLockdownStatus(): Promise<LockdownStatus> {
    await wait(140);
    return {
      lockdown_state: "installed",
      maintenance_state: this.maintenanceState,
      maintenance_expires_at: this.maintenanceExpiresAt,
      kiosk_user: "GGKiosk",
    };
  }
}
