import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import type {
  KioskBackend,
  SetupConnectArgs,
  SetupGame,
  SetupSetGamePathResult,
  SetupState,
  SetupWorkspaceInfo,
} from "../lib/types";
import { describeSetupError, toCommandError } from "../lib/errors";
import { GameThumb } from "./GameArtwork";
import { AlertIcon, ArrowRightIcon, CheckIcon, EyeIcon, EyeOffIcon, RefreshIcon } from "./icons";
import { Spinner } from "./Spinner";

interface SetupWizardProps {
  backend: KioskBackend;
  initialState: SetupState;
  onComplete: () => void;
}

const SETUP_SLUG_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/;
const SETUP_PAIRING_CODE_PATTERN = /^[0-9]{6}$/;

function workspaceLabel(workspace: SetupWorkspaceInfo | null): string {
  const name = workspace?.name?.trim();
  if (name) return name;
  const slug = workspace?.slug?.trim();
  return slug ?? "";
}

export function SetupWizard({ backend, initialState, onComplete }: SetupWizardProps) {
  const connectedInitially = Boolean(workspaceLabel(initialState.workspace));
  const [step, setStep] = useState<1 | 2>(connectedInitially ? 2 : 1);
  const [workspace, setWorkspace] = useState<SetupWorkspaceInfo | null>(initialState.workspace);
  const [games, setGames] = useState<SetupGame[]>(initialState.games);
  const [gamesLoading, setGamesLoading] = useState(false);
  const [gamesError, setGamesError] = useState<string | null>(null);
  const [completing, setCompleting] = useState(false);
  const [completeError, setCompleteError] = useState<string | null>(null);

  // Step 1 form state. Pairing code is the primary path; the device token
  // fallback remains available behind a secondary toggle.
  const [slug, setSlug] = useState("");
  const [pairingCode, setPairingCode] = useState("");
  const [useDeviceToken, setUseDeviceToken] = useState(false);
  const [token, setToken] = useState("");
  const [showToken, setShowToken] = useState(false);
  const [connecting, setConnecting] = useState(false);
  const [connectError, setConnectError] = useState<string | null>(null);
  const slugRef = useRef<HTMLInputElement>(null);
  const pairingCodeRef = useRef<HTMLInputElement>(null);
  const tokenRef = useRef<HTMLInputElement>(null);

  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const loadGames = useCallback(async () => {
    setGamesLoading(true);
    setGamesError(null);
    try {
      const response = await backend.get_setup_games();
      if (!mountedRef.current) return;
      setGames(Array.isArray(response.games) ? response.games : []);
    } catch (raw) {
      if (!mountedRef.current) return;
      setGamesError(describeSetupError(toCommandError(raw)));
    } finally {
      if (mountedRef.current) setGamesLoading(false);
    }
  }, [backend]);

  // A previously connected station resumes directly at game paths.
  useEffect(() => {
    if (connectedInitially) {
      void loadGames();
    }
  }, [connectedInitially, loadGames]);

  function handleToggleConnectMode() {
    if (connecting) return;
    const nextUsesToken = !useDeviceToken;
    setUseDeviceToken(nextUsesToken);
    setConnectError(null);
    if (nextUsesToken) {
      setPairingCode("");
    } else {
      setToken("");
      setShowToken(false);
    }
  }

  async function handleConnect(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (connecting) return;
    setConnectError(null);

    const cleanSlug = slug.trim();
    if (!cleanSlug) {
      setConnectError("Enter the workspace slug from your GGDesk workspace.");
      slugRef.current?.focus();
      return;
    }
    if (!SETUP_SLUG_PATTERN.test(cleanSlug)) {
      setConnectError("Use letters, numbers, hyphens, underscores or dots for the workspace slug.");
      slugRef.current?.focus();
      return;
    }

    let args: SetupConnectArgs;
    if (useDeviceToken) {
      const cleanToken = token.trim();
      if (!cleanToken) {
        setConnectError("Enter the device token from GGDesk Panel.");
        tokenRef.current?.focus();
        return;
      }
      args = { workspace_slug: cleanSlug, device_token: cleanToken };
    } else {
      const cleanCode = pairingCode.trim();
      if (!cleanCode) {
        setConnectError("Enter the 6-digit pairing code from GGDesk Panel.");
        pairingCodeRef.current?.focus();
        return;
      }
      if (!SETUP_PAIRING_CODE_PATTERN.test(cleanCode)) {
        setConnectError("Enter all 6 digits of the pairing code.");
        pairingCodeRef.current?.focus();
        return;
      }
      args = { workspace_slug: cleanSlug, pairing_code: cleanCode };
    }

    setConnecting(true);
    try {
      const result = await backend.setup_connect_workspace(args);
      if (!mountedRef.current) return;
      setWorkspace(result.workspace);
      setPairingCode("");
      setToken("");
      setShowToken(false);
      setGames([]);
      setGamesError(null);
      setCompleteError(null);
      setStep(2);
      void loadGames();
    } catch (raw) {
      if (!mountedRef.current) return;
      setConnectError(
        describeSetupError(
          toCommandError(raw),
          useDeviceToken ? "device_token" : "pairing_code",
        ),
      );
      if (useDeviceToken) {
        setToken("");
        tokenRef.current?.focus();
      } else {
        setPairingCode("");
        pairingCodeRef.current?.focus();
      }
    } finally {
      if (mountedRef.current) setConnecting(false);
    }
  }

  function handleGameSaved(gameId: string, result: SetupSetGamePathResult) {
    setGames((current) =>
      current.map((game) =>
        game.game_id === result.game_id || game.game_id === gameId
          ? { ...game, path_added: true, path_source: result.path_source }
          : game,
      ),
    );
    setCompleteError(null);
  }

  async function handleComplete() {
    if (completing) return;
    const configuredIds = games.filter((game) => game.path_added).map((game) => game.game_id);
    if (configuredIds.length === 0) return;
    setCompleting(true);
    setCompleteError(null);
    try {
      await backend.setup_complete({ game_ids: configuredIds });
      if (!mountedRef.current) return;
      onComplete();
    } catch (raw) {
      if (!mountedRef.current) return;
      setCompleteError(describeSetupError(toCommandError(raw)));
    } finally {
      if (mountedRef.current) setCompleting(false);
    }
  }

  const connectedName = workspaceLabel(workspace);
  const configuredCount = games.filter((game) => game.path_added).length;
  const hasPathAdded = configuredCount > 0;

  return (
    <div className="setup-screen">
      <div className="setup-shell">
        <header className="setup-header">
          <div className="setup-header__top">
            <div className="setup-heading">
              <p className="setup-eyebrow">Station setup</p>
              <h1 className="setup-title">{step === 1 ? "Connect workspace" : "Game paths"}</h1>
            </div>
            <ol className="setup-steps" aria-label="Setup progress">
              <li
                className={`setup-step${step === 1 ? " setup-step--current" : " setup-step--done"}`}
                aria-current={step === 1 ? "step" : undefined}
              >
                <span className="setup-step__num" aria-hidden="true">
                  {step > 1 ? <CheckIcon /> : "1"}
                </span>
                <span className="setup-step__label">Connect workspace</span>
              </li>
              <li
                className={`setup-step${step === 2 ? " setup-step--current" : ""}`}
                aria-current={step === 2 ? "step" : undefined}
              >
                <span className="setup-step__num" aria-hidden="true">
                  2
                </span>
                <span className="setup-step__label">Game paths</span>
              </li>
            </ol>
          </div>
          {step === 2 && connectedName ? (
            <p className="setup-connected" role="status">
              <span className="setup-connected__icon" aria-hidden="true">
                <CheckIcon />
              </span>
              <span>
                Connected to <strong>{connectedName}</strong>
                {workspace?.slug ? <span className="setup-connected__slug"> · {workspace.slug}</span> : null}
              </span>
            </p>
          ) : null}
        </header>

        {step === 1 ? (
          <main className="setup-main setup-main--connect">
            <form className="setup-panel" onSubmit={handleConnect} noValidate aria-busy={connecting}>
              <p className="setup-intro">
                {useDeviceToken
                  ? "Enter the workspace slug and device token from GGDesk Panel to link this station to your café."
                  : "Enter the workspace slug and 6-digit pairing code from GGDesk Panel to link this station to your café."}
              </p>

              <div className="setup-field">
                <label className="setup-label" htmlFor="setup-slug">
                  Workspace slug
                </label>
                <input
                  id="setup-slug"
                  ref={slugRef}
                  className="setup-input"
                  type="text"
                  name="workspace_slug"
                  placeholder="e.g. neon-arcade"
                  value={slug}
                  onChange={(event) => {
                    setSlug(event.target.value);
                    if (connectError) setConnectError(null);
                  }}
                  autoComplete="off"
                  autoCapitalize="none"
                  autoCorrect="off"
                  spellCheck={false}
                  maxLength={100}
                  disabled={connecting}
                  aria-invalid={connectError ? true : undefined}
                  aria-describedby="setup-slug-help"
                  autoFocus
                />
                <p id="setup-slug-help" className="setup-help">
                  Find the slug in Panel under your workspace name or workspace URL.
                </p>
              </div>

              {useDeviceToken ? (
                <div className="setup-field">
                  <label className="setup-label" htmlFor="setup-token">
                    Device token
                  </label>
                  <div className="setup-input-wrap">
                    <input
                      id="setup-token"
                      ref={tokenRef}
                      className="setup-input setup-input--password"
                      type={showToken ? "text" : "password"}
                      name="device_token"
                      placeholder="Paste the device token"
                      value={token}
                      onChange={(event) => {
                        setToken(event.target.value);
                        if (connectError) setConnectError(null);
                      }}
                      autoComplete="off"
                      autoCapitalize="none"
                      autoCorrect="off"
                      spellCheck={false}
                      maxLength={4096}
                      disabled={connecting}
                      aria-invalid={connectError ? true : undefined}
                      aria-describedby="setup-token-help"
                    />
                    <button
                      type="button"
                      className="setup-input-toggle"
                      onClick={() => setShowToken((visible) => !visible)}
                      aria-label={showToken ? "Hide device token" : "Show device token"}
                      aria-pressed={showToken}
                      aria-controls="setup-token"
                      title={showToken ? "Hide device token" : "Show device token"}
                      disabled={connecting}
                    >
                      {showToken ? <EyeOffIcon /> : <EyeIcon />}
                    </button>
                  </div>
                  <p id="setup-token-help" className="setup-help">
                    In GGDesk Panel, open Devices, select this PC and copy its device token. It is stored securely on
                    this PC and never shown again.
                  </p>
                </div>
              ) : (
                <div className="setup-field">
                  <label className="setup-label" htmlFor="setup-pairing-code">
                    Pairing code
                  </label>
                  <input
                    id="setup-pairing-code"
                    ref={pairingCodeRef}
                    className="setup-input setup-input--code"
                    type="text"
                    name="pairing_code"
                    inputMode="numeric"
                    pattern="[0-9]{6}"
                    placeholder="6-digit code"
                    value={pairingCode}
                    onChange={(event) => {
                      setPairingCode(event.target.value.replace(/[^0-9]/g, "").slice(0, 6));
                      if (connectError) setConnectError(null);
                    }}
                    autoComplete="off"
                    autoCapitalize="none"
                    autoCorrect="off"
                    spellCheck={false}
                    maxLength={6}
                    disabled={connecting}
                    aria-invalid={connectError ? true : undefined}
                    aria-describedby="setup-pairing-code-help"
                  />
                  <p id="setup-pairing-code-help" className="setup-help">
                    In GGDesk Panel, open Devices, select this PC and generate a pairing code. It expires shortly and
                    works once.
                  </p>
                </div>
              )}

              <div className="setup-mode-switch">
                <button
                  type="button"
                  className="setup-mode-toggle"
                  onClick={handleToggleConnectMode}
                  disabled={connecting}
                >
                  {useDeviceToken ? "Use pairing code instead" : "Use device token instead"}
                </button>
              </div>

              {connectError ? (
                <div className="setup-alert setup-alert--error" role="alert">
                  <AlertIcon className="setup-alert__icon" />
                  <span>{connectError}</span>
                </div>
              ) : null}

              <div className="setup-actions setup-actions--connect">
                <button type="submit" className="setup-primary" disabled={connecting} aria-busy={connecting}>
                  {connecting ? <Spinner className="setup-primary__spinner" /> : null}
                  <span>{connecting ? "Connecting…" : "Connect workspace"}</span>
                  {!connecting ? <ArrowRightIcon className="setup-primary__icon" /> : null}
                </button>
              </div>
            </form>
          </main>
        ) : (
          <>
            <main className="setup-main setup-main--games">
              <div className="setup-games-bar">
                <p className="setup-intro">
                  Add a game path for at least one game. Games without a path won&apos;t appear in the customer
                  library.
                </p>
                <button
                  type="button"
                  className="setup-ghost"
                  onClick={() => void loadGames()}
                  disabled={gamesLoading || completing}
                  aria-busy={gamesLoading}
                >
                  <RefreshIcon className="setup-ghost__icon" />
                  <span>{gamesLoading ? "Refreshing…" : "Refresh games"}</span>
                </button>
              </div>

              {gamesError ? (
                <div className="setup-alert setup-alert--error" role="alert">
                  <AlertIcon className="setup-alert__icon" />
                  <span>{gamesError}</span>
                </div>
              ) : null}

              {gamesLoading && games.length === 0 ? (
                <div className="setup-state" role="status">
                  <Spinner className="setup-state__spinner" />
                  <span>Loading games…</span>
                </div>
              ) : games.length === 0 ? (
                <div className="setup-state">
                  <span>No games available yet. Refresh after assigning games in Panel.</span>
                </div>
              ) : (
                <ul className="setup-games">
                  {games.map((game) => (
                    <SetupGameCard
                      key={game.game_id}
                      game={game}
                      backend={backend}
                      disabled={completing}
                      onSaved={(result) => handleGameSaved(game.game_id, result)}
                    />
                  ))}
                </ul>
              )}
            </main>

            <footer className="setup-footer">
              {completeError ? (
                <div className="setup-alert setup-alert--error setup-alert--footer" role="alert">
                  <AlertIcon className="setup-alert__icon" />
                  <span>{completeError}</span>
                </div>
              ) : null}
              <div className="setup-footer__copy">
                <span className="setup-footer__count">
                  {configuredCount} {configuredCount === 1 ? "game" : "games"} with a path added
                </span>
                <span className="setup-footer__hint">
                  {hasPathAdded
                    ? "You can add more game paths later in Panel."
                    : "Add at least one game path to finish setup."}
                </span>
              </div>
              <button
                type="button"
                className="setup-primary setup-primary--finish"
                onClick={() => void handleComplete()}
                disabled={!hasPathAdded || completing || gamesLoading}
                aria-busy={completing}
              >
                {completing ? <Spinner className="setup-primary__spinner" /> : null}
                <span>{completing ? "Finishing…" : "Finish setup"}</span>
              </button>
            </footer>
          </>
        )}
      </div>
    </div>
  );
}

interface SetupGameCardProps {
  game: SetupGame;
  backend: KioskBackend;
  disabled: boolean;
  onSaved: (result: SetupSetGamePathResult) => void;
}

function SetupGameCard({ game, backend, disabled, onSaved }: SetupGameCardProps) {
  const [exePath, setExePath] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [editing, setEditing] = useState(false);

  const mountedRef = useRef(true);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const showInput = !game.path_added || editing;

  async function handleSave() {
    if (saving || disabled) return;
    const clean = exePath.trim();
    if (!clean) {
      setError("Enter the full path to the game executable.");
      inputRef.current?.focus();
      return;
    }
    setSaving(true);
    setError(null);
    try {
      const result = await backend.setup_set_game_path({ game_id: game.game_id, exe_path: clean });
      if (!mountedRef.current) return;
      setExePath("");
      setEditing(false);
      onSaved(result);
    } catch (raw) {
      if (!mountedRef.current) return;
      setError(describeSetupError(toCommandError(raw)));
    } finally {
      if (mountedRef.current) setSaving(false);
    }
  }

  function handleCancelEdit() {
    if (saving) return;
    setEditing(false);
    setExePath("");
    setError(null);
  }

  const inputId = `setup-path-${game.game_id}`;
  const errorId = `setup-path-error-${game.game_id}`;

  return (
    <li className={`setup-card${game.path_added ? " setup-card--added" : ""}`}>
      <div className="setup-card__art">
        <GameThumb game={game} />
      </div>
      <div className="setup-card__body">
        <div className="setup-card__head">
          <h2 className="setup-card__name" title={game.name}>
            {game.name}
          </h2>
          <span className={`setup-badge${game.path_added ? " setup-badge--added" : ""}`}>
            {game.path_added ? "Path added" : "Add path"}
          </span>
        </div>
        <p className="setup-card__desc">{game.description?.trim() || "Ready to configure on this station."}</p>

        {game.path_added && !editing ? (
          <div className="setup-card__saved">
            <span className="setup-card__saved-copy">
              <CheckIcon className="setup-card__saved-icon" />
              Executable path saved
            </span>
            <button
              type="button"
              className="setup-card__change"
              onClick={() => setEditing(true)}
              disabled={disabled}
            >
              Change path
            </button>
          </div>
        ) : null}

        {showInput ? (
          <div className="setup-card__form">
            {!game.path_added ? (
              <label className="setup-card__label" htmlFor={inputId}>
                Executable path
              </label>
            ) : (
              <label className="setup-card__label setup-card__label--replace" htmlFor={inputId}>
                New executable path
              </label>
            )}
            <div className="setup-card__input-row">
              <input
                id={inputId}
                ref={inputRef}
                className="setup-input setup-input--compact"
                type="text"
                name={`exe_path_${game.game_id}`}
                placeholder="e.g. C:\Games\Valorant\valorant.exe"
                value={exePath}
                onChange={(event) => {
                  setExePath(event.target.value);
                  if (error) setError(null);
                }}
                autoComplete="off"
                autoCapitalize="none"
                autoCorrect="off"
                spellCheck={false}
                maxLength={512}
                disabled={saving || disabled}
                aria-invalid={error ? true : undefined}
                aria-describedby={error ? errorId : undefined}
              />
              <button
                type="button"
                className="setup-save"
                onClick={() => void handleSave()}
                disabled={saving || disabled}
                aria-busy={saving}
              >
                {saving ? <Spinner className="setup-save__spinner" /> : null}
                <span>{saving ? "Saving…" : "Save"}</span>
              </button>
              {game.path_added && editing ? (
                <button type="button" className="setup-card__cancel" onClick={handleCancelEdit} disabled={saving}>
                  Cancel
                </button>
              ) : null}
            </div>
            {error ? (
              <p id={errorId} className="setup-card__error" role="alert">
                <AlertIcon className="setup-card__error-icon" />
                <span>{error}</span>
              </p>
            ) : null}
          </div>
        ) : null}
      </div>
    </li>
  );
}
