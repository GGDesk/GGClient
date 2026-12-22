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
  /** Café/workspace display name from the agent cache (`GGDesk Station` when unknown). */
  workspace_name: string;
  needs_setup: boolean;
  setup_completed: boolean;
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

export type LockdownState = "inactive" | "installed" | "needs_reboot" | "error";

export type MaintenanceState = "idle" | "authorized" | "active" | "relocking";

/** Non-idle maintenance states shown by the maintenance overlay. */
export type ActiveMaintenanceState = Exclude<MaintenanceState, "idle">;

export interface StaffUnlockArgs {
  email: string;
  password: string;
  reason?: string;
}

export interface StaffUnlockResult {
  authorization_id: string;
  staff_name: string;
  expires_at: string;
  duration_s: number;
  state: "maintenance_pending";
}

export interface SuperadminUnlockArgs {
  password: string;
}

export interface StaffLockResult {
  state: "relocking";
}

export interface LockdownStatus {
  lockdown_state: LockdownState;
  maintenance_state: MaintenanceState;
  maintenance_expires_at: string | null;
  kiosk_user: string | null;
}

/**
 * UI-level maintenance session. Countdown math uses a monotonic `startedAtMs`
 * and `remainingSeconds` captured locally, never the server wall clock.
 */
export interface MaintenanceSession {
  staffName: string | null;
  authorizationId: string | null;
  expiresAt: string | null;
  remainingSeconds: number | null;
  startedAtMs: number;
  state: ActiveMaintenanceState;
}

export interface SetupWorkspaceInfo {
  slug?: string | null;
  name?: string | null;
}

/** Kiosk-safe setup game card. Never carries executable paths or arguments. */
export interface SetupGame {
  game_id: string;
  installation_id: string;
  name: string;
  artwork_url: string | null;
  description: string | null;
  enabled: boolean;
  path_added: boolean;
  path_source: string | null;
}

export interface SetupState {
  needs_setup: boolean;
  workspace: SetupWorkspaceInfo | null;
  games: SetupGame[];
}

export interface SetupGamesResult {
  games: SetupGame[];
}

export interface SetupConnectArgs {
  workspace_slug: string;
  /** Supply exactly one of pairing_code or device_token. */
  pairing_code?: string;
  device_token?: string;
}

export interface SetupConnectResult {
  connected: boolean;
  workspace: {
    name: string;
    slug: string;
  };
  station_name: string;
}

export interface SetupSetGamePathArgs {
  game_id: string;
  exe_path: string;
  working_dir?: string | null;
  launch_args?: string | null;
}

export interface SetupSetGamePathResult {
  game_id: string;
  saved: boolean;
  path_source: string;
}

export interface SetupCompleteArgs {
  game_ids?: string[] | null;
}

export interface SetupCompleteResult {
  completed: boolean;
}

export interface KioskBackend {
  readonly mode: "tauri" | "preview";
  login_customer(args: LoginArgs): Promise<{ customer: Customer }>;
  logout_customer(): Promise<Record<string, never>>;
  refresh_customer(): Promise<{ customer: Customer }>;
  get_agent_status(): Promise<AgentStatus>;
  list_games(): Promise<{ games: Game[] }>;
  launch_game(args: LaunchArgs): Promise<Record<string, unknown>>;
  get_setup_state(): Promise<SetupState>;
  get_setup_games(): Promise<SetupGamesResult>;
  setup_connect_workspace(args: SetupConnectArgs): Promise<SetupConnectResult>;
  setup_set_game_path(args: SetupSetGamePathArgs): Promise<SetupSetGamePathResult>;
  setup_complete(args?: SetupCompleteArgs): Promise<SetupCompleteResult>;
  staffUnlock(args: StaffUnlockArgs): Promise<StaffUnlockResult>;
  superadminUnlock(args: SuperadminUnlockArgs): Promise<StaffUnlockResult>;
  staffLock(): Promise<StaffLockResult>;
  getLockdownStatus(): Promise<LockdownStatus>;
}
