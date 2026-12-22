import type {
  AgentStatus,
  Customer,
  Game,
  KioskBackend,
  LaunchArgs,
  LockdownStatus,
  LoginArgs,
  SetupCompleteArgs,
  SetupCompleteResult,
  SetupConnectArgs,
  SetupConnectResult,
  SetupGamesResult,
  SetupSetGamePathArgs,
  SetupSetGamePathResult,
  SetupState,
  StaffLockResult,
  StaffUnlockArgs,
  StaffUnlockResult,
  SuperadminUnlockArgs,
} from "./types";
import { toCommandError } from "./errors";
import { MockBackend } from "./mock";

interface TauriInternals {
  invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T>;
}

function tauriInternals(): TauriInternals | null {
  if (typeof window === "undefined") return null;
  const candidate = (window as unknown as { __TAURI_INTERNALS__?: Partial<TauriInternals> }).__TAURI_INTERNALS__;
  if (candidate && typeof candidate.invoke === "function") {
    return candidate as TauriInternals;
  }
  return null;
}

export function isTauriRuntime(): boolean {
  return tauriInternals() !== null;
}

export function isPreviewMode(): boolean {
  return !isTauriRuntime();
}

/** `?preview=setup|home` is honoured only in a plain browser, never inside Tauri. */
export function previewModeRequested(): "setup" | "home" | null {
  if (typeof window === "undefined" || isTauriRuntime()) return null;
  const params = new URLSearchParams(window.location.search);
  const preview = params.get("preview");
  if (preview === "home") return "home";
  if (preview === "setup") return "setup";
  return null;
}

export function isPreviewHomeRequested(): boolean {
  return previewModeRequested() === "home";
}

export function isPreviewSetupRequested(): boolean {
  return previewModeRequested() === "setup";
}

class TauriBackend implements KioskBackend {
  readonly mode = "tauri" as const;

  private async invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
    const internals = tauriInternals();
    if (!internals) {
      throw {
        code: "unexpected_error",
        message: "The kiosk runtime is not available. Please restart the kiosk app.",
      };
    }
    try {
      return await internals.invoke<T>(cmd, args);
    } catch (raw) {
      throw toCommandError(raw);
    }
  }

  login_customer(args: LoginArgs): Promise<{ customer: Customer }> {
    return this.invoke("login_customer", { identifier: args.identifier, password: args.password });
  }

  logout_customer(): Promise<Record<string, never>> {
    return this.invoke("logout_customer");
  }

  refresh_customer(): Promise<{ customer: Customer }> {
    return this.invoke("refresh_customer");
  }

  get_agent_status(): Promise<AgentStatus> {
    return this.invoke("get_agent_status");
  }

  list_games(): Promise<{ games: Game[] }> {
    return this.invoke("list_games");
  }

  get_setup_state(): Promise<SetupState> {
    return this.invoke("get_setup_state");
  }

  get_setup_games(): Promise<SetupGamesResult> {
    return this.invoke("get_setup_games");
  }

  setup_connect_workspace(args: SetupConnectArgs): Promise<SetupConnectResult> {
    return this.invoke("setup_connect_workspace", {
      workspace_slug: args.workspace_slug,
      // Send explicit nulls so either credential form deserializes as an
      // Option<String>; the unselected field never carries a secret.
      device_token: args.device_token ?? null,
      pairing_code: args.pairing_code ?? null,
    });
  }

  setup_set_game_path(args: SetupSetGamePathArgs): Promise<SetupSetGamePathResult> {
    const workingDir = args.working_dir?.trim();
    const launchArgs = args.launch_args?.trim();
    return this.invoke("setup_set_game_path", {
      game_id: args.game_id,
      exe_path: args.exe_path,
      working_dir: workingDir ? workingDir : null,
      launch_args: launchArgs ? launchArgs : null,
    });
  }

  setup_complete(args?: SetupCompleteArgs): Promise<SetupCompleteResult> {
    const gameIds = args?.game_ids?.filter((id) => id.trim().length > 0) ?? [];
    return this.invoke("setup_complete", {
      game_ids: gameIds.length > 0 ? gameIds : null,
    });
  }

  launch_game(args: LaunchArgs): Promise<Record<string, unknown>> {
    return this.invoke("launch_game", {
      game_id: args.game_id,
      installation_id: args.installation_id,
    });
  }

  staffUnlock(args: StaffUnlockArgs): Promise<StaffUnlockResult> {
    const reason = args.reason?.trim();
    return this.invoke("staff_unlock", {
      email: args.email,
      password: args.password,
      // Send `null` rather than a key with `undefined` so the agent always
      // receives the strict `{ email, password, reason? }` shape.
      reason: reason ? reason : null,
    });
  }

  superadminUnlock(args: SuperadminUnlockArgs): Promise<StaffUnlockResult> {
    return this.invoke("superadmin_unlock", { password: args.password });
  }

  staffLock(): Promise<StaffLockResult> {
    return this.invoke("staff_lock");
  }

  getLockdownStatus(): Promise<LockdownStatus> {
    return this.invoke("get_lockdown_status");
  }
}

export function createBackend(options: { previewHome?: boolean; previewSetup?: boolean } = {}): KioskBackend {
  if (isTauriRuntime()) {
    return new TauriBackend();
  }
  return new MockBackend({
    autoSession: options.previewHome === true,
    needsSetup: options.previewSetup === true,
  });
}
