import {
  useEffect,
  useRef,
  useState,
  type FormEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
} from "react";
import type { KioskBackend, StaffUnlockResult } from "../lib/types";
import { describeSuperAdminError, toCommandError } from "../lib/errors";
import { AlertIcon, CloseIcon, EyeIcon, EyeOffIcon, LockIcon } from "./icons";
import { Spinner } from "./Spinner";

interface SuperAdminDialogProps {
  backend: KioskBackend;
  onClose: () => void;
  onUnlocked: (result: StaffUnlockResult) => void;
}

const MAX_PASSWORD_LENGTH = 256;
const FOCUSABLE_SELECTOR = 'button:not([disabled]), input:not([disabled]), [href], [tabindex]:not([tabindex="-1"])';

function hasControlCharacters(value: string): boolean {
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code < 0x20 || code === 0x7f) return true;
  }
  return false;
}

export function SuperAdminDialog({ backend, onClose, onUnlocked }: SuperAdminDialogProps) {
  const [password, setPassword] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const cardRef = useRef<HTMLDivElement>(null);
  const passwordRef = useRef<HTMLInputElement>(null);
  const focusPasswordRef = useRef(false);

  // Esc closes unless a submit is in flight.
  useEffect(() => {
    function handleKeyDown(event: KeyboardEvent) {
      if (event.key !== "Escape" || submitting) return;
      event.preventDefault();
      setPassword("");
      setShowPassword(false);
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
    // Never leave the password sitting in component state on close.
    setPassword("");
    setShowPassword(false);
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

    if (!password) {
      setError("Enter the super admin password.");
      passwordRef.current?.focus();
      return;
    }
    if (password.length > MAX_PASSWORD_LENGTH) {
      setError("That password is too long.");
      passwordRef.current?.focus();
      return;
    }
    if (hasControlCharacters(password)) {
      setError("That password contains characters that aren't allowed.");
      passwordRef.current?.focus();
      return;
    }

    // Clear the field on every submit attempt and keep the password only in
    // the local one-shot call. It is never stored, logged or put in the URL.
    const submittedPassword = password;
    setPassword("");
    setShowPassword(false);
    setSubmitting(true);
    try {
      const result = await backend.superadminUnlock({ password: submittedPassword });
      setSubmitting(false);
      onUnlocked(result);
    } catch (raw) {
      setError(describeSuperAdminError(toCommandError(raw)));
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
        aria-labelledby="superadmin-dialog-title"
        aria-describedby="superadmin-dialog-sub"
        onKeyDown={handleCardKeyDown}
      >
        <header className="staff-modal__head">
          <span className="staff-modal__badge" aria-hidden="true">
            <LockIcon />
          </span>
          <div className="staff-modal__heading">
            <h2 id="superadmin-dialog-title" className="staff-modal__title">
              Super admin access
            </h2>
            <p id="superadmin-dialog-sub" className="staff-modal__sub">
              Enter the super admin password set in GGDesk Panel to unlock this station.
            </p>
          </div>
          <button
            type="button"
            className="staff-modal__close"
            onClick={closeDialog}
            disabled={submitting}
            aria-label="Close super admin access"
            title="Close"
          >
            <CloseIcon />
          </button>
        </header>

        <form className="staff-form" onSubmit={handleSubmit} noValidate aria-busy={submitting}>
          <div className="field">
            <label className="field__label" htmlFor="superadmin-password">
              Password
            </label>
            <div className="field__control field__control--password">
              <input
                id="superadmin-password"
                ref={passwordRef}
                className="field__input field__input--password"
                type={showPassword ? "text" : "password"}
                name="superadmin-password"
                placeholder="Super admin password"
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
                aria-describedby={error ? "superadmin-error" : undefined}
                autoFocus
              />
              <button
                type="button"
                className="field__toggle"
                onClick={() => setShowPassword((visible) => !visible)}
                aria-label={showPassword ? "Hide password" : "Show password"}
                aria-pressed={showPassword}
                aria-controls="superadmin-password"
                disabled={submitting}
                title={showPassword ? "Hide password" : "Show password"}
              >
                {showPassword ? <EyeOffIcon /> : <EyeIcon />}
              </button>
            </div>
          </div>

          {error ? (
            <div id="superadmin-error" className="staff-alert" role="alert">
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
              <span>{submitting ? "Unlocking…" : "Unlock station"}</span>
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
