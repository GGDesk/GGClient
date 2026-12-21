import type { Game } from "../lib/types";
import { GameArtwork } from "./GameArtwork";
import { HealthPill } from "./StatusPill";
import { PlayIcon } from "./icons";
import { Spinner } from "./Spinner";

export function isLaunchable(game: Game): boolean {
  if (!game.enabled) return false;
  if (game.health === "missing" || game.health === "invalid_path") return false;
  return true;
}

interface GameCardProps {
  game: Game;
  index: number;
  launching: boolean;
  locked: boolean;
  onLaunch: (game: Game) => void;
}

export function GameCard({ game, index, launching, locked, onLaunch }: GameCardProps) {
  const launchable = isLaunchable(game);
  const disabled = !launchable || locked;
  const description = game.description.trim() || "Ready to play on this station.";
  const disabledReason = !game.enabled
    ? "This game is turned off on this station."
    : game.health === "missing"
      ? "This game isn't installed yet. Ask staff for help."
      : game.health === "invalid_path"
        ? "This game's installation needs attention. Ask staff for help."
        : undefined;

  return (
    <article
      className={`game-card${launching ? " game-card--launching" : ""}${!launchable ? " game-card--unavailable" : ""}`}
      aria-label={game.name}
    >
      <GameArtwork game={game} index={index} />
      <div className="game-card__body">
        <div className="game-card__head">
          <h3 className="game-card__title" title={game.name}>
            {game.name}
          </h3>
          <HealthPill enabled={game.enabled} health={game.health} />
        </div>
        <p className="game-card__desc">{description}</p>
        <button
          type="button"
          className="play-button"
          onClick={() => onLaunch(game)}
          disabled={disabled}
          aria-busy={launching}
          aria-label={launching ? `Launching ${game.name}` : `Play ${game.name}`}
          title={disabled ? disabledReason : `Launch ${game.name}`}
        >
          {launching ? (
            <>
              <Spinner className="play-button__spinner" />
              <span>Launching…</span>
            </>
          ) : (
            <>
              <PlayIcon className="play-button__icon" />
              <span>Play</span>
            </>
          )}
        </button>
      </div>
    </article>
  );
}
