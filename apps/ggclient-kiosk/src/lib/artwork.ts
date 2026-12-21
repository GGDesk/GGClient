import type { Game } from "./types";

/**
 * Artwork helpers.
 *
 * Production games may carry an `artwork_url`. Absolute URLs are used as-is;
 * root-relative paths are resolved against the GGDesk API origin. Anything
 * else (blank, protocol-relative, unsupported scheme) falls back to the local
 * deterministic gradient + monogram cover. No remote image is required.
 */

const DEFAULT_API_BASE = "https://ggapi.sparklee.space/api/v1";

function apiBaseUrl(): string {
  const configured = import.meta.env.VITE_GGDESK_API_BASE_URL as string | undefined;
  const value = (configured ?? "").trim();
  return value || DEFAULT_API_BASE;
}

export function apiOrigin(): string {
  try {
    return new URL(apiBaseUrl()).origin;
  } catch {
    return "https://ggapi.sparklee.space";
  }
}

export function resolveArtworkUrl(raw: string | null | undefined): string | null {
  if (typeof raw !== "string") return null;
  const value = raw.trim();
  if (!value) return null;
  // Protocol-relative URLs are ambiguous and not allowed by policy.
  if (value.startsWith("//")) return null;

  if (value.startsWith("/")) {
    try {
      const origin = apiOrigin();
      const resolved = new URL(value, `${origin}/`);
      if (resolved.protocol !== "https:" && resolved.protocol !== "http:") return null;
      if (resolved.origin !== origin) return null;
      return resolved.toString();
    } catch {
      return null;
    }
  }

  try {
    const parsed = new URL(value);
    if (parsed.protocol === "https:") return parsed.toString();
    // Plain http is only usable when it points at a locally configured API origin.
    if (parsed.protocol === "http:" && parsed.origin === apiOrigin()) return parsed.toString();
  } catch {
    return null;
  }
  return null;
}

interface CoverTheme {
  from: string;
  via: string;
  to: string;
  glow: string;
  monogram: string;
}

interface KnownTheme {
  pattern: RegExp;
  from: string;
  via: string;
  to: string;
  glow: string;
  monogram: string;
}

const KNOWN_THEMES: KnownTheme[] = [
  {
    pattern: /counter[-_ ]?strike|cs2|csgo/i,
    from: "#ff9a3d",
    via: "#d94f0c",
    to: "#3a1206",
    glow: "rgba(255, 196, 112, 0.9)",
    monogram: "CS2",
  },
  {
    pattern: /valorant/i,
    from: "#ff5c6c",
    via: "#c21f3f",
    to: "#2c0714",
    glow: "rgba(255, 140, 158, 0.85)",
    monogram: "VAL",
  },
  {
    pattern: /fortnite/i,
    from: "#9a7bff",
    via: "#3b56f0",
    to: "#150b3d",
    glow: "rgba(176, 156, 255, 0.9)",
    monogram: "FN",
  },
  {
    pattern: /ea[-_ ]?sports[-_ ]?fc|fc25|\bfc\b|fifa/i,
    from: "#37e6a8",
    via: "#0e8a68",
    to: "#042920",
    glow: "rgba(129, 255, 208, 0.78)",
    monogram: "FC",
  },
  {
    pattern: /minecraft/i,
    from: "#9bd957",
    via: "#4a8a2c",
    to: "#15270d",
    glow: "rgba(196, 255, 133, 0.8)",
    monogram: "MC",
  },
  {
    pattern: /apex/i,
    from: "#ff6b7a",
    via: "#c02038",
    to: "#280812",
    glow: "rgba(255, 156, 166, 0.85)",
    monogram: "APEX",
  },
];

const FALLBACK_THEMES: Omit<KnownTheme, "pattern" | "monogram">[] = [
  { from: "#5b8cff", via: "#2545dc", to: "#0d1645", glow: "rgba(140, 172, 255, 0.9)" },
  { from: "#f47bd4", via: "#a430a1", to: "#2f0b3c", glow: "rgba(255, 163, 233, 0.85)" },
  { from: "#ffc04d", via: "#e06a1c", to: "#3a1c05", glow: "rgba(255, 219, 150, 0.85)" },
  { from: "#38d6e0", via: "#187b9e", to: "#062634", glow: "rgba(137, 240, 247, 0.85)" },
  { from: "#9fe255", via: "#46882a", to: "#13250a", glow: "rgba(201, 255, 150, 0.85)" },
  { from: "#ff8d6b", via: "#c8393f", to: "#33101a", glow: "rgba(255, 176, 160, 0.85)" },
];

const STOP_WORDS = new Set(["the", "of", "and", "a", "an", "edition", "game"]);

function hashString(value: string): number {
  let hash = 5381;
  for (let index = 0; index < value.length; index += 1) {
    hash = ((hash << 5) + hash) ^ value.charCodeAt(index);
  }
  return hash >>> 0;
}

function monogramFromName(name: string): string {
  const words = name
    .toUpperCase()
    .replace(/[^A-Z0-9 ]+/g, " ")
    .split(/\s+/)
    .filter((word) => word.length > 0 && !STOP_WORDS.has(word.toLowerCase()));

  const letters = words.filter((word) => /^[A-Z]/.test(word));
  if (letters.length >= 2) {
    return `${(letters[0] ?? "").charAt(0)}${(letters[1] ?? "").charAt(0)}`;
  }
  const single = letters[0] ?? words[0] ?? "GG";
  return single.slice(0, single.length <= 3 ? single.length : 2);
}

export function coverTheme(game: Pick<Game, "game_id" | "name">): CoverTheme {
  const haystack = `${game.game_id} ${game.name}`;
  for (const known of KNOWN_THEMES) {
    if (known.pattern.test(haystack)) {
      return {
        from: known.from,
        via: known.via,
        to: known.to,
        glow: known.glow,
        monogram: known.monogram,
      };
    }
  }
  const fallback = FALLBACK_THEMES[hashString(haystack) % FALLBACK_THEMES.length] ?? FALLBACK_THEMES[0]!;
  return {
    ...fallback,
    monogram: monogramFromName(game.name || "GG"),
  };
}
