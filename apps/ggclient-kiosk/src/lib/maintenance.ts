import type { LockdownStatus, MaintenanceSession, StaffUnlockResult } from "./types";

/** Monotonic-ish millisecond clock for local elapsed countdown math. */
export function elapsedNowMs(): number {
  return typeof performance !== "undefined" && typeof performance.now === "function"
    ? performance.now()
    : Date.now();
}

/** Builds the overlay session from a successful `staff_unlock` result. */
export function sessionFromUnlock(result: StaffUnlockResult): MaintenanceSession {
  return {
    staffName: result.staff_name.trim() || null,
    authorizationId: result.authorization_id,
    expiresAt: result.expires_at,
    remainingSeconds: Math.max(0, Math.ceil(result.duration_s)),
    startedAtMs: elapsedNowMs(),
    state: "authorized",
  };
}

/**
 * Rebuilds the overlay session from `get_lockdown_status` so a reloaded
 * webview stays out of customer UI during maintenance. Returns null when
 * maintenance is idle. The status payload has no staff name or duration, so
 * the countdown approximates from `maintenance_expires_at` and the agent's
 * auto-expiry remains authoritative.
 */
export function sessionFromLockdownStatus(status: LockdownStatus): MaintenanceSession | null {
  if (status.maintenance_state === "idle") return null;
  let remaining: number | null = null;
  if (status.maintenance_expires_at) {
    const expiryMs = Date.parse(status.maintenance_expires_at);
    if (!Number.isNaN(expiryMs)) {
      remaining = Math.max(0, Math.ceil((expiryMs - Date.now()) / 1000));
    }
  }
  return {
    staffName: null,
    authorizationId: null,
    expiresAt: status.maintenance_expires_at,
    remainingSeconds: remaining,
    startedAtMs: elapsedNowMs(),
    state: status.maintenance_state,
  };
}

/** Seconds left on the maintenance session, or null when no countdown exists. */
export function remainingSecondsFor(session: MaintenanceSession, nowMs: number = elapsedNowMs()): number | null {
  if (session.remainingSeconds === null) return null;
  const elapsed = Math.max(0, (nowMs - session.startedAtMs) / 1000);
  return Math.max(0, Math.ceil(session.remainingSeconds - elapsed));
}

/** Formats whole seconds as MM:SS (minutes can exceed 59 on long sessions). */
export function formatCountdown(rawSeconds: number): string {
  const seconds = Number.isFinite(rawSeconds) ? Math.max(0, Math.floor(rawSeconds)) : 0;
  const minutes = Math.floor(seconds / 60);
  const remainder = seconds % 60;
  return `${String(minutes).padStart(2, "0")}:${String(remainder).padStart(2, "0")}`;
}
