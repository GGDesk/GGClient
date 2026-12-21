import { useEffect } from "react";
import { AlertIcon, InfoIcon } from "./icons";

export interface ToastData {
  id: number;
  tone: "error" | "success" | "info";
  title: string;
  detail?: string;
}

export function Toast({
  toast,
  onDismiss,
  duration = 5600,
}: {
  toast: ToastData | null;
  onDismiss: () => void;
  duration?: number;
}) {
  useEffect(() => {
    if (!toast) return;
    const timer = window.setTimeout(onDismiss, duration);
    return () => {
      window.clearTimeout(timer);
    };
  }, [toast, duration, onDismiss]);

  if (!toast) return null;
  const role = toast.tone === "error" ? "alert" : "status";

  return (
    <div className="toast-region" aria-live="polite" aria-atomic="true">
      <div className={`toast toast--${toast.tone}`} role={role}>
        <span className="toast__icon" aria-hidden="true">
          {toast.tone === "success" ? <InfoIcon /> : toast.tone === "info" ? <InfoIcon /> : <AlertIcon />}
        </span>
        <span className="toast__copy">
          <span className="toast__title">{toast.title}</span>
          {toast.detail ? <span className="toast__detail">{toast.detail}</span> : null}
        </span>
        <button type="button" className="toast__close" onClick={onDismiss} aria-label="Dismiss notification">
          <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
            <path d="m6.5 6.5 11 11m0-11-11 11" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
          </svg>
        </button>
      </div>
    </div>
  );
}
