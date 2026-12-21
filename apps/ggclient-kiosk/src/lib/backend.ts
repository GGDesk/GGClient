import type {
  AgentStatus,
  Customer,
  Game,
  KioskBackend,
  LaunchArgs,
  LockdownStatus,
  LoginArgs,
  StaffLockResult,
  StaffUnlockArgs,
  StaffUnlockResult,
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

/** `?preview=home` is honoured only in a plain browser, never inside Tauri. */
export function isPreviewHomeRequested(): boolean {
  if (typeof window === "undefined" || isTauriRuntime()) return false;
  const params = new URLSearchParams(window.location.search);
  return params.get("preview") === "home";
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

  staffLock(): Promise<StaffLockResult> {
    return this.invoke("staff_lock");
  }

  getLockdownStatus(): Promise<LockdownStatus> {
    return this.invoke("get_lockdown_status");
  }
}

export function createBackend(options: { previewHome?: boolean } = {}): KioskBackend {
  if (isTauriRuntime()) {
    return new TauriBackend();
  }
  return new MockBackend({ autoSession: options.previewHome === true });
}
