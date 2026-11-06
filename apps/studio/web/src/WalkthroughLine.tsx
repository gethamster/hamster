import { useState } from "react";
import { Camera } from "lucide-react";
import { ImageLightbox } from "./components/ImageLightbox";
import type { Walkthrough, WalkthroughImage } from "./walkthrough-line.mjs";
import "./timeline-card.css";
import "./walkthrough-line.css";

/** One timeline card with a generation's walkthrough: its images in order, each captioned, a Before / After pair side
 * by side; each opens full size. */
export function WalkthroughLine({ walkthrough }: { walkthrough: Walkthrough }) {
  const [open, setOpen] = useState<WalkthroughImage | null>(null);
  return (
    <div className="timeline-card walkthrough-line">
      <div className="walkthrough-line-head">
        <Camera size={16} aria-hidden="true" className="timeline-card-icon" />
        <span className="timeline-card-label">Walkthrough</span>
      </div>
      {walkthrough.rows.map(row => (
        <div key={row[0].index} className="walkthrough-line-row" data-pair={row.length > 1 || undefined}>
          {row.map(image => (
            <figure key={image.index}>
              <button type="button" aria-label={`Open ${image.name}`} onClick={() => setOpen(image)}>
                <img src={image.src} alt={image.name} loading="lazy" />
              </button>
              <figcaption dir="auto">{image.name}</figcaption>
            </figure>
          ))}
        </div>
      ))}
      <ImageLightbox image={open} onClose={() => setOpen(null)} />
    </div>
  );
}
