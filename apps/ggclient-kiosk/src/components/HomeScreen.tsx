import { useCallback, useEffect, useRef, useState } from "react";
import type { AgentStatus, CommandError, Customer, Game, KioskBackend, StaffUnlockResult } from "../lib/types";
import { describeLaunchError, isSessionExpired, toCommandError } from "../lib/errors";
import { firstName, greetingForNow, initials, normalizeCustomer, walletDisplay } from "../lib/format";
import { GameBackdrop, GameThumb } from "./GameArtwork";
import { StageNotice, StageSkeleton } from "./GameStates";
import { StaffAccessDialog } from "./StaffAccessDialog";
import { StatusPill, healthCopy } from "./StatusPill";
import { Toast, type ToastData } from "./Toast";
import {
  ClockIcon,
  GamepadIcon,
  LockIcon,
  LogOutIcon,
  MonitorIcon,
  PlayIcon,
  RefreshIcon,
  WifiOffIcon,
} from "./icons";
import { Spinner } from "./Spinner";

interface Loadable<T> {
  data: T | null;
  loading: boolean;
  error: CommandError | null;
}

function gameKey(game: Game): string {
  return `${game.game_id}:${game.installation_id}`;
}

function isLaunchable(game: Game): boolean {
  if (!game.enabled) return false;
  if (game.health === "missing" || game.health === "invalid_path") return false;
  return true;
}

function disabledReason(game: Game): string | undefined {
  if (!game.enabled) return "This game is turned off on this station. Ask staff for help.";
  if (game.health === "missing") return "This game isn't installed yet. Ask staff for help.";
  if (game.health === "invalid_path") return "This game's installation needs attention. Ask staff for help.";
  return undefined;
}

function describeLibraryError(error: CommandError): { message: string; detail: string } {
  switch (error.code) {
    case "agent_not_ready":
      return {
        message: "This station isn't finished setting up yet.",
        detail: "Ask staff to check the station agent, then try again.",
      };
    case "unsupported_method":
      return {
        message: "Game library isn't available on this station yet.",
        detail: "This station is running an older agent. Ask staff to update it so games appear here.",
      };
    case "invalid_agent_response":
    case "invalid_response":
      return {
        message: "We couldn't read this station's game library.",
        detail: "Please try again, or ask staff for help if it keeps happening.",
      };
    default:
      return {
        message: "We couldn't load the games on this station.",
        detail: "Please try again, or ask staff for help if it keeps happening.",
      };
  }
}

interface HomeScreenProps {
  backend: KioskBackend;
  customer: Customer;
  onCustomerUpdate: (customer: Customer) => void;
  onSessionExpired: () => void;
  onLoggedOut: () => void;
  onStaffUnlocked: (result: StaffUnlockResult) => void;
}

export function HomeScreen({
  backend,
  customer,
  onCustomerUpdate,
  onSessionExpired,
  onLoggedOut,
  onStaffUnlocked,
}: HomeScreenProps) {
  const [agent, setAgent] = useState<Loadable<AgentStatus>>({ data: null, loading: true, error: null });
  const [games, setGames] = useState<Loadable<Game[]>>({ data: null, loading: true, error: null });
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [launchingKey, setLaunchingKey] = useState<string | null>(null);
  const [loggingOut, setLoggingOut] = useState(false);
  const [staffOpen, setStaffOpen] = useState(false);
  const [toast, setToast] = useState<ToastData | null>(null);

  const mountedRef = useRef(true);
  const toastIdRef = useRef(0);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const showToast = useCallback((next: Omit<ToastData, "id">) => {
    toastIdRef.current += 1;
    setToast({ ...next, id: toastIdRef.current });
  }, []);

  const dismissToast = useCallback(() => {
    setToast(null);
  }, []);

  const loadAgentStatus = useCallback(async () => {
    setAgent((previous) => ({ ...previous, loading: true }));
    try {
      const data = await backend.get_agent_status();
      if (!mountedRef.current) return;
      setAgent({ data, loading: false, error: null });
    } catch (raw) {
      if (!mountedRef.current) return;
      const error = toCommandError(raw);
      setAgent((previous) => ({ data: previous.data, loading: false, error }));
    }
  }, [backend]);

  const loadGames = useCallback(async () => {
    setGames((previous) => ({ ...previous, loading: true }));
    try {
      const response = await backend.list_games();
      if (!mountedRef.current) return;
      setGames({ data: Array.isArray(response.games) ? response.games : [], loading: false, error: null });
    } catch (raw) {
      if (!mountedRef.current) return;
      const error = toCommandError(raw);
      setGames((previous) => ({ data: previous.data, loading: false, error }));
    }
  }, [backend]);

  // Station status and game library load independently so one failure never hides the other.
  useEffect(() => {
    void loadAgentStatus();
    void loadGames();
  }, [loadAgentStatus, loadGames]);

  // Keep wallet/customer details fresh from the server on entering the home screen.
  useEffect(() => {
    let active = true;
    backend
      .refresh_customer()
      .then((response) => {
        if (!active) return;
        onCustomerUpdate(normalizeCustomer(response.customer));
      })
      .catch((raw: unknown) => {
        if (!active) return;
        const error = toCommandError(raw);
        if (isSessionExpired(error)) {
          onSessionExpired();
        }
        // Other refresh failures are non-fatal: keep the customer returned by login.
      });
    return () => {
      active = false;
    };
  }, [backend, onCustomerUpdate, onSessionExpired]);

  const handleRetryAll = useCallback(() => {
    void loadAgentStatus();
    void loadGames();
  }, [loadAgentStatus, loadGames]);

  const handleRetryGames = useCallback(() => {
    void loadGames();
    if (agent.error?.code === "agent_unreachable") {
      void loadAgentStatus();
    }
  }, [agent.error, loadAgentStatus, loadGames]);

  const handleLaunch = useCallback(
    async (game: Game) => {
      if (launchingKey !== null || !isLaunchable(game)) return;
      const key = gameKey(game);
      setLaunchingKey(key);
      try {
        await backend.launch_game({ game_id: game.game_id, installation_id: game.installation_id });
        if (!mountedRef.current) return;
        showToast({
          tone: "success",
          title: `${game.name} is starting.`,
          detail: "The game is opening on this station.",
        });
      } catch (raw) {
        const error = toCommandError(raw);
        const feedback = describeLaunchError(error, game);
        if (!mountedRef.current) return;
        showToast({
          tone: "error",
          title: feedback.title,
          detail: feedback.detail ? feedback.detail : undefined,
        });
        if (error.code === "agent_unreachable") {
          void loadAgentStatus();
        }
      } finally {
        if (mountedRef.current) setLaunchingKey(null);
      }
    },
    [backend, launchingKey, loadAgentStatus, showToast],
  );

  async function handleLogout() {
    if (loggingOut) return;
    setLoggingOut(true);
    try {
      await backend.logout_customer();
    } catch {
      // The in-memory session is abandoned locally even if the command rejects.
    }
    onLoggedOut();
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

  const stationName = (agent.data?.station_name ?? "").trim() || "GGDesk Station";
  // Café name comes only from the agent status workspace name (plain words).
  const cafeName = (agent.data?.workspace_name ?? "").trim() || "GGDesk Station";
  const stationStatus: AgentStatus | null =
    agent.data ??
    (agent.error
      ? {
          station_name: stationName,
          status: "offline",
          workspace_name: cafeName,
          needs_setup: false,
          setup_completed: true,
        }
      : null);
  const statusLoading = agent.loading && !agent.data;

  const agentUnreachable =
    agent.error?.code === "agent_unreachable" || games.error?.code === "agent_unreachable";
  const anyRetrying = agent.loading || games.loading;

  const wallet = walletDisplay(customer.wallet);
  const first = firstName(customer.full_name);
  const greeting = greetingForNow();
  const avatar = initials(customer.full_name);

  const gameList = games.data ?? [];
  const selectedGame = gameList.find((game) => gameKey(game) === selectedKey) ?? gameList[0] ?? null;
  const selectedIndex = selectedGame ? gameList.indexOf(selectedGame) : -1;
  const selectedLaunching = selectedGame !== null && launchingKey === gameKey(selectedGame);
  const showShowcase = !games.loading && !agentUnreachable && !games.error && selectedGame !== null;

  let sessionLead = "Checking this station and loading your games…";
  if (statusLoading) {
    sessionLead = "Checking this station and loading your games…";
  } else if (stationStatus?.status === "available") {
    sessionLead = "Your time is loaded and this station is ready.";
  } else if (stationStatus?.status === "occupied") {
    sessionLead = "You're signed in. This station is marked occupied. Ask staff if a game won't start.";
  } else if (stationStatus?.status === "maintenance") {
    sessionLead = "This station is under maintenance, so games may not launch right now.";
  } else if (stationStatus?.status === "offline" || stationStatus?.status === "unknown") {
    sessionLead = "This station looks offline. Ask staff for help.";
  }

  const gameCount = gameList.length;
  const libraryMeta = games.loading
    ? "Checking library…"
    : games.error
      ? "Library unavailable"
      : `${gameCount} ${gameCount === 1 ? "game" : "games"}`;

  const libraryErrorCopy = games.error && !agentUnreachable ? describeLibraryError(games.error) : null;
  const selectedDescription = selectedGame
    ? selectedGame.description.trim() || "Ready to play on this station."
    : "";
  const selectedBadge = selectedGame ? healthCopy(selectedGame.enabled, selectedGame.health) : null;
  const selectedReason = selectedGame ? disabledReason(selectedGame) : undefined;

  return (
    <div className="kiosk">
      <div className="stage">
        {showShowcase && selectedGame ? (
          <>
            <GameBackdrop game={selectedGame} />
            <div className="stage__scrim" aria-hidden="true" />
          </>
        ) : null}

        <header className="topbar">
          <div className="topbar__left">
            <span className="topbar__cafe" title={cafeName}>
              {cafeName}
            </span>
            <div className="station" aria-label="Station">
              <span className="station__icon" aria-hidden="true">
                <MonitorIcon />
              </span>
              <span className="station__name" title={stationName}>
                {stationName}
              </span>
              <StatusPill status={stationStatus} loading={statusLoading} />
            </div>

            <button
              type="button"
              className="staff-button"
              onClick={() => setStaffOpen(true)}
              aria-haspopup="dialog"
              title="Staff access for maintenance"
            >
              <LockIcon className="staff-button__icon" />
              <span>Staff</span>
            </button>
          </div>

          <div className="topbar__right">
            <div
              className={`wallet wallet--${wallet.tone}`}
              role="group"
              aria-label={`${wallet.label}: ${wallet.value}`}
            >
              <span className="wallet__icon" aria-hidden="true">
                <ClockIcon />
              </span>
              <span className="wallet__copy">
                <span className="wallet__label">{wallet.label}</span>
                <span className="wallet__value">{wallet.value}</span>
              </span>
            </div>

            <div className="customer" title={customer.full_name}>
              <span className="customer__avatar" aria-hidden="true">
                {avatar}
              </span>
              <span className="customer__name">{first}</span>
            </div>

            <button
              type="button"
              className="logout-button"
              onClick={handleLogout}
              disabled={loggingOut}
              aria-busy={loggingOut}
            >
              {loggingOut ? (
                <Spinner className="logout-button__spinner" />
              ) : (
                <LogOutIcon className="logout-button__icon" />
              )}
              <span>{loggingOut ? "Signing out…" : "Logout"}</span>
            </button>
          </div>
        </header>

        {agentUnreachable && !games.loading ? (
          <div className="agent-banner" role="alert">
            <span className="agent-banner__icon" aria-hidden="true">
              <WifiOffIcon />
            </span>
            <div className="agent-banner__copy">
              <p className="agent-banner__title">Station agent is unreachable</p>
              <p className="agent-banner__text">
                Game library and launching are unavailable right now. Ask staff to check the GGClient Agent on this
                PC.
              </p>
            </div>
            <button
              type="button"
              className="ghost-button ghost-button--banner"
              onClick={handleRetryAll}
              disabled={anyRetrying}
              aria-busy={anyRetrying}
            >
              <RefreshIcon className="ghost-button__icon" />
              <span>{anyRetrying ? "Checking…" : "Retry"}</span>
            </button>
          </div>
        ) : null}

        <main className={`kiosk__main${showShowcase ? " kiosk__main--showcase" : ""}`}>
          {games.loading ? (
            <StageSkeleton />
          ) : agentUnreachable ? (
            <StageNotice
              tone="warn"
              icon={<WifiOffIcon />}
              title="Game library is unavailable while the station agent is offline."
              detail="Use Retry above once the agent is running, or ask staff for help."
            />
          ) : libraryErrorCopy ? (
            <StageNotice
              tone="warn"
              icon={<WifiOffIcon />}
              title={libraryErrorCopy.message}
              detail={libraryErrorCopy.detail}
              onRetry={handleRetryGames}
              retrying={games.loading}
            />
          ) : selectedGame ? (
            <>
              <section className="showcase" aria-labelledby="showcase-title">
                <div className="showcase__pills">
                  <span className="showcase__kicker">
                    <span className="showcase__kicker-dot" aria-hidden="true" />
                    {greeting}, {first}
                  </span>
                  {selectedBadge ? (
                    <span className={`showcase__badge showcase__badge--${selectedBadge.tone}`}>
                      {selectedBadge.label}
                    </span>
                  ) : null}
                </div>

                <h1 id="showcase-title" className="showcase__title">
                  {selectedGame.name}
                </h1>
                <p className="showcase__desc">{selectedDescription}</p>
                <p className="showcase__lead">{selectedReason ?? sessionLead}</p>

                <div className="showcase__actions">
                  <button
                    type="button"
                    className="play-button play-button--hero"
                    onClick={() => handleLaunch(selectedGame)}
                    disabled={!isLaunchable(selectedGame) || launchingKey !== null}
                    aria-busy={selectedLaunching}
                    aria-label={selectedLaunching ? `Launching ${selectedGame.name}` : `Play ${selectedGame.name}`}
                    title={selectedReason ?? `Launch ${selectedGame.name}`}
                  >
                    {selectedLaunching ? (
                      <Spinner className="play-button__spinner" />
                    ) : (
                      <span className="play-button__glyph" aria-hidden="true">
                        <PlayIcon />
                      </span>
                    )}
                    <span>{selectedLaunching ? "Launching…" : "Play"}</span>
                  </button>

                  <button
                    type="button"
                    className="ghost-button"
                    onClick={handleRetryGames}
                    disabled={games.loading || launchingKey !== null}
                    aria-busy={games.loading}
                  >
                    <RefreshIcon className="ghost-button__icon" />
                    <span>{games.loading ? "Refreshing…" : "Refresh games"}</span>
                  </button>
                </div>

                <p className="showcase__count">
                  Game {selectedIndex + 1} of {gameCount} on this station
                </p>
              </section>

              <aside className="game-rail" aria-label="Games on this station">
                <div className="game-rail__head">
                  <h2 className="game-rail__title">Choose your game</h2>
                  <span className="game-rail__meta">{libraryMeta}</span>
                </div>
                <ul className="game-rail__list">
                  {gameList.map((game) => {
                    const key = gameKey(game);
                    const badge = healthCopy(game.enabled, game.health);
                    const active = key === gameKey(selectedGame);
                    const launching = launchingKey === key;
                    return (
                      <li key={key}>
                        <button
                          type="button"
                          className={`rail-card${active ? " rail-card--active" : ""}${!isLaunchable(game) ? " rail-card--unavailable" : ""}`}
                          onClick={() => setSelectedKey(key)}
                          aria-pressed={active}
                          disabled={launchingKey !== null && !launching}
                          title={disabledReason(game) ?? `Show ${game.name}`}
                        >
                          <GameThumb game={game} />
                          <span className="rail-card__copy">
                            <span className="rail-card__tag">
                              {launching ? "Launching…" : badge.label}
                            </span>
                            <span className="rail-card__name">{game.name}</span>
                          </span>
                        </button>
                      </li>
                    );
                  })}
                </ul>
              </aside>
            </>
          ) : (
            <StageNotice
              icon={<GamepadIcon />}
              title="No games configured yet, ask staff to add a game path in setup"
              detail="Once a game path is added in setup, the game will show up here."
            />
          )}
        </main>

        <Toast toast={toast} onDismiss={dismissToast} />
      </div>

      {staffOpen ? (
        <StaffAccessDialog backend={backend} onClose={closeStaffDialog} onUnlocked={handleStaffUnlocked} />
      ) : null}
    </div>
  );
}
