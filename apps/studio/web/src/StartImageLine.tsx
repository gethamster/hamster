import type { StartImage } from "./start-image.mjs";
import "./lifecycle-panel.css";

/** One timeline line naming the image a thread sandbox started from; the exact image is its title. */
export function StartImageLine({ line, start }: { line: string; start: StartImage }) {
  return <p className="start-image-line" title={start.image}>{line}</p>;
}
