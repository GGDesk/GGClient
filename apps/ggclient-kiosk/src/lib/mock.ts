import type { Customer, Game, PcStatus } from "./types";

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

const SEEDED_STATION = {
  station_name: "GGDesk · Station 04",
  status: "available" as PcStatus,
};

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

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function clone<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

export interface MockBackendOptions {
  /** When true, starts on an already signed-in seeded session (`?preview=home`). */
  autoSession?: boolean;
}

export class MockBackend {
  readonly mode = "preview" as const;
  private signedIn: boolean;
  private customer: Customer;

  constructor(options: MockBackendOptions = {}) {
    this.signedIn = options.autoSession === true;
    this.customer = clone(SEEDED_CUSTOMER);
    // Keep the seeded wallet in sync if a previous preview changed it.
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

  async get_agent_status(): Promise<{ station_name: string; status: PcStatus }> {
    await wait(420);
    return { ...SEEDED_STATION };
  }

  async list_games(): Promise<{ games: Game[] }> {
    await wait(620);
    return { games: clone(SEEDED_GAMES) };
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
}
