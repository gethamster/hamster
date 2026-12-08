import { useEffect, useRef, useState } from "react";
import { FOLDED_HEIGHT, leftItsPage, pageHeight, START_HEIGHT } from "../html-frame.mjs";
import { cn } from "cn";
import { Button } from "@/components/ui/button";
import { PRODUCT_NAME } from "../product-name.mjs";

/** Studio's theme now: the page follows it through `?theme=` (browsers do not pass it into the frame's
 * `prefers-color-scheme`). */
function useStudioTheme() {
  const read = () => (document.documentElement.classList.contains("dark") ? "dark" : "light");
  const [theme, setTheme] = useState(read);
  useEffect(() => {
    const observer = new MutationObserver(() => setTheme(read()));
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ["class"] });
    return () => observer.disconnect();
  }, []);
  return theme;
}

/** How far outside the screen a frame starts loading, so it is ready as it scrolls in. */
const AHEAD = "200px 0px";

/**
 * An HTML item running inline (decision 8ca7f39e): Studio's shell for it in a sandboxed frame with its own opaque
 * origin, never Studio's. It loads only while it is on screen and the tab is shown, so a page off screen does not
 * keep running; it is sized from the one message Studio takes from it (its height, capped); and when the page moves
 * its frame to another address (a second load), the frame is removed for good, with a link to open the item in a
 * tab. `allow-same-origin` is never added. Studio's theme reaches the page as `data-theme` on its root. A page taller
 * than FOLDED_HEIGHT shows that much, with Show more and Show less; the page keeps its full height and is clipped, so it
 * never scrolls inside its frame.
 */
export function HtmlFrame({ src, title, className }: { src: string; title: string; className?: string }) {
  const box = useRef<HTMLDivElement>(null);
  const frame = useRef<HTMLIFrameElement>(null);
  const loads = useRef(0);
  const [onScreen, setOnScreen] = useState(false);
  const [shown, setShown] = useState(() => document.visibilityState !== "hidden");
  const [height, setHeight] = useState(START_HEIGHT);
  const [stopped, setStopped] = useState(false);
  const [open, setOpen] = useState(false);
  const long = !stopped && height > FOLDED_HEIGHT;
  const running = onScreen && shown && !stopped;
  const theme = useStudioTheme();
  const themed = `${src}${src.includes("?") ? "&" : "?"}theme=${theme}`;

  useEffect(() => {
    const element = box.current;
    if (!element) return;
    const observer = new IntersectionObserver(entries => setOnScreen(entries.some(entry => entry.isIntersecting)), { rootMargin: AHEAD });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    const changed = () => setShown(document.visibilityState !== "hidden");
    document.addEventListener("visibilitychange", changed);
    return () => document.removeEventListener("visibilitychange", changed);
  }, []);

  // A theme change mounts a new frame (keyed by theme), so its loads count again from zero.
  useEffect(() => {
    if (!running) return;
    loads.current = 0;
    const message = (event: MessageEvent) => {
      const next = pageHeight(event, frame.current?.contentWindow ?? null);
      if (next !== null) setHeight(next);
    };
    window.addEventListener("message", message);
    return () => window.removeEventListener("message", message);
  }, [running, theme]);

  return <div className="flex min-w-0 flex-col gap-1.5"><div ref={box} data-html-frame={stopped ? "stopped" : running ? "running" : "paused"}
    className={cn("html-frame w-full overflow-hidden rounded-md border bg-background", className)}
    style={stopped ? undefined : { height: long && !open ? FOLDED_HEIGHT : height }}>
    {running && <iframe key={theme} ref={frame} src={themed} title={title} sandbox="allow-scripts" referrerPolicy="no-referrer"
      className="block w-full border-0" style={{ height }}
      onLoad={() => {
        loads.current += 1;
        if (leftItsPage(loads.current)) setStopped(true);
      }} />}
    {stopped && <p className="m-0 p-3 text-sm text-muted-foreground" role="status">
      “{title}” tried to open another address, so {PRODUCT_NAME} stopped it.{" "}
      <a className="underline" href={src} target="_blank" rel="noopener noreferrer">Open in full</a>
    </p>}
  </div>
  {long && <Button type="button" variant="link" size="xs" className="html-frame-toggle h-auto self-start px-0 text-muted-foreground"
    aria-expanded={open} onClick={() => setOpen(!open)}>{open ? "Show less" : "Show more"}</Button>}
  </div>;
}
