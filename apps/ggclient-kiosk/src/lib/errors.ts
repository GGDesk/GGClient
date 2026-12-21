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
