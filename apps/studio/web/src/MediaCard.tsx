import { useState } from "react";
import { Camera, Images } from "lucide-react";
import { ImageLightbox } from "./components/ImageLightbox";
import { videoPreviewSrc, type MediaCardModel, type MediaTileImage } from "./media-card.mjs";
import { cn } from "cn";
import { TimelineRow } from "./components/TimelineRail";
import { HtmlFrame } from "./components/HtmlFrame";
import { PrototypeShareControl } from "./components/PrototypeShareControl";

/** The live views a card's label names by caption: all of them, or only the first of more than two. */
function namedViews(tiles: MediaTileImage[]) {
  const views = tiles.filter(tile => tile.kind === "html");
  return views.length > 2 ? views.slice(0, 1) : views;
}

/** "2 images, 1 video and “Callback timings”": a live view (a chart, table or prototype) is named by its caption,
 * never by its format. */
function countLabel(tiles: MediaTileImage[]) {
  const videos = tiles.filter(tile => tile.kind === "video").length;
  const views = tiles.filter(tile => tile.kind === "html").length;
  const images = tiles.length - videos - views;
  const part = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;
  const named = namedViews(tiles).map(tile => `“${tile.name}”`);
  if (views > named.length) named.push(`${views - 1} more`);
  const parts = [images && part(images, "image"), videos && part(videos, "video"), ...named].filter(Boolean);
  return parts.length > 1 ? `${parts.slice(0, -1).join(", ")} and ${parts.at(-1)}` : parts.join("");
}

/** An item on a line of its own: a video plays in place, a chart, table or prototype runs in place. */
const ownLine = (tile: MediaTileImage) => tile.kind === "video" || tile.kind === "html";

/** A video in place: shows its uploaded poster, or seeks to the first frame (`#t=0.001`) with `preload="metadata"`
 * so browsers display a preview before playback. */
function VideoTile({ tile }: { tile: MediaTileImage }) {
  return <video className={cn(FRAME, "h-auto max-h-100")} src={videoPreviewSrc(tile.src, tile.poster)} poster={tile.poster} controls preload="metadata" playsInline
    aria-label={tile.name} />;
}

/** A tile's frame: the capture edge to edge in a hairline border. */
const FRAME = "block w-full overflow-hidden rounded-md border bg-muted p-0 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-stroke-strong";

/** A thread's media as one row on the timeline rail: who shared what, then the images as thumbnails in a row that
 * wraps (an HTML page runs in place, full width, on its own line), each at one height in its own proportions, in a tile wide enough for its caption on one line (smaller on a phone, so two sit side by side) (in full on hover). An image opens
 * full size, and the viewer moves through the card's images; a video plays in place, on its own line. A
 * walkthrough's card says "Walkthrough"; a message's own media (`bare`) show without a heading. */
export function MediaCard({ card, bare = false }: { card: MediaCardModel; bare?: boolean }) {
  const [open, setOpen] = useState<MediaTileImage | null>(null);
  const tiles = card.rows.flat();
  const label = card.label ?? `${card.by ?? "Someone"} shared ${countLabel(tiles)}`;
  const Icon = card.label ? Camera : Images;
  const inLabel = bare || card.label ? [] : namedViews(tiles);
  const images = tiles.filter(tile => tile.kind === "image");
  const runs: MediaTileImage[][] = [];
  for (const tile of tiles) {
    const last = runs.at(-1);
    if (!ownLine(tile) && last && !ownLine(last[0])) last.push(tile);
    else runs.push([tile]);
  }
  const rows = runs.map(run => run[0].kind === "html"
    ? <figure key={run[0].key} className="m-0 flex min-w-0 flex-col gap-1.5">
      <HtmlFrame src={run[0].src} title={run[0].name} onExpand={() => setOpen(run[0])} />
      {(!inLabel.includes(run[0]) || run[0].shareable) && <div className="flex items-center justify-between gap-2">
        {!inLabel.includes(run[0]) && <figcaption className="min-w-0 text-xs text-secondary-foreground wrap-anywhere" dir="auto">
          {run[0].name}
        </figcaption>}
        {run[0].shareable && <div className="ml-auto shrink-0">
          <PrototypeShareControl mediaId={run[0].key} caption={run[0].name} />
        </div>}
      </div>}
    </figure>
    : run[0].kind === "video"
    ? <div key={run[0].key} className="grid grid-cols-[minmax(0,43rem)]">
      <figure className="m-0 flex min-w-0 flex-col gap-1.5">
        <VideoTile tile={run[0]} />
        <figcaption className="text-xs text-secondary-foreground wrap-anywhere" dir="auto">{run[0].name}</figcaption>
      </figure>
    </div>
    : <div key={run[0].key} className="flex flex-wrap items-start gap-3">
      {run.map(tile => (
        <figure key={tile.key} className="m-0 grid min-w-32 gap-1.5 sm:min-w-40">
          <button type="button" className={cn(FRAME, "cursor-zoom-in hover:border-stroke-hover")} aria-label={`Open ${tile.name}`} onClick={() => setOpen(tile)}>
            <img className="mx-auto block h-20 w-auto max-w-40 object-contain sm:h-28 sm:max-w-64"
              width={tile.width} height={tile.height} src={tile.src} alt={tile.name} loading="lazy" />
          </button>
          <figcaption className="w-0 min-w-full truncate text-xs text-secondary-foreground" dir="auto" title={tile.name}>{tile.name}</figcaption>
        </figure>
      ))}
    </div>);
  const lightbox = <ImageLightbox image={open} images={images} onChange={setOpen} onClose={() => setOpen(null)} />;
  if (bare) return <div className="media-card mt-2 grid gap-3" data-media-card={card.key}>{rows}{lightbox}</div>;
  return (
    <TimelineRow icon={<Icon aria-hidden="true" />} className="media-card" data-media-card={card.key}>
      <span className="wrap-anywhere">{label}</span>
      <div className="grid gap-3 pt-1">{rows}</div>
      {lightbox}
    </TimelineRow>
  );
}
