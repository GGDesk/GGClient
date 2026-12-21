import { useState, type CSSProperties } from "react";
import { coverTheme, resolveArtworkUrl } from "../lib/artwork";
import type { Game } from "../lib/types";

/** Minimal artwork fields shared by library games and setup game cards. */
export type ArtworkGame = Pick<Game, "game_id" | "name" | "artwork_url">;

function GeneratedCover({ game }: { game: Pick<Game, "game_id" | "name"> }) {
  const theme = coverTheme(game);
  const style = {
    "--cover-from": theme.from,
    "--cover-via": theme.via,
    "--cover-to": theme.to,
    "--cover-glow": theme.glow,
  } as CSSProperties;

  return (
    <div className="cover" style={style} aria-hidden="true">
      <span className="cover__glow" />
      <span className="cover__dots" />
      <span className="cover__stripe cover__stripe--a" />
      <span className="cover__stripe cover__stripe--b" />
      <span className="cover__ring cover__ring--a" />
      <span className="cover__ring cover__ring--b" />
      <span className="cover__mono">{theme.monogram}</span>
    </div>
  );
}

function RemoteArtwork({ src, game, eager = false }: { src: string; game: ArtworkGame; eager?: boolean }) {
  const [failed, setFailed] = useState(false);
  if (failed) {
    return <GeneratedCover game={game} />;
  }
  return (
    <img
      className="cover__img"
      src={src}
      alt=""
      loading={eager ? "eager" : "lazy"}
      decoding="async"
      draggable={false}
      referrerPolicy="no-referrer"
      onError={() => setFailed(true)}
    />
  );
}

/** Full-bleed background art for the selected game (falls back to local cover). */
export function GameBackdrop({ game }: { game: ArtworkGame }) {
  const src = resolveArtworkUrl(game.artwork_url);
  return (
    <div className="stage__art" key={src ?? game.game_id}>
      {src ? <RemoteArtwork key={src} src={src} game={game} eager /> : <GeneratedCover game={game} />}
    </div>
  );
}

/** Square thumbnail cover used in the game rail. */
export function GameThumb({ game }: { game: ArtworkGame }) {
  const src = resolveArtworkUrl(game.artwork_url);
  return (
    <div className="game-thumb">
      {src ? <RemoteArtwork key={src} src={src} game={game} /> : <GeneratedCover game={game} />}
    </div>
  );
}
