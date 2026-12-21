import { useCallback, useRef, useState, type FormEvent } from "react";
import type { Customer, KioskBackend, StaffUnlockResult } from "../lib/types";
import { describeLoginError, toCommandError } from "../lib/errors";
import { normalizeCustomer } from "../lib/format";
import { StaffAccessDialog } from "./StaffAccessDialog";
import { SuperAdminDialog } from "./SuperAdminDialog";
import { AlertIcon, ArrowRightIcon, EyeIcon, EyeOffIcon, LockIcon } from "./icons";
import { Spinner } from "./Spinner";

interface LoginScreenProps {
  backend: KioskBackend;
  notice?: string | null;
  onSignedIn: (customer: Customer) => void;
  onDismissNotice?: () => void;
  onStaffUnlocked: (result: StaffUnlockResult) => void;
}

export function LoginScreen({ backend, notice, onSignedIn, onDismissNotice, onStaffUnlocked }: LoginScreenProps) {
  const [identifier, setIdentifier] = useState("");
  const [password, setPassword] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [staffOpen, setStaffOpen] = useState(false);
  const [superAdminOpen, setSuperAdminOpen] = useState(false);
  const identifierRef = useRef<HTMLInputElement>(null);
  const passwordRef = useRef<HTMLInputElement>(null);

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (submitting) return;
    onDismissNotice?.();
    setError(null);

    const cleanIdentifier = identifier.trim();
    if (!cleanIdentifier) {
      setError("Enter your username or email to continue.");
      identifierRef.current?.focus();
      return;
    }
    if (!password) {
      setError("Enter your password to continue.");
      passwordRef.current?.focus();
      return;
    }

    setSubmitting(true);
    try {
      const result = await backend.login_customer({ identifier: cleanIdentifier, password });
      onSignedIn(normalizeCustomer(result.customer));
    } catch (raw) {
      const commandError = toCommandError(raw);
      setError(describeLoginError(commandError));
      setPassword("");
      passwordRef.current?.focus();
    } finally {
      setSubmitting(false);
    }
  }

  function handleIdentifierChange(value: string) {
    setIdentifier(value);
    if (error) setError(null);
  }

  function handlePasswordChange(value: string) {
    setPassword(value);
    if (error) setError(null);
  }

  const closeStaffDialog = useCallback(() => {
    setStaffOpen(false);
  }, []);

  const handleStaffUnlocked = useCallback(
    (result: StaffUnlockResult) => {
      setStaffOpen(false);
      onStaffUnlocked(result);
    },
    [onStaffUnlocked],
  );

  const closeSuperAdminDialog = useCallback(() => {
    setSuperAdminOpen(false);
  }, []);

  const handleSuperAdminUnlocked = useCallback(
    (result: StaffUnlockResult) => {
      setSuperAdminOpen(false);
      onStaffUnlocked(result);
    },
    [onStaffUnlocked],
  );

  return (
    <div className="login-screen">
      <main className="login-card" aria-labelledby="login-title">
        <h1 id="login-title" className="login-card__title">
          Sign in
        </h1>
        <p className="login-card__sub">Use your GGDesk username or email and password.</p>

        <form className="login-form" onSubmit={handleSubmit} noValidate aria-busy={submitting}>
          <div className="field">
            <label className="field__label" htmlFor="login-identifier">
              Username or email
            </label>
            <div className="field__control">
              <input
                id="login-identifier"
                ref={identifierRef}
                className="field__input"
                type="text"
                name="identifier"
                placeholder="Username or email"
                value={identifier}
                onChange={(event) => handleIdentifierChange(event.target.value)}
                autoComplete="username"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                maxLength={254}
                disabled={submitting}
                aria-invalid={error ? true : undefined}
                aria-describedby={error ? "login-error" : undefined}
                autoFocus
              />
            </div>
          </div>

          <div className="field">
            <label className="field__label" htmlFor="login-password">
              Password
            </label>
            <div className="field__control field__control--password">
              <input
                id="login-password"
                ref={passwordRef}
                className="field__input field__input--password"
                type={showPassword ? "text" : "password"}
                name="password"
                placeholder="Password"
                value={password}
                onChange={(event) => handlePasswordChange(event.target.value)}
                autoComplete="current-password"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                maxLength={256}
                disabled={submitting}
                aria-invalid={error ? true : undefined}
                aria-describedby={error ? "login-error" : undefined}
              />
              <button
                type="button"
                className="field__toggle"
                onClick={() => setShowPassword((visible) => !visible)}
                aria-label={showPassword ? "Hide password" : "Show password"}
                aria-pressed={showPassword}
                aria-controls="login-password"
                disabled={submitting}
                title={showPassword ? "Hide password" : "Show password"}
              >
                {showPassword ? <EyeOffIcon /> : <EyeIcon />}
              </button>
            </div>
          </div>

          {notice && !error ? (
            <div className="login-alert login-alert--info" role="status">
              <AlertIcon className="login-alert__icon" />
              <span>{notice}</span>
            </div>
          ) : null}

          {error ? (
            <div id="login-error" className="login-alert login-alert--error" role="alert">
              <AlertIcon className="login-alert__icon" />
              <span>{error}</span>
            </div>
          ) : null}

          <button type="submit" className="login-submit" disabled={submitting} aria-busy={submitting}>
            <span className="login-submit__label">{submitting ? "Signing in…" : "Sign in"}</span>
            {submitting ? (
              <Spinner className="login-submit__spinner" />
            ) : (
              <ArrowRightIcon className="login-submit__arrow" />
            )}
          </button>
        </form>

        <div className="login-superadmin-row">
          <button
            type="button"
            className="login-superadmin"
            onClick={() => setSuperAdminOpen(true)}
            aria-haspopup="dialog"
          >
            Super admin login
          </button>
        </div>
      </main>

      <button
        type="button"
        className="login-staff"
        onClick={() => setStaffOpen(true)}
        aria-haspopup="dialog"
        title="Staff access for maintenance"
      >
        <LockIcon className="login-staff__icon" />
        <span>Staff</span>
      </button>

      {staffOpen ? (
        <StaffAccessDialog backend={backend} onClose={closeStaffDialog} onUnlocked={handleStaffUnlocked} />
      ) : null}

      {superAdminOpen ? (
        <SuperAdminDialog
          backend={backend}
          onClose={closeSuperAdminDialog}
          onUnlocked={handleSuperAdminUnlocked}
        />
      ) : null}
    </div>
  );
}
