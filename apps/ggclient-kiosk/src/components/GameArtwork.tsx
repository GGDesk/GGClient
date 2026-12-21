import { useState, type CSSProperties } from "react";
import { coverTheme, resolveArtworkUrl } from "../lib/artwork";
import type { Game } from "../lib/types";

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

function RemoteArtwork({ src, game }: { src: string; game: Game }) {
  const [failed, setFailed] = useState(false);
  if (failed) {
    return <GeneratedCover game={game} />;
  }
  return (
    <img
      className="cover__img"
      src={src}
      alt=""
      loading="lazy"
      decoding="async"
      draggable={false}
      referrerPolicy="no-referrer"
      onError={() => setFailed(true)}
    />
  );
}

export function GameArtwork({ game, index }: { game: Game; index: number }) {
  const src = resolveArtworkUrl(game.artwork_url);
  return (
    <div className="game-art">
      {src ? <RemoteArtwork key={src} src={src} game={game} /> : <GeneratedCover game={game} />}
      <span className="game-art__shade" aria-hidden="true" />
      <span className="game-art__index" aria-hidden="true">
        {String(index + 1).padStart(2, "0")}
      </span>
    </div>
  );
}
