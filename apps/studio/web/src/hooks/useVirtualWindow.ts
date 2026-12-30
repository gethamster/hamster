import { useCallback, useEffect, useLayoutEffect, useRef, useState, type RefObject } from "react";
import { computeVirtualWindow } from "../virtual-window.mjs";

export type VirtualWindow = {
  virtualized: boolean;
  start: number;
  end: number;
  topPad: number;
  bottomPad: number;
  scrollToIndex: (index: number) => void;
};

/** A virtualized chat row; its margins are set in lifecycle-panel.css next to the timestamp's. */
export const VIRTUAL_ROW = "virtual-row";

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
  initialAnchor = "top",
  preserveAnchor = false,
}: {
  count: number;
  threshold: number;
  estimateRowHeight: number;
  overscan?: number;
  containerRef: RefObject<HTMLElement | null>;
  resetKey?: string | number | null;
  initialAnchor?: "top" | "bottom";
  /**
   * Keep the row at the top of the viewport in place when rows above it are measured (chat timelines).
   * A function is asked at each scroll, so a timeline following its latest message can opt out meanwhile.
   */
  preserveAnchor?: boolean | (() => boolean);
}): VirtualWindow {
  const active = count > threshold;
  const measuredRef = useRef<Map<number, number>>(new Map());
  const lastWidthRef = useRef<number>(0);
  // The first row in view and its offset from the scroller's top, taken at the reader's last scroll.
  const anchorRef = useRef<{ index: number; offset: number } | null>(null);
  const preserveRef = useRef(preserveAnchor);
  preserveRef.current = preserveAnchor;
  const anchoring = preserveAnchor !== false;
  const holdsAnchor = () => (typeof preserveRef.current === "function" ? preserveRef.current() : preserveRef.current);

  const scrollerOf = (container: HTMLElement) => {
    const parent = findScrollParent(container);
    return parent instanceof HTMLElement ? parent : null;
  };
  const captureAnchor = (container: HTMLElement) => {
    const scroller = scrollerOf(container);
    if (!scroller || !scroller.clientHeight) return;
    if (!holdsAnchor()) {
      anchorRef.current = null;
      return;
    }
    // Pinned at the bottom, the timeline's own follow-latest logic keeps the view; do not fight it.
    if (scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight <= 2) {
      anchorRef.current = null;
      return;
    }
    const top = scroller.getBoundingClientRect().top;
    const bottom = top + scroller.clientHeight;
    for (const row of container.querySelectorAll<HTMLElement>("[data-virtual-index]")) {
      const rect = row.getBoundingClientRect();
      if (rect.bottom > top + 1 && rect.top < bottom) {
        anchorRef.current = { index: Number(row.dataset.virtualIndex), offset: rect.top - top };
        return;
      }
    }
    // A jump into an unrendered spacer region has no row to hold.
    anchorRef.current = null;
  };
  const restoreAnchor = (container: HTMLElement) => {
    const anchor = anchorRef.current;
    const scroller = scrollerOf(container);
    if (!anchor || !scroller || !scroller.clientHeight || !holdsAnchor()) return;
    const row = container.querySelector<HTMLElement>(`[data-virtual-index="${anchor.index}"]`);
    if (!row) return;
    const delta = row.getBoundingClientRect().top - scroller.getBoundingClientRect().top - anchor.offset;
    if (Math.abs(delta) >= 0.5) scroller.scrollTop += delta;
  };

  const initialWindow = () => {
    const viewportHeight = typeof window !== "undefined" ? window.innerHeight : 800;
    const scrollOffset = initialAnchor === "bottom" ? Math.max(0, count * estimateRowHeight - viewportHeight) : 0;
    const initial = computeVirtualWindow({
      count,
      threshold,
      estimateRowHeight,
      overscan,
      scrollOffset,
      viewportHeight,
    });
    return { start: initial.start, end: initial.end, topPad: initial.topPad, bottomPad: initial.bottomPad };
  };

  const [windowState, setWindowState] = useState<{ start: number; end: number; topPad: number; bottomPad: number }>(initialWindow);
  // An index, not a message id: a row removed above the target during a jump makes it land one row off.
  const pendingScrollIndexRef = useRef<number | null>(null);
  const [pendingScrollTick, setPendingScrollTick] = useState(0);

  // Reset cached row measurements when switching datasets (e.g. different diff file, trace, or conversation).
  useLayoutEffect(() => {
    measuredRef.current.clear();
    lastWidthRef.current = 0;
    anchorRef.current = null;
    pendingScrollIndexRef.current = null;
    if (active && initialAnchor === "bottom") {
      setWindowState(initialWindow());
    }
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

  // Newly measured heights move every row below them, so the old scroll offset would pick other rows. The window
  // stays around the row a jump is heading for, or the one the reader is held at.
  const heldOffset = (scrollOffset: number, viewportHeight: number, averageRowHeight?: number) => {
    // A row past the end of a list that got shorter never mounts, and would hold the window there.
    if ((pendingScrollIndexRef.current ?? 0) >= count) pendingScrollIndexRef.current = null;
    const target = pendingScrollIndexRef.current;
    const anchor = target == null && anchoring && holdsAnchor() ? anchorRef.current : null;
    if (target == null && !anchor) return scrollOffset;
    let offset = target == null ? -anchor!.offset : -viewportHeight / 3;
    for (let i = 0; i < (target ?? anchor!.index); i++) offset += measuredRef.current.get(i) ?? averageRowHeight ?? estimateRowHeight;
    return offset;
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
      if (container.clientHeight === 0) return;
      scrollOffset = container.scrollTop;
      viewportHeight = container.clientHeight;
    } else {
      const parentElement = scrollParent as HTMLElement;
      if (parentElement.clientHeight === 0) return;
      const containerRect = container.getBoundingClientRect();
      const parentRect = parentElement.getBoundingClientRect();
      scrollOffset = parentRect.top - containerRect.top;
      viewportHeight = parentElement.clientHeight;
    }
    const next = computeVirtualWindow({
      count,
      threshold,
      estimateRowHeight,
      overscan,
      scrollOffset: heldOffset(scrollOffset, viewportHeight, averageRowHeight),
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

  // Rows above the view swap estimates for measured heights as they render; with CSS scroll anchoring
  // off, hold the reader's row in place ourselves.
  useLayoutEffect(() => {
    if (!active || !anchoring || !containerRef.current) return;
    restoreAnchor(containerRef.current);
  }, [active, anchoring, windowState.start, windowState.end, windowState.topPad, windowState.bottomPad]);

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
        if (current.clientHeight === 0) return;
        scrollOffset = current.scrollTop;
        viewportHeight = current.clientHeight;
      } else {
        const parentElement = scrollParent as HTMLElement;
        if (parentElement.clientHeight === 0) return;
        const containerRect = current.getBoundingClientRect();
        const parentRect = parentElement.getBoundingClientRect();
        scrollOffset = parentRect.top - containerRect.top;
        viewportHeight = parentElement.clientHeight;
      }
      const next = computeVirtualWindow({
        count,
        threshold,
        estimateRowHeight,
        overscan,
        scrollOffset: heldOffset(scrollOffset, viewportHeight, averageRowHeight),
        viewportHeight,
        measuredHeights: measuredRef.current,
        averageRowHeight,
      });
      setWindowState(prev =>
        prev.start === next.start && prev.end === next.end && prev.topPad === next.topPad && prev.bottomPad === next.bottomPad
          ? prev
          : { start: next.start, end: next.end, topPad: next.topPad, bottomPad: next.bottomPad },
      );
      // A rendered row above the view may have grown (late markdown, media) without a new window;
      // restoring is idempotent, and after a new window the layout effect restores again.
      if (anchoring) restoreAnchor(current);
    };

    const schedule = () => {
      if (!frame) frame = window.requestAnimationFrame(measure);
    };
    const onScroll = () => {
      if (anchoring && containerRef.current) captureAnchor(containerRef.current);
      schedule();
    };

    measure();
    scrollParent.addEventListener("scroll", onScroll, { passive: true });
    window.addEventListener("resize", schedule, { passive: true });
    const observer = typeof ResizeObserver !== "undefined" ? new ResizeObserver(schedule) : null;
    if (observer) {
      observer.observe(container);
      if (scrollElement && scrollElement !== container) observer.observe(scrollElement);
    }
    return () => {
      if (frame) window.cancelAnimationFrame(frame);
      scrollParent.removeEventListener("scroll", onScroll);
      window.removeEventListener("resize", schedule);
      observer?.disconnect();
      if (scrollElement) {
        scrollElement.style.overflowAnchor = previousOverflowAnchor ?? "";
      }
    };
  }, [active, count, threshold, estimateRowHeight, overscan, containerRef, resetKey, anchoring]);

  // Settle programmatic scrollToIndex once the target `[data-virtual-index]` row mounts.
  useLayoutEffect(() => {
    const targetIndex = pendingScrollIndexRef.current;
    if (targetIndex == null) return;
    const container = containerRef.current;
    if (!container) return;
    const row = container.querySelector<HTMLElement>(`[data-virtual-index="${targetIndex}"]`);
    if (!row) return;
    pendingScrollIndexRef.current = null;
    anchorRef.current = null;
    row.scrollIntoView({ block: "center" });
    if (anchoring) captureAnchor(container);
  }, [active, anchoring, containerRef, windowState.start, windowState.end, pendingScrollTick]);

  const scrollToIndex = useCallback((index: number) => {
    if (count <= 0) return;
    const clamped = Math.max(0, Math.min(count - 1, Math.floor(index)));
    const container = containerRef.current;
    if (!container) return;
    anchorRef.current = null;

    // If the target row is already mounted (non-virtualized or within the current window), settle directly.
    // At once, not smoothly: rows measured on the way would move the target or stop the scroll short of it.
    const existing = container.querySelector<HTMLElement>(`[data-virtual-index="${clamped}"], [data-message-index="${clamped}"]`);
    if (existing) {
      pendingScrollIndexRef.current = null;
      existing.scrollIntoView({ block: "center" });
      if (active && anchoring) captureAnchor(container);
      return;
    }

    if (!active) return;

    // Estimate the target row's offset from measured heights + average measured height.
    let measuredSum = 0;
    for (const height of measuredRef.current.values()) measuredSum += height;
    const averageRowHeight = measuredRef.current.size > 0 ? measuredSum / measuredRef.current.size : undefined;
    const fallbackHeight = averageRowHeight && averageRowHeight > 0 ? averageRowHeight : estimateRowHeight;
    let offset = 0;
    for (let i = 0; i < clamped; i++) {
      offset += measuredRef.current.get(i) ?? fallbackHeight;
    }

    const scrollParent = findScrollParent(container);
    let viewportHeight = window.innerHeight || 800;
    if (scrollParent instanceof HTMLElement) {
      viewportHeight = scrollParent.clientHeight || viewportHeight;
      const containerTop = scrollParent === container
        ? 0
        : container.getBoundingClientRect().top - scrollParent.getBoundingClientRect().top + scrollParent.scrollTop;
      const centeredOffset = Math.max(0, offset - Math.round(viewportHeight / 3));
      scrollParent.scrollTop = Math.max(0, containerTop + centeredOffset);
    } else {
      const containerTop = container.getBoundingClientRect().top + window.scrollY;
      window.scrollTo({ top: Math.max(0, containerTop + offset - Math.round(viewportHeight / 3)) });
    }

    const next = computeVirtualWindow({
      count,
      threshold,
      estimateRowHeight,
      overscan,
      scrollOffset: Math.max(0, offset - Math.round(viewportHeight / 3)),
      viewportHeight,
      measuredHeights: measuredRef.current,
      averageRowHeight,
    });
    pendingScrollIndexRef.current = clamped;
    setWindowState({ start: next.start, end: next.end, topPad: next.topPad, bottomPad: next.bottomPad });
    setPendingScrollTick(tick => tick + 1);
  }, [active, anchoring, containerRef, count, estimateRowHeight, overscan, threshold]);

  if (!active) {
    return { virtualized: false, start: 0, end: count, topPad: 0, bottomPad: 0, scrollToIndex };
  }
  const start = Math.max(0, Math.min(count, windowState.start));
  const end = Math.max(start, Math.min(count, windowState.end));
  return {
    virtualized: true,
    start,
    end,
    topPad: windowState.topPad,
    bottomPad: windowState.bottomPad,
    scrollToIndex,
  };
}
