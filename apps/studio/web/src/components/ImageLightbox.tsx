import { useEffect, useRef, useState } from "react";
import { Dialog } from "@base-ui/react/dialog";
import { ChevronLeft, ChevronRight, Download, ExternalLink, X } from "lucide-react";
import { cn } from "cn";
import { Button, buttonVariants } from "@/components/ui/button";
import { leftItsPage, pageHeight } from "../html-frame.mjs";
import { PRODUCT_NAME } from "../product-name.mjs";
import "./message-attachments.css";

type LightboxImage = { src: string; name: string; kind?: string };

/** Studio's theme now: HTML frames follow it through `?theme=` (browsers do not pass it into the frame's
 * `prefers-color-scheme`). */
export function useStudioTheme() {
  const read = () => (document.documentElement.classList.contains("dark") ? "dark" : "light");
  const [theme, setTheme] = useState(read);
  useEffect(() => {
    const observer = new MutationObserver(() => setTheme(read()));
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
    return () => observer.disconnect();
  }, []);
  return theme;
}

/** An HTML media item inside the shared lightbox, under the same opaque-origin sandbox and second-load rules as
 * inline `HtmlFrame` (decision 8ca7f39e). Mounted only while the modal is open, so closed cards make no extra
 * requests. */
function HtmlLightboxFrame({ src, title }: { src: string; title: string }) {
  const frame = useRef<HTMLIFrameElement>(null);
  const loads = useRef(0);
  const [shown, setShown] = useState(() => document.visibilityState !== "hidden");
  const [height, setHeight] = useState<number | null>(null);
  const [stopped, setStopped] = useState(false);
  const theme = useStudioTheme();
  const themed = `${src}${src.includes("?") ? "&" : "?"}theme=${theme}`;

  useEffect(() => {
    const changed = () => setShown(document.visibilityState !== "hidden");
    document.addEventListener("visibilitychange", changed);
    return () => document.removeEventListener("visibilitychange", changed);
  }, []);

  useEffect(() => {
    setStopped(false);
    setHeight(null);
  }, [src]);

  const running = shown && !stopped;
  useEffect(() => {
    if (!running) return;
    loads.current = 0;
    const message = (event: MessageEvent) => {
      const next = pageHeight(event, frame.current?.contentWindow ?? null);
      if (next !== null) setHeight(next);
    };
    window.addEventListener("message", message);
    return () => window.removeEventListener("message", message);
  }, [running, src, theme]);

  return <div data-html-modal-frame={stopped ? "stopped" : running ? "running" : "paused"}
    className="min-h-0 flex-1 overflow-auto rounded-lg border bg-background shadow-lg">
    {running && <iframe key={`${src}:${theme}`} ref={frame} src={themed} title={title} sandbox="allow-scripts" referrerPolicy="no-referrer"
      className="block w-full border-0 bg-background" style={height === null ? { height: "100%" } : { height, minHeight: "100%" }}
      onLoad={() => {
        loads.current += 1;
        if (leftItsPage(loads.current)) setStopped(true);
      }} />}
    {stopped && <p className="m-0 p-4 text-sm text-muted-foreground" role="status">
      “{title}” tried to open another address, so {PRODUCT_NAME} stopped it.{" "}
      <a className="underline" href={src} target="_blank" rel="noopener noreferrer">Open in new tab</a>
    </p>}
  </div>;
}

/** A video in the viewer: plays from its start with the browser's controls, or offers the file when it can't. */
function LightboxVideo({ src, name }: { src: string; name: string }) {
  const [failed, setFailed] = useState(false);
  if (failed) return <div role="alert" className="flex w-[90vw] max-w-md flex-col items-start gap-3 rounded-lg border bg-background p-6 text-sm text-foreground">
    <p className="m-0">This video can’t play here. Download it to watch it on your device.</p>
    <a href={src} download={name} className={cn(buttonVariants({ variant: "outline", size: "sm" }), "gap-1.5")}>
      <Download size={14} aria-hidden="true" />Download video
    </a>
  </div>;
  // The space above keeps the close button off the browser's own controls.
  return <div className="pt-12">
    <video className="block max-h-[70vh] max-w-[90vw] rounded-lg bg-muted" src={src} controls autoPlay playsInline aria-label={name}
      onError={() => setFailed(true)}
      // Some browsers play only the sound of a format they can't show.
      onLoadedMetadata={event => { if (!event.currentTarget.videoWidth) setFailed(true); }} />
  </div>;
}

/** One image, video or HTML media item near full size with its caption, after v1's media lightbox; a click on the
 * scrim or Escape closes it. With `images` and `onChange`, Previous and Next (the arrow keys, or a swipe on an image)
 * move through the set, wrapping at either end. */
export function ImageLightbox<T extends LightboxImage>({ image, images = [], onChange, onClose }: {
  image: T | null; images?: T[]; onChange?: (image: T) => void; onClose: () => void;
}) {
  const swipeFrom = useRef<number | null>(null);
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const isHtml = image?.kind === "html";
  const isVideo = image?.kind === "video";
  const noun = images.some(item => item.kind === "video") ? "item" : "image";
  const index = image && !isHtml ? images.findIndex(item => item.src === image.src) : -1;
  const step = onChange && index >= 0 && images.length > 1
    ? (by: number) => onChange(images[(index + by + images.length) % images.length])
    : null;
  return <Dialog.Root open={!!image} onOpenChange={value => { if (!value) onClose(); }}>
    <Dialog.Portal>
      <Dialog.Backdrop className="attachment-lightbox-backdrop" />
      <Dialog.Popup initialFocus={closeButtonRef} className={cn("attachment-lightbox flex flex-col gap-2", isHtml && "h-[90dvh] w-[94vw] max-w-7xl sm:h-[88vh] sm:w-[92vw]")}
        aria-label={image?.name}
        onKeyDown={event => {
          // In a focused video the arrow keys move through the video.
          if (!step || event.target instanceof HTMLVideoElement) return;
          if (event.key === "ArrowLeft") step(-1);
          if (event.key === "ArrowRight") step(1);
        }}>
        {image && (isHtml
          ? <HtmlLightboxFrame src={image.src} title={image.name} />
          : isVideo ? <LightboxVideo key={image.src} src={image.src} name={image.name} />
          : <img className="touch-pan-y touch-pinch-zoom" src={image.src} alt={image.name}
            onPointerDown={event => { swipeFrom.current = event.pointerType === "touch" ? event.clientX : null; }}
            onPointerUp={event => {
              const moved = swipeFrom.current === null ? 0 : event.clientX - swipeFrom.current;
              swipeFrom.current = null;
              if (step && Math.abs(moved) > 40) step(moved < 0 ? 1 : -1);
            }} />)}
        {image && <div className="flex w-0 min-w-full items-center gap-1 rounded-md border bg-background py-1 pr-1 pl-3 text-sm text-foreground">
          <span className="min-w-0 flex-1 py-1 wrap-anywhere" dir="auto">{image.name}</span>
          {isHtml && <a href={image.src} target="_blank" rel="noopener noreferrer"
            className={cn(buttonVariants({ variant: "ghost", size: "sm" }), "shrink-0 gap-1.5 text-xs text-muted-foreground hover:text-foreground")}>
            <ExternalLink size={14} aria-hidden="true" />Open in new tab
          </a>}
          {step && <>
            <Button variant="ghost" size="icon-sm" aria-label={`Previous ${noun}`} onClick={() => step(-1)}><ChevronLeft aria-hidden="true" /></Button>
            <span className="shrink-0 text-xs text-secondary-foreground tabular-nums">{index + 1} of {images.length}</span>
            <Button variant="ghost" size="icon-sm" aria-label={`Next ${noun}`} onClick={() => step(1)}><ChevronRight aria-hidden="true" /></Button>
          </>}
        </div>}
        <Dialog.Close ref={closeButtonRef} render={<Button variant="ghost" size="icon" className="attachment-lightbox-close" />} aria-label={isHtml ? "Close preview" : isVideo ? "Close video" : "Close image"}>
          <X size={20} aria-hidden="true" />
        </Dialog.Close>
      </Dialog.Popup>
    </Dialog.Portal>
  </Dialog.Root>;
}
