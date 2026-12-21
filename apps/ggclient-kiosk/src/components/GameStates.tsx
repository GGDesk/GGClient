import { RefreshIcon } from "./icons";

export function GameGridSkeleton() {
  return (
    <div className="game-grid" aria-label="Loading games" aria-busy="true" role="status">
      {Array.from({ length: 6 }, (_, index) => (
        <div className="game-card game-card--skeleton" key={index} aria-hidden="true">
          <div className="skeleton skeleton--art" />
          <div className="game-card__body">
            <div className="skeleton-row">
              <span className="skeleton skeleton--title" />
              <span className="skeleton skeleton--pill" />
            </div>
            <span className="skeleton skeleton--line" />
            <span className="skeleton skeleton--line skeleton--line--short" />
            <span className="skeleton skeleton--button" />
          </div>
        </div>
      ))}
      <span className="sr-only">Loading games…</span>
    </div>
  );
}

export function GameGridError({
  message,
  detail,
  onRetry,
  retrying,
}: {
  message: string;
  detail: string;
  onRetry: () => void;
  retrying: boolean;
}) {
  return (
    <div className="library-state" role="alert">
      <div className="library-state__icon library-state__icon--amber" aria-hidden="true">
        <svg viewBox="0 0 24 24" fill="none">
          <path d="M7.1 7.5h9.8c2.5 0 3.9 1.9 4.4 4.8.5 2.9.6 5.2-1.1 5.9-1.5.6-2.7-.6-3.8-2.1H7.6c-1.1 1.5-2.3 2.7-3.8 2.1-1.7-.7-1.6-3-1.1-5.9.5-2.9 1.9-4.8 4.4-4.8Z" stroke="currentColor" strokeWidth="1.8" />
          <path d="M8.5 11.8h3" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
        </svg>
      </div>
      <div className="library-state__copy">
        <h3 className="library-state__title">{message}</h3>
        <p className="library-state__detail">{detail}</p>
      </div>
      <button type="button" className="retry-button" onClick={onRetry} disabled={retrying} aria-busy={retrying}>
        <RefreshIcon className="retry-button__icon" />
        <span>{retrying ? "Checking…" : "Retry"}</span>
      </button>
    </div>
  );
}

export function GameGridEmpty() {
  return (
    <div className="library-state library-state--empty">
      <div className="library-state__icon" aria-hidden="true">
        <svg viewBox="0 0 24 24" fill="none">
          <path d="M7.1 7.5h9.8c2.5 0 3.9 1.9 4.4 4.8.5 2.9.6 5.2-1.1 5.9-1.5.6-2.7-.6-3.8-2.1H7.6c-1.1 1.5-2.3 2.7-3.8 2.1-1.7-.7-1.6-3-1.1-5.9.5-2.9 1.9-4.8 4.4-4.8Z" stroke="currentColor" strokeWidth="1.8" />
          <path d="M7.7 10.2v3.2M6.1 11.8h3.2M15.4 11.2h.01M17.5 13.2h.01" stroke="currentColor" strokeWidth="1.9" strokeLinecap="round" />
        </svg>
      </div>
      <div className="library-state__copy">
        <p className="library-state__title">No games assigned to this station yet — ask staff</p>
        <p className="library-state__detail">Once staff add games to this PC, they&apos;ll show up here.</p>
      </div>
    </div>
  );
}
