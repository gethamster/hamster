import { useCallback, useEffect, useLayoutEffect, useRef, useState, type PointerEvent, type ReactNode } from "react";
import { Hand, Maximize, Minus, Plus } from "lucide-react";
import { Button } from "@/components/ui/button";

const DEFAULT_ZOOM = 0.8;

/** A focused artboard with shared pan, zoom and fit behavior. */
export function ArtboardCanvas({ artboardId, label = "Journey canvas", toolbar, children }: {
  artboardId: string;
  label?: string;
  toolbar?: ReactNode;
  children: ReactNode;
}) {
  const viewport = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLDivElement>(null);
  const stage = useRef<HTMLDivElement>(null);
  const drag = useRef<{ x: number; y: number; left: number; top: number } | null>(null);
  const [zoom, setZoom] = useState(DEFAULT_ZOOM);
  const zoomValue = useRef(DEFAULT_ZOOM);
  const pendingPosition = useRef<(() => void) | null>(null);
  const fitIntent = useRef(false);
  const applyZoom = useCallback((next: number, position: () => void) => {
    if (next === zoomValue.current) {
      if (stage.current && canvas.current) {
        stage.current.style.width = `${canvas.current.offsetWidth * next}px`;
        stage.current.style.height = `${canvas.current.offsetHeight * next}px`;
      }
      position();
      return;
    }
    pendingPosition.current = position;
    zoomValue.current = next;
    setZoom(next);
  }, []);
  const sizeStage = useCallback(() => {
    if (stage.current && canvas.current) {
      stage.current.style.width = `${canvas.current.offsetWidth * zoomValue.current}px`;
      stage.current.style.height = `${canvas.current.offsetHeight * zoomValue.current}px`;
    }
  }, []);
  const fit = useCallback(() => {
    const element = viewport.current;
    const board = canvas.current?.querySelector<HTMLElement>(".journey-artboard");
    if (!element || !board) return;
    fitIntent.current = true;
    const next = Math.min(1, (element.clientWidth - 64) / board.offsetWidth, (element.clientHeight - 64) / board.offsetHeight);
    applyZoom(next, () => element.scrollTo({
      left: Math.max(0, (board.offsetLeft + board.offsetWidth / 2) * next - element.clientWidth / 2),
      top: Math.max(0, (board.offsetTop + board.offsetHeight / 2) * next - element.clientHeight / 2),
    }));
  }, [applyZoom]);
  useLayoutEffect(() => {
    sizeStage();
    pendingPosition.current?.();
    pendingPosition.current = null;
  }, [zoom, sizeStage]);
  useLayoutEffect(() => {
    const element = canvas.current;
    const container = viewport.current;
    if (!element || !container) return;
    const observer = new ResizeObserver(() => {
      if (fitIntent.current) fit();
      else sizeStage();
    });
    observer.observe(element);
    observer.observe(container);
    return () => observer.disconnect();
  }, [fit, sizeStage]);
  const [pan, setPan] = useState(true);
  const [dragging, setDragging] = useState(false);
  const zoomTo = useCallback((value: number, point?: { x: number; y: number }) => {
    fitIntent.current = false;
    const next = Math.max(0.1, Math.min(4, value));
    const current = zoomValue.current;
    const element = viewport.current;
    if (element && canvas.current) {
      const x = point?.x ?? element.clientWidth / 2;
      const y = point?.y ?? element.clientHeight / 2;
      const inset = parseFloat(getComputedStyle(canvas.current).paddingTop) * current;
      const left = (element.scrollLeft + x) / current;
      const top = (element.scrollTop + y - inset) / current;
      applyZoom(next, () => element.scrollTo(left * next - x, top * next + inset - y));
    }
  }, [applyZoom]);
  useEffect(() => {
    const element = viewport.current;
    if (!element) return;
    let frame = 0;
    let delta = 0;
    let point = { x: 0, y: 0 };
    const wheel = (event: WheelEvent) => {
      fitIntent.current = false;
      if (!event.ctrlKey && !event.metaKey) return;
      event.preventDefault();
      const bounds = element.getBoundingClientRect();
      point = { x: event.clientX - bounds.left, y: event.clientY - bounds.top };
      delta += event.deltaY;
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        zoomTo(zoomValue.current * Math.exp(-delta * 0.01), point);
        delta = 0;
      });
    };
    element.addEventListener("wheel", wheel, { passive: false });
    return () => { element.removeEventListener("wheel", wheel); cancelAnimationFrame(frame); };
  }, [zoomTo]);
  useLayoutEffect(() => {
    fitIntent.current = false;
    applyZoom(DEFAULT_ZOOM, () => {
      const element = viewport.current;
      if (element && canvas.current) {
        const inset = parseFloat(getComputedStyle(canvas.current).paddingTop) * DEFAULT_ZOOM;
        element.scrollTo(0, Math.max(0, inset - 32));
      }
    });
  }, [artboardId, applyZoom]);
  const startPan = (event: PointerEvent<HTMLDivElement>) => {
    if ((!pan && event.button !== 1) || (event.button !== 0 && event.button !== 1) || !viewport.current) return;
    if (event.button === 0 && (event.target as HTMLElement).closest("button, a, input, textarea, select, summary")) return;
    event.preventDefault();
    fitIntent.current = false;
    drag.current = { x: event.clientX, y: event.clientY, left: viewport.current.scrollLeft, top: viewport.current.scrollTop };
    event.currentTarget.setPointerCapture(event.pointerId);
    setDragging(true);
  };
  return <div className="journey-canvas-workspace">
    <div className="journey-floating-controls">
      {toolbar && <>{toolbar}<span className="journey-control-divider" /></>}
      <div className="journey-canvas-controls" role="group" aria-label="Canvas controls">
        <Button variant={pan ? "secondary" : "ghost"} size="icon" aria-label="Pan canvas" aria-pressed={pan} onClick={() => setPan(!pan)}><Hand /></Button>
        <span className="journey-control-divider" />
        <Button variant="ghost" size="icon" aria-label="Zoom out" disabled={zoom <= 0.1} onClick={() => zoomTo(zoom - 0.1)}><Minus /></Button>
        <Button variant="ghost" size="sm" aria-label="Reset zoom" onClick={() => zoomTo(DEFAULT_ZOOM)}>{Math.round(zoom * 100)}%</Button>
        <Button variant="ghost" size="icon" aria-label="Zoom in" disabled={zoom >= 4} onClick={() => zoomTo(zoom + 0.1)}><Plus /></Button>
        <Button variant="ghost" size="icon" aria-label="Fit journey" onClick={() => fit()}><Maximize /></Button>
      </div>
    </div>
    <div className="journey-canvas-body">
    <div ref={viewport} className="journey-canvas-viewport" role="region" aria-label={label} tabIndex={0} data-pan={pan || undefined} data-dragging={dragging || undefined}
      onKeyDown={event => {
        if (!event.defaultPrevented && (event.key.startsWith("Arrow") || event.key.startsWith("Page") || event.key === "Home" || event.key === "End" || event.key === " ")) fitIntent.current = false;
      }}
      onPointerDown={startPan} onPointerMove={event => {
        if (drag.current && viewport.current) viewport.current.scrollTo(drag.current.left - event.clientX + drag.current.x, drag.current.top - event.clientY + drag.current.y);
      }} onPointerUp={() => { drag.current = null; setDragging(false); }} onPointerCancel={() => { drag.current = null; setDragging(false); }} onLostPointerCapture={() => { drag.current = null; setDragging(false); }}>
      <div ref={stage} className="journey-canvas-stage">
      <div ref={canvas} className="journey-canvas" style={{ transform: `scale(${zoom})`, paddingBlock: `calc(50dvh / ${zoom})` }}>
        {children}
      </div>
      </div>
    </div>
    </div>
  </div>;
}
