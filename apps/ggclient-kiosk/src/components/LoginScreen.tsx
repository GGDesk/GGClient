import { useRef, useState, type FormEvent } from "react";
import type { Customer, KioskBackend } from "../lib/types";
import { describeLoginError, toCommandError } from "../lib/errors";
import { normalizeCustomer } from "../lib/format";
import { Brand } from "./Brand";
import {
  AlertIcon,
  ArrowRightIcon,
  BoltIcon,
  CheckIcon,
  EyeIcon,
  EyeOffIcon,
  GamepadIcon,
  PlayIcon,
  ShieldIcon,
} from "./icons";
import { Spinner } from "./Spinner";

interface LoginScreenProps {
  backend: KioskBackend;
  preview: boolean;
  notice?: string | null;
  onSignedIn: (customer: Customer) => void;
  onDismissNotice?: () => void;
}

export function LoginScreen({ backend, preview, notice, onSignedIn, onDismissNotice }: LoginScreenProps) {
  const [identifier, setIdentifier] = useState("");
  const [password, setPassword] = useState("");
  const [showPassword, setShowPassword] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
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

  return (
    <div className="login-screen">
      <div className="login-backdrop" aria-hidden="true">
        <span className="login-glow login-glow--primary" />
        <span className="login-glow login-glow--info" />
        <span className="login-grid" />
        <span className="login-sweep" />
      </div>

      <div className="login-shell">
        <header className="login-topbar">
          <Brand tone="login" />
          <span className="login-topbar__chip">
            <span className="login-topbar__dot" aria-hidden="true" />
            Customer sign-in
          </span>
        </header>

        <main className="login-layout">
          <section className="login-story" aria-labelledby="login-headline">
            <div className="login-story__orbit" aria-hidden="true">
              <span className="login-orbit login-orbit--a" />
              <span className="login-orbit login-orbit--b" />
              <span className="login-orbit login-orbit--c" />
              <span className="login-orbit-badge">
                <PlayIcon className="login-orbit-badge__icon" />
              </span>
            </div>

            <div className="login-story__content">
              <p className="login-eyebrow">
                <span className="login-eyebrow__dot" aria-hidden="true" />
                GGDesk station access
              </p>
              <h1 id="login-headline" className="login-headline">
                Your seat is ready.
                <br />
                <span className="login-headline__accent">Your next game awaits.</span>
              </h1>
              <p className="login-lede">
                Sign in with your GGDesk account to check your wallet time and launch the games installed on this
                station.
              </p>

              <ul className="login-points">
                <li className="login-point">
                  <span className="login-point__icon login-point__icon--primary" aria-hidden="true">
                    <CheckIcon />
                  </span>
                  <span>
                    <strong>Wallet time</strong> synced to your account
                  </span>
                </li>
                <li className="login-point">
                  <span className="login-point__icon login-point__icon--info" aria-hidden="true">
                    <BoltIcon />
                  </span>
                  <span>
                    <strong>One tap</strong> to launch installed games
                  </span>
                </li>
                <li className="login-point">
                  <span className="login-point__icon login-point__icon--soft" aria-hidden="true">
                    <ShieldIcon />
                  </span>
                  <span>
                    <strong>Private session</strong> — log out when you&apos;re done
                  </span>
                </li>
              </ul>
            </div>
          </section>

          <section className="login-card" aria-labelledby="login-title">
            <div className="login-card__badge" aria-hidden="true">
              <GamepadIcon />
            </div>
            <h2 id="login-title" className="login-card__title">
              Sign in to play
            </h2>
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
                    placeholder="e.g. alex.morgan"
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
                    placeholder="Enter your password"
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

            <p className="login-card__help">Need a hand? Ask a staff member at the counter.</p>

            {preview ? (
              <div className="login-demo">
                <span className="login-demo__dot" aria-hidden="true" />
                <span className="login-demo__text">Preview mode — any username and password will sign in.</span>
                <a className="login-demo__link" href="?preview=home">
                  Open sample station
                </a>
              </div>
            ) : null}
          </section>
        </main>
      </div>
    </div>
  );
}
