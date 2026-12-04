import { useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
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
    // Do not require clientHeight > 0: components mounted inside a hidden tab
    // (e.g. ReleaseDiff inside `<div hidden>`) start at 0px height and still need
    // their scroll listener attached to their own scroll container before becoming visible.
    if (overflowY === "auto" || overflowY === "scroll" || overflowY === "overlay") {
      return node;
    }
    node = node.parentElement;
  }
  return window;
}

/**
 * Lightweight zero-dependency windowing hook for large tables, diff views, and span waterfalls.
 * Activates only when `count > threshold`, preserving exact native DOM for small lists.
 * Measures rendered `[data-virtual-index]` rows to handle wrapped/variable row heights accurately,
 * and disables CSS scroll anchoring on the scroll parent to prevent spacer-resize runaway jumps.
 */
export function useVirtualWindow({
  count,
  threshold,
  estimateRowHeight,
  overscan = 12,
  containerRef,
  resetKey,
}: {
  count: number;
  threshold: number;
  estimateRowHeight: number;
  overscan?: number;
  containerRef: RefObject<HTMLElement | null>;
  resetKey?: string | number | null;
}): VirtualWindow {
  const active = count > threshold;
  const measuredRef = useRef<Map<number, number>>(new Map());
  const lastWidthRef = useRef<number>(0);

  const [windowState, setWindowState] = useState<{ start: number; end: number; topPad: number; bottomPad: number }>(() => {
    const initial = computeVirtualWindow({
      count,
      threshold,
      estimateRowHeight,
      overscan,
      scrollOffset: 0,
      viewportHeight: typeof window !== "undefined" ? window.innerHeight : 800,
    });
    return { start: initial.start, end: initial.end, topPad: initial.topPad, bottomPad: initial.bottomPad };
  });

  // Reset cached row measurements when switching datasets (e.g. different diff file or trace).
  useEffect(() => {
    measuredRef.current.clear();
    lastWidthRef.current = 0;
  }, [resetKey]);

  const measureRows = (container: HTMLElement) => {
    const width = container.clientWidth;
    if (width > 0) {
      if (lastWidthRef.current > 0 && Math.abs(width - lastWidthRef.current) > 1) {
        measuredRef.current.clear();
      }
      lastWidthRef.current = width;
    }
    const items = container.querySelectorAll<HTMLElement>("[data-virtual-index]");
    for (const item of items) {
      const idx = Number(item.dataset.virtualIndex);
      if (!Number.isInteger(idx) || idx < 0 || idx >= count) continue;
      const rectHeight = item.getBoundingClientRect().height;
      if (rectHeight > 0) {
        measuredRef.current.set(idx, rectHeight);
      }
    }
    if (measuredRef.current.size === 0) return undefined;
    let sum = 0;
    for (const value of measuredRef.current.values()) sum += value;
    return sum / measuredRef.current.size;
  };

  // Measure rendered rows right after commit so initial scrollHeight reflects real wrapped heights.
  useLayoutEffect(() => {
    if (!active) return;
    const container = containerRef.current;
    if (!container) return;
    const averageRowHeight = measureRows(container);
    if (!averageRowHeight) return;
    const scrollParent = findScrollParent(container);
    let scrollOffset = 0;
    let viewportHeight = window.innerHeight || 800;
    if (scrollParent === window) {
      scrollOffset = -container.getBoundingClientRect().top;
    } else if (scrollParent === container) {
      scrollOffset = container.scrollTop;
      viewportHeight = container.clientHeight || viewportHeight;
    } else {
      const containerRect = container.getBoundingClientRect();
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
      measuredHeights: measuredRef.current,
      averageRowHeight,
    });
    setWindowState(prev =>
      prev.start === next.start && prev.end === next.end && prev.topPad === next.topPad && prev.bottomPad === next.bottomPad
        ? prev
        : { start: next.start, end: next.end, topPad: next.topPad, bottomPad: next.bottomPad },
    );
  }, [active, count, threshold, estimateRowHeight, overscan, containerRef, windowState.start, windowState.end, resetKey]);

  useEffect(() => {
    if (!active) return;
    const container = containerRef.current;
    if (!container) return;
    const scrollParent = findScrollParent(container);
    const scrollElement = scrollParent instanceof HTMLElement ? scrollParent : null;
    // Prevent Chromium CSS scroll anchoring from compounding topPad spacer updates into a runaway scroll jump.
    const previousOverflowAnchor = scrollElement ? scrollElement.style.overflowAnchor : null;
    if (scrollElement) {
      scrollElement.style.overflowAnchor = "none";
    }
    let frame = 0;

    const measure = () => {
      frame = 0;
      const current = containerRef.current;
      if (!current) return;
      const averageRowHeight = measureRows(current);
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
        measuredHeights: measuredRef.current,
        averageRowHeight,
      });
      setWindowState(prev =>
        prev.start === next.start && prev.end === next.end && prev.topPad === next.topPad && prev.bottomPad === next.bottomPad
          ? prev
          : { start: next.start, end: next.end, topPad: next.topPad, bottomPad: next.bottomPad },
      );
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
      if (scrollElement && scrollElement !== container) observer.observe(scrollElement);
    }
    return () => {
      if (frame) window.cancelAnimationFrame(frame);
      scrollParent.removeEventListener("scroll", schedule);
      window.removeEventListener("resize", schedule);
      observer?.disconnect();
      if (scrollElement) {
        scrollElement.style.overflowAnchor = previousOverflowAnchor ?? "";
      }
    };
  }, [active, count, threshold, estimateRowHeight, overscan, containerRef, resetKey]);

  if (!active) {
    return { virtualized: false, start: 0, end: count, topPad: 0, bottomPad: 0 };
  }
  const start = Math.max(0, Math.min(count, windowState.start));
  const end = Math.max(start, Math.min(count, windowState.end));
  return {
    virtualized: true,
    start,
    end,
    topPad: windowState.topPad,
    bottomPad: windowState.bottomPad,
  };
}
