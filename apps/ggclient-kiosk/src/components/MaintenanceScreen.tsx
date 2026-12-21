import { useCallback, useEffect, useRef, useState } from "react";
import type { KioskBackend, MaintenanceSession } from "../lib/types";
import { describeStaffError, toCommandError } from "../lib/errors";
import { formatCountdown, remainingSecondsFor } from "../lib/maintenance";
import { Brand } from "./Brand";
import { AlertIcon, CheckIcon, LockIcon } from "./icons";
import { Spinner } from "./Spinner";

interface MaintenanceScreenProps {
  backend: KioskBackend;
  session: MaintenanceSession;
  /** Leaves the overlay and returns to the launcher home (preview only). */
  onExit: () => void;
}

/** How long the preview shows the relocking message before returning home. */
const PREVIEW_RELOCK_MS = 1200;

type LockSource = "manual" | "expiry";

export function MaintenanceScreen({ backend, session, onExit }: MaintenanceScreenProps) {
  const [remaining, setRemaining] = useState<number | null>(() => remainingSecondsFor(session));
  const [view, setView] = useState<"active" | "relocking">(session.state === "relocking" ? "relocking" : "active");
  const [locking, setLocking] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const lockingRef = useRef(false);
  const autoLockAttemptedRef = useRef(false);
  const exitTimerRef = useRef<number | null>(null);

  // Local elapsed countdown only: the server's `expires_at` may be skewed.
  useEffect(() => {
    if (view !== "active" || session.remainingSeconds === null) return;
    const update = () => {
      setRemaining(remainingSecondsFor(session));
    };
    update();
    const timer = window.setInterval(update, 250);
    return () => {
      window.clearInterval(timer);
    };
  }, [session, view]);

  useEffect(() => {
    return () => {
      if (exitTimerRef.current !== null) {
        window.clearTimeout(exitTimerRef.current);
        exitTimerRef.current = null;
      }
    };
  }, []);

  const performLock = useCallback(
    async (source: LockSource) => {
      if (lockingRef.current) return;
      lockingRef.current = true;
      setLocking(true);
      if (source === "manual") setError(null);
      try {
        await backend.staffLock();
        setError(null);
        setView("relocking");
        if (backend.mode === "preview") {
          // Browser preview has no Windows session to lock: briefly show the
          // relocking state, then return to the launcher home.
          exitTimerRef.current = window.setTimeout(() => {
            exitTimerRef.current = null;
            onExit();
          }, PREVIEW_RELOCK_MS);
        }
      } catch (raw) {
        // On expiry the failure is silent and never retried: the agent's own
        // auto-expiry is authoritative. Manual clicks always get inline copy.
        if (source === "manual") {
          setError(describeStaffError(toCommandError(raw)));
        }
      } finally {
        lockingRef.current = false;
        setLocking(false);
      }
    },
    [backend, onExit],
  );

  // At 00:00 show “Ending maintenance…” and ask the agent to lock exactly once.
  useEffect(() => {
    if (view !== "active" || remaining !== 0 || autoLockAttemptedRef.current) return;
    autoLockAttemptedRef.current = true;
    void performLock("expiry");
  }, [performLock, remaining, view]);

  const relocking = view === "relocking";
  const ending = !relocking && remaining === 0;
  const staffLabel = session.staffName ?? "Staff maintenance session";
  const title = relocking
    ? "Relocking kiosk"
    : session.state === "active"
      ? "Maintenance active"
      : "Maintenance authorized";
  const badgeLabel = relocking ? "Relocking" : ending || locking ? "In progress" : session.state === "active" ? "Active" : "Authorized";
  const countdown = remaining === null ? "--:--" : formatCountdown(remaining);

  return (
    <div className="maintenance-screen">
      <div className="maintenance-backdrop" aria-hidden="true">
        <span className="maintenance-glow" />
        <span className="maintenance-grid" />
      </div>

      <div className="maintenance-shell">
        <header className="maintenance-topbar">
          <Brand />
          <span className="maintenance-chip">
            <span className="maintenance-chip__dot" aria-hidden="true" />
            Staff maintenance
          </span>
        </header>

        <main className="maintenance-main">
          <section
            className={`maintenance-card${relocking ? " maintenance-card--relocking" : ""}`}
            aria-labelledby="maintenance-title"
          >
            <div className="maintenance-card__head">
              <span className="maintenance-card__badge" aria-hidden="true">
                {relocking ? <Spinner className="maintenance-card__spinner" /> : <LockIcon />}
              </span>
              <div className="maintenance-card__heading">
                <p className="maintenance-eyebrow">
                  <span className="maintenance-eyebrow__dot" aria-hidden="true" />
                  {badgeLabel}
                </p>
                <h1 id="maintenance-title" className="maintenance-title">
                  {title}
                </h1>
                <p className="maintenance-sub">
                  Authorized for <strong>{staffLabel}</strong>
                </p>
              </div>
            </div>

            {relocking ? (
              <div className="maintenance-progress" role="status" aria-live="polite">
                <p className="maintenance-progress__title">Relocking the kiosk…</p>
                <p className="maintenance-progress__text">
                  This station is signing out of maintenance and returning to kiosk mode. Windows will lock and this
                  screen will close on its own.
                </p>
              </div>
            ) : (
              <>
                <div className="maintenance-timer" role="timer" aria-label={`Maintenance time remaining ${countdown}`}>
                  <span className="maintenance-timer__label">Time remaining</span>
                  <span className="maintenance-timer__value">{countdown}</span>
                  <span className="maintenance-timer__hint">
                    {session.remainingSeconds === null
                      ? "Maintenance ends automatically."
                      : "Ends on its own at 00:00 — you can also lock the kiosk now."}
                  </span>
                </div>

                <ul className="maintenance-steps">
                  <li className="maintenance-step">
                    <span className="maintenance-step__icon" aria-hidden="true">
                      <CheckIcon />
                    </span>
                    <span>
                      <strong>Station locking.</strong> This station is locking and signing out of the customer launcher
                      for Windows maintenance.
                    </span>
                  </li>
                  <li className="maintenance-step">
                    <span className="maintenance-step__icon" aria-hidden="true">
                      <CheckIcon />
                    </span>
                    <span>
                      <strong>Windows sign-in.</strong> Sign in with your Windows maintenance account.
                    </span>
                  </li>
                  <li className="maintenance-step">
                    <span className="maintenance-step__icon" aria-hidden="true">
                      <CheckIcon />
                    </span>
                    <span>
                      <strong>Automatic return.</strong> When maintenance ends, the station returns to kiosk mode
                      automatically.
                    </span>
                  </li>
                </ul>

                {ending ? (
                  <div className="maintenance-ending" role="status" aria-live="polite">
                    <Spinner className="maintenance-ending__spinner" />
                    <span>Ending maintenance…</span>
                  </div>
                ) : null}

                {error ? (
                  <div className="maintenance-alert" role="alert">
                    <AlertIcon className="maintenance-alert__icon" />
                    <span>{error}</span>
                  </div>
                ) : null}

                <div className="maintenance-actions">
                  <button
                    type="button"
                    className="maintenance-lock-button"
                    onClick={() => void performLock("manual")}
                    disabled={locking}
                    aria-busy={locking}
                  >
                    {locking ? (
                      <Spinner className="maintenance-lock-button__spinner" />
                    ) : (
                      <LockIcon className="maintenance-lock-button__icon" />
                    )}
                    <span>{locking ? "Locking kiosk…" : "Lock kiosk now"}</span>
                  </button>
                  <p className="maintenance-actions__note">
                    Locking now skips the rest of the maintenance window and returns this station to kiosk mode.
                  </p>
                </div>
              </>
            )}
          </section>
        </main>
      </div>
    </div>
  );
}
