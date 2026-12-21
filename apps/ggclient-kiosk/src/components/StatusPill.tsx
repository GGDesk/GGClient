import type { AgentStatus, GameHealth, PcStatus } from "../lib/types";

const STATUS_COPY: Record<PcStatus, { label: string; tone: string }> = {
  available: { label: "Available", tone: "ok" },
  occupied: { label: "Occupied", tone: "warn" },
  offline: { label: "Offline", tone: "danger" },
  maintenance: { label: "Maintenance", tone: "info" },
  unknown: { label: "Status unknown", tone: "muted" },
};

export function statusCopy(status: PcStatus): { label: string; tone: string } {
  return (STATUS_COPY as Record<string, { label: string; tone: string }>)[status] ?? STATUS_COPY.unknown;
}

export interface HealthInfo {
  label: string;
  tone: "ok" | "muted" | "warn" | "danger" | "neutral";
}

export function healthCopy(enabled: boolean, health: GameHealth | string): HealthInfo {
  if (!enabled) return { label: "Disabled", tone: "muted" };
  switch (health) {
    case "valid":
      return { label: "Installed", tone: "ok" };
    case "missing":
      return { label: "Not installed", tone: "warn" };
    case "invalid_path":
      return { label: "Install issue", tone: "danger" };
    default:
      return { label: "Not verified", tone: "neutral" };
  }
}

export function StatusPill({
  status,
  loading = false,
  large = false,
}: {
  status: AgentStatus | null;
  loading?: boolean;
  large?: boolean;
}) {
  if (loading) {
    return (
      <span className={`status-pill status-pill--muted${large ? " status-pill--large" : ""}`} aria-label="Checking PC status">
        <span className="status-pill__dot" />
        Checking status
      </span>
    );
  }
  const current = status?.status ?? "offline";
  const copy = statusCopy(current);
  return (
    <span
      className={`status-pill status-pill--${copy.tone}${large ? " status-pill--large" : ""}`}
      aria-label={`PC status: ${copy.label}`}
    >
      <span className="status-pill__dot" aria-hidden="true" />
      {copy.label}
    </span>
  );
}

export function HealthPill({ enabled, health }: { enabled: boolean; health: string }) {
  const info = healthCopy(enabled, health);
  return (
    <span className={`health-pill health-pill--${info.tone}`}>
      <span className="health-pill__dot" aria-hidden="true" />
      {info.label}
    </span>
  );
}
