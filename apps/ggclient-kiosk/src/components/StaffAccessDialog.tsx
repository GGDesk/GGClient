import {
  useEffect,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import type { KioskBackend, StaffUnlockResult } from "../lib/types";
import { describeStaffError, toCommandError } from "../lib/errors";
import { AlertIcon, CloseIcon, LockIcon } from "./icons";
import { Spinner } from "./Spinner";

interface StaffAccessDialogProps {
  backend: KioskBackend;
  onClose: () => void;
  onUnlocked: (result: StaffUnlockResult) => void;
}

const MAX_EMAIL_LENGTH = 255;
const MAX_PASSWORD_LENGTH = 256;
const MAX_REASON_LENGTH = 200;
const FOCUSABLE_SELECTOR = 'button:not([disabled]), input:not([disabled]), [href], [tabindex]:not([tabindex="-1"])';

export function StaffAccessDialog({ backend, onClose, onUnlocked }: StaffAccessDialogProps) {
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [reason, setReason] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const cardRef = useRef<HTMLDivElement>(null);
  const emailRef = useRef<HTMLInputElement>(null);
  const passwordRef = useRef<HTMLInputElement>(null);
  const focusPasswordRef = useRef(false);

  // Esc closes unless a submit is in flight.
  useEffect(() => {
    function handleKeyDown(event: KeyboardEvent) {
      if (event.key !== "Escape" || submitting) return;
      event.preventDefault();
      setPassword("");
      onClose();
    }
    document.addEventListener("keydown", handleKeyDown);
    return () => {
      document.removeEventListener("keydown", handleKeyDown);
    };
  }, [onClose, submitting]);

  // Inputs are disabled while submitting, so focus the password field only
  // after the failed attempt has re-enabled it.
  useEffect(() => {
    if (submitting || !focusPasswordRef.current) return;
    focusPasswordRef.current = false;
    passwordRef.current?.focus();
  }, [submitting]);

  function closeDialog() {
    if (submitting) return;
    // Never leave credentials sitting in component state on close.
    setPassword("");
    setEmail("");
    setReason("");
    setError(null);
    onClose();
  }

  function handleBackdropMouseDown(event: ReactMouseEvent<HTMLDivElement>) {
    if (event.button !== 0) return;
    if (event.target === event.currentTarget) closeDialog();
  }

  function handleCardKeyDown(event: ReactKeyboardEvent<HTMLDivElement>) {
    if (event.key !== "Tab") return;
    const card = cardRef.current;
    if (!card) return;
    const focusable = Array.from(card.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR));
    const first = focusable[0];
    const last = focusable[focusable.length - 1];
    if (!first || !last) return;
    if (event.shiftKey && document.activeElement === first) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && document.activeElement === last) {
      event.preventDefault();
      first.focus();
    }
  }

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (submitting) return;
    setError(null);

    const cleanEmail = email.trim();
    const cleanReason = reason.trim();

    if (!cleanEmail) {
      setError("Enter your staff email to continue.");
      emailRef.current?.focus();
      return;
    }
    if (cleanEmail.length > MAX_EMAIL_LENGTH) {
      setError("That email address is too long.");
      emailRef.current?.focus();
      return;
    }
    if (!password) {
      setError("Enter your password to continue.");
      passwordRef.current?.focus();
      return;
    }
    if (password.length > MAX_PASSWORD_LENGTH) {
      setError("That password is too long.");
      passwordRef.current?.focus();
      return;
    }
    if (cleanReason.length > MAX_REASON_LENGTH) {
      setError(`Keep the reason to ${MAX_REASON_LENGTH} characters or fewer.`);
      return;
    }

    setSubmitting(true);
    try {
      // Password is sent straight to the Tauri command / preview mock and is
      // never written to storage, logs or the URL.
      const result = await backend.staffUnlock({
        email: cleanEmail,
        password,
        reason: cleanReason ? cleanReason : undefined,
      });
      // Clear the password field on every submit attempt, success or failure.
      setPassword("");
      setSubmitting(false);
      onUnlocked(result);
    } catch (raw) {
      setPassword("");
      setError(describeStaffError(toCommandError(raw)));
      focusPasswordRef.current = true;
      setSubmitting(false);
    }
  }

  return (
    <div className="staff-modal" onMouseDown={handleBackdropMouseDown}>
      <div
        ref={cardRef}
        className="staff-modal__card"
        role="dialog"
        aria-modal="true"
        aria-labelledby="staff-dialog-title"
        aria-describedby="staff-dialog-sub"
        onKeyDown={handleCardKeyDown}
      >
        <header className="staff-modal__head">
          <span className="staff-modal__badge" aria-hidden="true">
            <LockIcon />
          </span>
          <div className="staff-modal__heading">
            <h2 id="staff-dialog-title" className="staff-modal__title">
              Staff access
            </h2>
            <p id="staff-dialog-sub" className="staff-modal__sub">
              Unlock this station for Windows maintenance.
            </p>
          </div>
          <button
            type="button"
            className="staff-modal__close"
            onClick={closeDialog}
            disabled={submitting}
            aria-label="Close staff access"
            title="Close"
          >
            <CloseIcon />
          </button>
        </header>

        <form className="staff-form" onSubmit={handleSubmit} noValidate aria-busy={submitting}>
          <div className="field">
            <label className="field__label" htmlFor="staff-email">
              Email
            </label>
            <div className="field__control">
              <input
                id="staff-email"
                ref={emailRef}
                className="field__input"
                type="email"
                name="staff-email"
                placeholder="staff@example.com"
                value={email}
                onChange={(event) => {
                  setEmail(event.target.value);
                  if (error) setError(null);
                }}
                autoComplete="off"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                maxLength={MAX_EMAIL_LENGTH}
                disabled={submitting}
                aria-invalid={error ? true : undefined}
                aria-describedby={error ? "staff-error" : undefined}
                autoFocus
              />
            </div>
          </div>

          <div className="field">
            <label className="field__label" htmlFor="staff-password">
              Password
            </label>
            <div className="field__control">
              <input
                id="staff-password"
                ref={passwordRef}
                className="field__input"
                type="password"
                name="staff-password"
                placeholder="Staff password"
                value={password}
                onChange={(event) => {
                  setPassword(event.target.value);
                  if (error) setError(null);
                }}
                autoComplete="off"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                maxLength={MAX_PASSWORD_LENGTH}
                disabled={submitting}
                aria-invalid={error ? true : undefined}
                aria-describedby={error ? "staff-error" : undefined}
              />
            </div>
          </div>

          <div className="field">
            <label className="field__label" htmlFor="staff-reason">
              Reason (optional)
            </label>
            <div className="field__control">
              <input
                id="staff-reason"
                className="field__input"
                type="text"
                name="staff-reason"
                placeholder="e.g. swap RAM, driver update"
                value={reason}
                onChange={(event) => setReason(event.target.value)}
                autoComplete="off"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                maxLength={MAX_REASON_LENGTH}
                disabled={submitting}
              />
            </div>
          </div>

          {error ? (
            <div id="staff-error" className="staff-alert" role="alert">
              <AlertIcon className="staff-alert__icon" />
              <span>{error}</span>
            </div>
          ) : null}

          <div className="staff-form__actions">
            <button type="button" className="staff-cancel" onClick={closeDialog} disabled={submitting}>
              Cancel
            </button>
            <button type="submit" className="staff-submit" disabled={submitting} aria-busy={submitting}>
              {submitting ? <Spinner className="staff-submit__spinner" /> : null}
              <span>{submitting ? "Unlocking…" : "Unlock maintenance"}</span>
            </button>
          </div>
        </form>

        <p className="staff-modal__note">
          Maintenance signs this station out of the customer launcher and ends automatically. The password is never
          saved on this PC.
        </p>
      </div>
    </div>
  );
}
