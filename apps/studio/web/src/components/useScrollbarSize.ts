import { type RefObject, useEffect } from "react";

/**
 * Keeps `--scrollbar-size` on a scroller at the width its vertical scrollbar takes (0 for overlay
 * scrollbars). The conversation's padding gives that width back, so a scrollbar that takes space
 * sits in the margin at the pane's edge and the content keeps the composer's column.
 */
export function useScrollbarSize(scrollRef: RefObject<HTMLElement | null>) {
  useEffect(() => {
    const element = scrollRef.current;
    if (!element || typeof ResizeObserver === "undefined") return;
    const measure = () => {
      const size = element.offsetWidth - element.clientWidth;
      element.style.setProperty("--scrollbar-size", `${Math.max(0, size)}px`);
    };
    // The content box shrinks when a scrollbar appears, so the observer sees it come and go.
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    measure();
    return () => observer.disconnect();
  }, [scrollRef]);
}
