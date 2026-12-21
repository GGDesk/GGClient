import { BrandMark } from "./icons";
import { Spinner } from "./Spinner";

export function BootScreen() {
  return (
    <div className="boot-screen" role="status" aria-live="polite">
      <div className="boot-screen__inner">
        <BrandMark className="boot-screen__mark" />
        <span className="boot-screen__text">
          <Spinner className="boot-screen__spinner" />
          Preparing your station…
        </span>
      </div>
    </div>
  );
}
