import type { ReactNode } from "react";
import { RefreshIcon } from "./icons";

export function StageSkeleton() {
  return (
    <div className="stage-skeleton" aria-label="Loading games" aria-busy="true" role="status">
      <div className="stage-skeleton__showcase" aria-hidden="true">
        <span className="skeleton skeleton--kicker" />
        <span className="skeleton skeleton--hero-title" />
        <span className="skeleton skeleton--hero-line" />
        <span className="skeleton skeleton--hero-line skeleton--hero-line--short" />
        <span className="skeleton skeleton--hero-button" />
      </div>
      <div className="stage-skeleton__rail" aria-hidden="true">
        <span className="skeleton skeleton--rail-head" />
        {Array.from({ length: 5 }, (_, index) => (
          <div className="rail-skeleton" key={index}>
            <span className="skeleton skeleton--thumb" />
            <span className="rail-skeleton__copy">
              <span className="skeleton skeleton--rail-tag" />
              <span className="skeleton skeleton--rail-name" />
            </span>
          </div>
        ))}
      </div>
      <span className="sr-only">Loading games…</span>
    </div>
  );
}

export function StageNotice({
  tone = "neutral",
  icon,
  title,
  detail,
  onRetry,
  retrying = false,
}: {
  tone?: "neutral" | "warn";
  icon: ReactNode;
  title: string;
  detail: string;
  onRetry?: () => void;
  retrying?: boolean;
}) {
  return (
    <div className={`stage-notice stage-notice--${tone}`} role="alert">
      <div className="stage-notice__card">
        <span className="stage-notice__icon" aria-hidden="true">
          {icon}
        </span>
        <div className="stage-notice__copy">
          <h2 className="stage-notice__title">{title}</h2>
          <p className="stage-notice__detail">{detail}</p>
        </div>
        {onRetry ? (
          <button
            type="button"
            className="ghost-button"
            onClick={onRetry}
            disabled={retrying}
            aria-busy={retrying}
          >
            <RefreshIcon className="ghost-button__icon" />
            <span>{retrying ? "Checking…" : "Retry"}</span>
          </button>
        ) : null}
      </div>
    </div>
  );
}
