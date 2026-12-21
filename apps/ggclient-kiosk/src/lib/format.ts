import type { Customer, Wallet } from "./types";

/** Formats server-provided seconds as hours and minutes, e.g. 10020 -> "2h 47m". */
export function formatDuration(rawSeconds: number): string {
  const seconds = Number.isFinite(rawSeconds) ? Math.max(0, Math.floor(rawSeconds)) : 0;
  const totalMinutes = Math.floor(seconds / 60);
  const hours = Math.floor(totalMinutes / 60);
  const minutes = totalMinutes % 60;
  if (hours > 0) {
    return `${hours}h ${minutes}m`;
  }
  if (totalMinutes > 0) {
    return `${totalMinutes}m`;
  }
  return seconds > 0 ? "<1m" : "0m";
}

export interface WalletDisplay {
  label: "Reserved time" | "Wallet time";
  value: string;
  tone: "reserved" | "wallet";
}

/**
 * Wallet indicator source of truth: server values only, no local countdown.
 * Reserved time takes priority whenever the backend reports it above zero.
 */
export function walletDisplay(wallet: Wallet): WalletDisplay {
  const reserved = Number.isFinite(wallet.reserved_seconds) ? Math.max(0, wallet.reserved_seconds) : 0;
  if (reserved > 0) {
    return {
      label: "Reserved time",
      value: formatDuration(reserved),
      tone: "reserved",
    };
  }
  return {
    label: "Wallet time",
    value: formatDuration(wallet.available_seconds),
    tone: "wallet",
  };
}

export function firstName(fullName: string): string {
  const trimmed = fullName.trim();
  if (!trimmed) return "Player";
  return trimmed.split(/\s+/)[0] ?? "Player";
}

export function initials(fullName: string): string {
  const parts = fullName
    .trim()
    .split(/\s+/)
    .filter((part) => part.length > 0);
  if (parts.length === 0) return "GG";
  const first = parts[0] ?? "";
  const last = parts.length > 1 ? (parts[parts.length - 1] ?? "") : "";
  if (!last) return first.slice(0, 2).toUpperCase();
  return `${first.charAt(0)}${last.charAt(0)}`.toUpperCase();
}

export function greetingForNow(date: Date = new Date()): string {
  const hour = date.getHours();
  if (hour < 12) return "Good morning";
  if (hour < 18) return "Good afternoon";
  return "Good evening";
}

/** Keeps wallet arithmetic honest even if a transport omits total_seconds. */
export function normalizeCustomer(customer: Customer): Customer {
  const wallet = customer.wallet;
  const available = Number.isFinite(wallet.available_seconds) ? Math.max(0, wallet.available_seconds) : 0;
  const reserved = Number.isFinite(wallet.reserved_seconds) ? Math.max(0, wallet.reserved_seconds) : 0;
  const total = Number.isFinite(wallet.total_seconds) ? Math.max(0, wallet.total_seconds) : available + reserved;
  return {
    ...customer,
    wallet: {
      available_seconds: available,
      reserved_seconds: reserved,
      total_seconds: total,
      currency: typeof wallet.currency === "string" && wallet.currency.trim() ? wallet.currency : "time",
    },
  };
}
