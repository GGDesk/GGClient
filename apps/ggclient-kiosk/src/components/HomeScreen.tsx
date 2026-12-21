import { useCallback, useEffect, useRef, useState } from "react";
import type { AgentStatus, CommandError, Customer, Game, KioskBackend } from "../lib/types";
import { describeLaunchError, isSessionExpired, toCommandError } from "../lib/errors";
import { firstName, greetingForNow, initials, normalizeCustomer, walletDisplay } from "../lib/format";
import { Brand } from "./Brand";
import { GameCard, isLaunchable } from "./GameCard";
import { GameGridEmpty, GameGridError, GameGridSkeleton } from "./GameStates";
import { StatusPill } from "./StatusPill";
import { Toast, type ToastData } from "./Toast";
import {
  BrandMark,
  ClockIcon,
  LogOutIcon,
  MonitorIcon,
  RefreshIcon,
  WifiOffIcon,
} from "./icons";
import { Spinner } from "./Spinner";

interface Loadable<T> {
  data: T | null;
  loading: boolean;
  error: CommandError | null;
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
}

export function HomeScreen({
  backend,
  customer,
  onCustomerUpdate,
  onSessionExpired,
  onLoggedOut,
}: HomeScreenProps) {
  const [agent, setAgent] = useState<Loadable<AgentStatus>>({ data: null, loading: true, error: null });
  const [games, setGames] = useState<Loadable<Game[]>>({ data: null, loading: true, error: null });
  const [launchingKey, setLaunchingKey] = useState<string | null>(null);
  const [loggingOut, setLoggingOut] = useState(false);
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
    const retryAgent = Boolean(agent.error) || !games.error;
    const retryGames = Boolean(games.error) || !agent.error;
    if (retryAgent) void loadAgentStatus();
    if (retryGames) void loadGames();
    if (!retryAgent && !retryGames) {
      void loadAgentStatus();
      void loadGames();
    }
  }, [agent.error, games.error, loadAgentStatus, loadGames]);

  const handleRetryGames = useCallback(() => {
    void loadGames();
    if (agent.error?.code === "agent_unreachable") {
      void loadAgentStatus();
    }
  }, [agent.error, loadAgentStatus, loadGames]);

  const handleLaunch = useCallback(
    async (game: Game) => {
      if (launchingKey !== null || !isLaunchable(game)) return;
      const key = `${game.game_id}:${game.installation_id}`;
      setLaunchingKey(key);
      try {
        await backend.launch_game({ game_id: game.game_id, installation_id: game.installation_id });
        if (!mountedRef.current) return;
        showToast({
          tone: "success",
          title: `${game.name} is starting.`,
          detail: "Have fun — your session is running on this station.",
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

  const stationName = (agent.data?.station_name ?? "").trim() || "GGDesk Station";
  const stationStatus: AgentStatus | null =
    agent.data ?? (agent.error ? { station_name: stationName, status: "offline" } : null);
  const statusLoading = agent.loading && !agent.data;

  const agentUnreachable =
    agent.error?.code === "agent_unreachable" || games.error?.code === "agent_unreachable";
  const anyRetrying = agent.loading || games.loading;

  const wallet = walletDisplay(customer.wallet);
  const first = firstName(customer.full_name);
  const greeting = greetingForNow();
  const avatar = initials(customer.full_name);

  let heroLead = "Your wallet is loaded. Pick a game below to get started.";
  if (statusLoading) {
    heroLead = "Checking this station and loading your games…";
  } else if (stationStatus?.status === "available") {
    heroLead = "Your time is loaded and this station is ready. Pick a game below to jump in.";
  } else if (stationStatus?.status === "occupied") {
    heroLead = "You're signed in. This station is marked occupied — ask staff if a game won't start.";
  } else if (stationStatus?.status === "maintenance") {
    heroLead = "You're signed in. This station is under maintenance, so games may not launch right now.";
  } else if (stationStatus?.status === "offline" || stationStatus?.status === "unknown") {
    heroLead = "You're signed in, but this station looks offline. Ask staff for help.";
  }

  const gameCount = games.data?.length ?? 0;
  const libraryMeta = games.loading
    ? "Checking library…"
    : games.error
      ? "Library unavailable"
      : `${gameCount} ${gameCount === 1 ? "game" : "games"} on this station`;

  const libraryErrorCopy = games.error && !agentUnreachable ? describeLibraryError(games.error) : null;

  return (
    <div className="kiosk">
      <header className="topbar">
        <div className="topbar__left">
          <Brand />
          <span className="topbar__divider" aria-hidden="true" />
          <div className="station" aria-label="Station">
            <span className="station__icon" aria-hidden="true">
              <MonitorIcon />
            </span>
            <span className="station__name" title={stationName}>
              {stationName}
            </span>
            <StatusPill status={stationStatus} loading={statusLoading} />
          </div>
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

      <main className="kiosk__main">
        <section className="hero-band" aria-labelledby="hero-title">
          <div className="hero-band__copy">
            <p className="hero-band__eyebrow">
              <span className="hero-band__dot" aria-hidden="true" />
              Your session
            </p>
            <h1 id="hero-title" className="hero-band__title">
              {greeting}, {first}
              <span className="hero-band__period">.</span>
            </h1>
            <p className="hero-band__lead">{heroLead}</p>
          </div>

          <div className="hero-band__art" aria-hidden="true">
            <span className="hero-band__dots" />
            <span className="hero-band__ring hero-band__ring--a" />
            <span className="hero-band__ring hero-band__ring--b" />
            <span className="hero-band__ring hero-band__ring--c" />
            <span className="hero-band__stripe" />
            <span className="hero-band__tile">
              <BrandMark className="hero-band__tile-mark" />
            </span>
            <span className="hero-band__chip">
              <span className="hero-band__chip-dot" />
              GGDesk Kiosk
            </span>
          </div>
        </section>

        {agentUnreachable ? (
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
              className="retry-button retry-button--banner"
              onClick={handleRetryAll}
              disabled={anyRetrying}
              aria-busy={anyRetrying}
            >
              <RefreshIcon className="retry-button__icon" />
              <span>{anyRetrying ? "Checking…" : "Retry"}</span>
            </button>
          </div>
        ) : null}

        <section className="library" aria-labelledby="library-title">
          <div className="library__head">
            <div className="library__heading">
              <h2 id="library-title" className="library__title">
                Choose your game
              </h2>
              <span className="library__rule" aria-hidden="true" />
            </div>
            <span className="library__meta">{libraryMeta}</span>
          </div>

          {games.loading ? (
            <GameGridSkeleton />
          ) : agentUnreachable ? (
            <div className="library-state library-state--quiet" role="status">
              <div className="library-state__icon" aria-hidden="true">
                <WifiOffIcon />
              </div>
              <div className="library-state__copy">
                <p className="library-state__title">Game library is unavailable while the station agent is offline.</p>
                <p className="library-state__detail">
                  Use Retry above once the agent is running, or ask staff for help.
                </p>
              </div>
            </div>
          ) : libraryErrorCopy ? (
            <GameGridError
              message={libraryErrorCopy.message}
              detail={libraryErrorCopy.detail}
              onRetry={handleRetryGames}
              retrying={games.loading}
            />
          ) : games.data && games.data.length > 0 ? (
            <div className="game-grid">
              {games.data.map((game, index) => {
                const key = `${game.game_id}:${game.installation_id}`;
                return (
                  <GameCard
                    key={key}
                    game={game}
                    index={index}
                    launching={launchingKey === key}
                    locked={launchingKey !== null}
                    onLaunch={handleLaunch}
                  />
                );
              })}
            </div>
          ) : (
            <GameGridEmpty />
          )}
        </section>
      </main>

      <Toast toast={toast} onDismiss={dismissToast} />
    </div>
  );
}
