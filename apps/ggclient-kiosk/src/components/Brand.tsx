import { BrandMark } from "./icons";

interface BrandProps {
  tone?: "default" | "login";
  compact?: boolean;
}

export function Brand({ tone = "default", compact = false }: BrandProps) {
  return (
    <div className={`brand brand--${tone}${compact ? " brand--compact" : ""}`} role="img" aria-label="GGDesk Kiosk">
      <span className="brand__visual" aria-hidden="true">
        <BrandMark className="brand__mark" />
        <span className="brand__name">
          <span className="brand__gg">GG</span>
          <span className="brand__desk">Desk</span>
        </span>
        <span className="brand__kiosk">Kiosk</span>
      </span>
    </div>
  );
}
