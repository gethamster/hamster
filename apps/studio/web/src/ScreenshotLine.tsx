import { useState } from "react";
import { Camera } from "lucide-react";
import { ImageLightbox } from "./components/ImageLightbox";
import type { ScreenshotImage, ScreenshotPair } from "./screenshot-line.mjs";
import "./screenshot-line.css";

/** One timeline card with a generation's Before | After screenshots; each opens full size. */
export function ScreenshotLine({ pair }: { pair: ScreenshotPair }) {
  const [open, setOpen] = useState<ScreenshotImage | null>(null);
  return (
    <div className="screenshot-line">
      <div className="screenshot-line-head">
        <Camera size={16} aria-hidden="true" />
        <span className="screenshot-line-label">Screenshots</span>
      </div>
      <div className="screenshot-line-images">
        {[pair.before, pair.after].map((image, index) => (
          <figure key={index}>
            {image
              ? <button type="button" aria-label={`Open ${image.name}`} onClick={() => setOpen(image)}>
                <img src={image.src} alt={image.name} loading="lazy" />
              </button>
              : <span className="screenshot-line-missing">Not taken</span>}
            <figcaption>{index === 0 ? "Before" : "After"}</figcaption>
          </figure>
        ))}
      </div>
      <ImageLightbox image={open} onClose={() => setOpen(null)} />
    </div>
  );
}
