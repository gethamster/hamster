import { useState } from "react";
import { Camera, Images, Play } from "lucide-react";
import { ImageLightbox } from "./components/ImageLightbox";
import type { MediaCardModel, MediaTileImage } from "./media-card.mjs";
import { cn } from "cn";
import { Card, CardContent, CardHeader, CardTitle } from "@/components/ui/card";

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
    return <button type="button" className={cn(FRAME, "grid aspect-video cursor-pointer place-items-center text-secondary-foreground hover:text-foreground")}
      aria-label={`Play ${tile.name}`} onClick={() => setStarted(true)}>
      <Play className="size-7" aria-hidden="true" />
    </button>;
  }
  return <video className={cn(FRAME, "h-auto max-h-100")} src={tile.src} poster={tile.poster} controls preload="metadata" autoPlay={started} playsInline
    aria-label={tile.name} />;
}

/** A tile's frame: the capture edge to edge in a hairline border. */
const FRAME = "block w-full overflow-hidden rounded-md border bg-muted p-0 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong";

/** One timeline card of a thread's media: images and videos in order, each captioned, a Before / After pair side by
 * side. An image opens full size; a video plays in place. A walkthrough's card says "Walkthrough"; a message's own
 * media (`bare`) show without a heading. */
export function MediaCard({ card, bare = false }: { card: MediaCardModel; bare?: boolean }) {
  const [open, setOpen] = useState<MediaTileImage | null>(null);
  const label = card.label ?? `${card.by ?? "Someone"} shared ${countLabel(card.rows)}`;
  const Icon = card.label ? Camera : Images;
  const rows = card.rows.map(row => (
    <div key={row[0].key} className={cn("grid items-start gap-3", row.length > 1 ? "grid-cols-2 sm:grid-cols-[repeat(2,minmax(0,20rem))]" : "grid-cols-[minmax(0,43rem)]")}
      data-pair={row.length > 1 || undefined}>
      {row.map(tile => (
        <figure key={tile.key} className="m-0 flex min-w-0 flex-col gap-1.5">
          {tile.kind === "video"
            ? <VideoTile tile={tile} />
            : <button type="button" className={cn(FRAME, "cursor-zoom-in")} aria-label={`Open ${tile.name}`} onClick={() => setOpen(tile)}>
              <img className="block h-auto max-h-100 w-full object-cover object-top" src={tile.src} alt={tile.name} loading="lazy" />
            </button>}
          <figcaption className="text-xs text-secondary-foreground wrap-anywhere" dir="auto">{tile.name}</figcaption>
        </figure>
      ))}
    </div>
  ));
  const lightbox = <ImageLightbox image={open} onClose={() => setOpen(null)} />;
  if (bare) return <div className="media-card mt-2 grid gap-3" data-media-card={card.key}>{rows}{lightbox}</div>;
  return (
    <Card size="sm" className="media-card my-4 bg-surface-panel text-xs shadow-none ring-border" data-media-card={card.key}>
      <CardHeader>
        <CardTitle className="flex items-center gap-2 text-xs font-normal">
          <Icon aria-hidden="true" className="size-4 shrink-0 text-secondary-foreground" />
          <span className="min-w-0 wrap-anywhere">{label}</span>
        </CardTitle>
      </CardHeader>
      <CardContent className="grid gap-3">{rows}</CardContent>
      {lightbox}
    </Card>
  );
}
