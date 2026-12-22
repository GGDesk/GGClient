import type { CommandError, Game } from "./types";

/** Converts any thrown value into the typed `{code, message}` command error. */
export function toCommandError(raw: unknown, fallbackCode = "unexpected_error"): CommandError {
  if (typeof raw === "object" && raw !== null) {
    const candidate = raw as { code?: unknown; message?: unknown };
    if (typeof candidate.code === "string" && typeof candidate.message === "string") {
      return {
        code: candidate.code,
        message: candidate.message,
      };
    }
  }
  if (typeof raw === "string" && raw.trim()) {
    return { code: fallbackCode, message: raw };
  }
  return {
    code: fallbackCode,
    message: "Something went wrong. Please try again.",
  };
}

export function isCommandError(raw: unknown): raw is CommandError {
  return (
    typeof raw === "object" &&
    raw !== null &&
    typeof (raw as { code?: unknown }).code === "string" &&
    typeof (raw as { message?: unknown }).message === "string"
  );
}

const LOGIN_ERROR_COPY: Record<string, string> = {
  invalid_credentials: "That username or password doesn't match. Check your details and try again.",
  customer_suspended: "This account is suspended. Please ask a staff member for help.",
  invalid_request: "Enter your username or email and password to continue.",
  validation_error: "Enter your username or email and password to continue.",
  rate_limited: "Too many sign-in attempts. Wait a moment and try again.",
  network_error: "We couldn't reach the GGDesk service. Check the station's connection and try again.",
  network_timeout: "The GGDesk service took too long to respond. Please try again.",
  service_unavailable: "The GGDesk service is temporarily unavailable. Please try again in a moment.",
  invalid_response: "The sign-in service returned an unexpected response. Please try again.",
};

/** Maps API error codes to plain, friendly sign-in feedback. */
export function describeLoginError(error: CommandError): string {
  const mapped = LOGIN_ERROR_COPY[error.code];
  if (mapped) return mapped;
  return "Sign-in failed. Please try again or ask a staff member for help.";
}

export interface LaunchFeedback {
  title: string;
  detail: string;
}

/** Maps launch failures to plain kiosk-friendly copy rather than raw agent errors. */
export function describeLaunchError(error: CommandError, game: Game): LaunchFeedback {
  switch (error.code) {
    case "unsupported_method":
      return {
        title: "Launching isn't available on this station yet.",
        detail: "Ask staff to update the station agent.",
      };
    case "preview_mode":
      return {
        title: "Preview: launch is handled by the Agent on Windows.",
        detail: "",
      };
    case "agent_unreachable":
      return {
        title: "The station agent isn't responding.",
        detail: "Ask staff to check the PC, then try again.",
      };
    case "agent_not_ready":
      return {
        title: "This station isn't ready to launch games yet.",
        detail: "Ask staff to finish setting up the station agent.",
      };
    case "game_disabled":
      return {
        title: "This game is turned off at this station.",
        detail: "Ask staff if you'd like to play it.",
      };
    case "launch_failed":
      return {
        title: `${game.name} couldn't start.`,
        detail: "Ask staff to check the game installation, then try again.",
      };
    case "invalid_request":
    case "invalid_game":
    case "game_not_found":
    case "installation_not_found":
    case "game_not_installed":
      return {
        title: `We couldn't start ${game.name}.`,
        detail: "Ask staff to check the game installation.",
      };
    default:
      return {
        title: `We couldn't start ${game.name}.`,
        detail: "Please try again or ask staff for help.",
      };
  }
}

export function isSessionExpired(error: CommandError): boolean {
  return error.code === "session_expired" || error.code === "unauthorized" || error.code === "unauthorized_client";
}

/** Fallback for staff/maintenance failures without dedicated copy. */
export const STAFF_UNAVAILABLE_MESSAGE = "Staff access is unavailable right now. Ask an administrator.";

const STAFF_ERROR_COPY: Record<string, string> = {
  invalid_credentials: "Email or password is incorrect.",
  forbidden: "This staff account can't unlock this station.",
  api_unreachable: "Can't reach GGDesk right now. Check the connection and try again.",
  rate_limited: "Too many attempts. Wait a minute and try again.",
  maintenance_active: "Maintenance access is already active.",
  no_active_maintenance: "No maintenance session is active.",
  lockdown_not_installed: "Kiosk lockdown isn't configured on this station.",
};

/**
 * Maps staff IPC errors to friendly copy. Anything not explicitly named
 * (agent_not_ready, unauthorized_client, unsupported_method, unknown codes,
 * transport failures) collapses to one safe, non-technical message.
 */
export function describeStaffError(error: CommandError): string {
  return STAFF_ERROR_COPY[error.code] ?? STAFF_UNAVAILABLE_MESSAGE;
}

const SUPERADMIN_ERROR_COPY: Record<string, string> = {
  invalid_credentials: "Incorrect super admin password.",
  forbidden: "Super admin access isn't allowed on this station.",
  api_unreachable: "Can't reach GGDesk right now. Check the connection and try again.",
  rate_limited: "Too many attempts. Wait a minute and try again.",
  maintenance_active: "Maintenance access is already active.",
  lockdown_not_installed: "Kiosk lockdown isn't configured on this station.",
  invalid_request: "Check the super admin password and try again.",
};

/**
 * Maps super admin unlock failures to friendly copy. Anything not explicitly
 * named collapses to one safe, non-technical message; raw agent text is never
 * shown.
 */
export function describeSuperAdminError(error: CommandError): string {
  return SUPERADMIN_ERROR_COPY[error.code] ?? STAFF_UNAVAILABLE_MESSAGE;
}

const SETUP_ERROR_COPY: Record<string, string> = {
  invalid_request: "Check the setup details and try again.",
  workspace_connect_failed: "Workspace or device token is invalid.",
  rate_limited: "Too many attempts. Wait a moment and try again.",
  api_unreachable: "Could not reach GGDesk. Check the connection and try again.",
  workspace_not_connected: "Connect your workspace before continuing setup.",
  workspace_unavailable: "Could not load the workspace games. Try again.",
  path_not_found: "That executable wasn't found. Check the path and try again.",
  invalid_path: "GGDesk rejected that game path. Check the path and try again.",
  game_not_assigned: "That game isn't assigned to this workspace anymore.",
  game_not_found: "That game isn't available on this station.",
  setup_save_failed: "Could not save the game path. Try again.",
  setup_incomplete: "Add a game path before finishing setup.",
  setup_unavailable: "Setup can't reach GGDesk on this station. Contact support.",
  agent_unreachable: "The station agent isn't responding. Try again in a moment.",
  agent_not_ready: "This station isn't ready for setup yet.",
  invalid_agent_response: "The station agent returned an unexpected response. Try again.",
  invalid_response: "The station agent returned an unexpected response. Try again.",
};

/** Maps first-run setup failures to plain inline copy (never raw agent text). */
export function describeSetupError(
  error: CommandError,
  connectMode?: "pairing_code" | "device_token",
): string {
  if (connectMode === "pairing_code" && error.code === "workspace_connect_failed") {
    return "Workspace or pairing code is invalid.";
  }
  return SETUP_ERROR_COPY[error.code] ?? "Setup couldn't complete that step. Check the details and try again.";
}
