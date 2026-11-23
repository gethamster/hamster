import { useState } from "react";
import { Camera, Images, Play } from "lucide-react";
import { ImageLightbox } from "./components/ImageLightbox";
import type { MediaCardModel, MediaTileImage } from "./media-card.mjs";
import "./timeline-card.css";
import "./media-card.css";

/** "2 images and 1 video". */
function countLabel(rows: MediaTileImage[][]) {
  const tiles = rows.flat();
  const videos = tiles.filter(tile => tile.kind === "video").length;
  const images = tiles.length - videos;
  const part = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;
  return [images && part(images, "image"), videos && part(videos, "video")].filter(Boolean).join(" and ");
}

/** A video in place: with a poster it shows the still and its controls; without one a play tile stands in until it
 * is started, so no browser shows an empty frame. */
function VideoTile({ tile }: { tile: MediaTileImage }) {
  const [started, setStarted] = useState(false);
  if (!tile.poster && !started) {
    return <button type="button" className="media-card-play" aria-label={`Play ${tile.name}`} onClick={() => setStarted(true)}>
      <Play size={28} aria-hidden="true" />
    </button>;
  }
  return <video src={tile.src} poster={tile.poster} controls preload="metadata" autoPlay={started} playsInline
    aria-label={tile.name} />;
}

/** One timeline card of a thread's media: images and videos in order, each captioned, a Before / After pair side by
 * side. An image opens full size; a video plays in place. A walkthrough's card says "Walkthrough"; a message's own
 * media (`bare`) show without a heading. */
export function MediaCard({ card, bare = false }: { card: MediaCardModel; bare?: boolean }) {
  const [open, setOpen] = useState<MediaTileImage | null>(null);
  const label = card.label ?? `${card.by ?? "Someone"} shared ${countLabel(card.rows)}`;
  const Icon = card.label ? Camera : Images;
  return (
    <div className={`timeline-card media-card${bare ? " media-card-bare" : ""}`} data-media-card={card.key}>
      {!bare && <div className="media-card-head">
        <Icon size={16} aria-hidden="true" className="timeline-card-icon" />
        <span className="timeline-card-label">{label}</span>
      </div>}
      {card.rows.map(row => (
        <div key={row[0].key} className="media-card-row" data-pair={row.length > 1 || undefined}>
          {row.map(tile => (
            <figure key={tile.key}>
              {tile.kind === "video"
                ? <VideoTile tile={tile} />
                : <button type="button" aria-label={`Open ${tile.name}`} onClick={() => setOpen(tile)}>
                  <img src={tile.src} alt={tile.name} loading="lazy" />
                </button>}
              <figcaption dir="auto">{tile.name}</figcaption>
            </figure>
          ))}
        </div>
      ))}
      <ImageLightbox image={open} onClose={() => setOpen(null)} />
    </div>
  );
}
