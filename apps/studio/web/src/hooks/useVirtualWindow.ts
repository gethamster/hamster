import { useEffect, useState, type RefObject } from "react";
import { computeVirtualWindow } from "../virtual-window.mjs";

export type VirtualWindow = {
  virtualized: boolean;
  start: number;
  end: number;
  topPad: number;
  bottomPad: number;
};

function findScrollParent(element: HTMLElement | null): HTMLElement | Window {
  let node: HTMLElement | null = element;
  while (node) {
    const style = window.getComputedStyle(node);
    const overflowY = style.overflowY;
    if ((overflowY === "auto" || overflowY === "scroll" || overflowY === "overlay") && node.clientHeight > 0) {
      return node;
    }
    node = node.parentElement;
  }
  return window;
}

/**
 * Lightweight zero-dependency windowing hook for large tables, diff views, and span waterfalls.
 * Activates only when `count > threshold`, preserving exact native DOM for small lists.
 */
export function useVirtualWindow({
  count,
  threshold,
  estimateRowHeight,
  overscan = 12,
  containerRef,
}: {
  count: number;
  threshold: number;
  estimateRowHeight: number;
  overscan?: number;
  containerRef: RefObject<HTMLElement | null>;
}): VirtualWindow {
  const active = count > threshold;
  const [range, setRange] = useState<{ start: number; end: number }>(() => {
    const initial = computeVirtualWindow({
      count,
      threshold,
      estimateRowHeight,
      overscan,
      scrollOffset: 0,
      viewportHeight: typeof window !== "undefined" ? window.innerHeight : 800,
    });
    return { start: initial.start, end: initial.end };
  });

  useEffect(() => {
    if (!active) return;
    const container = containerRef.current;
    if (!container) return;
    const scrollParent = findScrollParent(container);
    let frame = 0;

    const measure = () => {
      frame = 0;
      const current = containerRef.current;
      if (!current) return;
      let scrollOffset = 0;
      let viewportHeight = window.innerHeight || 800;
      if (scrollParent === window) {
        const rect = current.getBoundingClientRect();
        scrollOffset = -rect.top;
      } else if (scrollParent === current) {
        scrollOffset = current.scrollTop;
        viewportHeight = current.clientHeight || viewportHeight;
      } else {
        const containerRect = current.getBoundingClientRect();
        const parentRect = (scrollParent as HTMLElement).getBoundingClientRect();
        scrollOffset = parentRect.top - containerRect.top;
        viewportHeight = (scrollParent as HTMLElement).clientHeight || viewportHeight;
      }
      const next = computeVirtualWindow({
        count,
        threshold,
        estimateRowHeight,
        overscan,
        scrollOffset,
        viewportHeight,
      });
      setRange(prev => (prev.start === next.start && prev.end === next.end ? prev : { start: next.start, end: next.end }));
    };

    const schedule = () => {
      if (!frame) frame = window.requestAnimationFrame(measure);
    };

    measure();
    scrollParent.addEventListener("scroll", schedule, { passive: true });
    window.addEventListener("resize", schedule, { passive: true });
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(schedule) : null;
    if (observer) {
      observer.observe(container);
      if (scrollParent !== window && scrollParent !== container) observer.observe(scrollParent as HTMLElement);
    }
    return () => {
      if (frame) window.cancelAnimationFrame(frame);
      scrollParent.removeEventListener("scroll", schedule);
      window.removeEventListener("resize", schedule);
      observer?.disconnect();
    };
  }, [active, count, threshold, estimateRowHeight, overscan, containerRef]);

  if (!active) {
    return { virtualized: false, start: 0, end: count, topPad: 0, bottomPad: 0 };
  }
  const start = Math.max(0, Math.min(count, range.start));
  const end = Math.max(start, Math.min(count, range.end));
  return {
    virtualized: true,
    start,
    end,
    topPad: start * estimateRowHeight,
    bottomPad: (count - end) * estimateRowHeight,
  };
}
