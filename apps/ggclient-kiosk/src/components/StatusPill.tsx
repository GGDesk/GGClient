import type { AgentStatus, PcStatus } from "../lib/types";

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
  let label = "Installed";
  let tone = "ok";
  if (!enabled) {
    label = "Disabled";
    tone = "muted";
  } else {
    switch (health) {
      case "valid":
        label = "Installed";
        tone = "ok";
        break;
      case "missing":
        label = "Not installed";
        tone = "warn";
        break;
      case "invalid_path":
        label = "Install issue";
        tone = "danger";
        break;
      default:
        label = "Not verified";
        tone = "neutral";
        break;
    }
  }
  return (
    <span className={`health-pill health-pill--${tone}`}>
      <span className="health-pill__dot" aria-hidden="true" />
      {label}
    </span>
  );
}
