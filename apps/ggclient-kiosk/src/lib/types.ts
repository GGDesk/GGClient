/** Shared contract types mirroring the Tauri command surface. */

export type PcStatus = "available" | "occupied" | "offline" | "maintenance" | "unknown";

export type GameHealth = "unknown" | "valid" | "missing" | "invalid_path";

export interface Wallet {
  available_seconds: number;
  reserved_seconds: number;
  total_seconds: number;
  currency: string;
}

export interface Customer {
  id: string;
  full_name: string;
  username: string;
  email: string;
  wallet: Wallet;
}

export interface AgentStatus {
  station_name: string;
  status: PcStatus;
}

export interface Game {
  game_id: string;
  installation_id: string;
  name: string;
  artwork_url: string | null;
  description: string;
  enabled: boolean;
  health: GameHealth;
}

export interface CommandError {
  code: string;
  message: string;
}

export interface LoginArgs {
  identifier: string;
  password: string;
}

export interface LaunchArgs {
  game_id: string;
  installation_id: string;
}

export interface KioskBackend {
  readonly mode: "tauri" | "preview";
  login_customer(args: LoginArgs): Promise<{ customer: Customer }>;
  logout_customer(): Promise<Record<string, never>>;
  refresh_customer(): Promise<{ customer: Customer }>;
  get_agent_status(): Promise<AgentStatus>;
  list_games(): Promise<{ games: Game[] }>;
  launch_game(args: LaunchArgs): Promise<Record<string, unknown>>;
}
