import { useEffect, useMemo } from "react";
import { createDebouncedPrefetch, DEFAULT_PREFETCH_DELAY_MS } from "../hover-prefetch.mjs";

export function useHoverPrefetch(delayMs = DEFAULT_PREFETCH_DELAY_MS) {
  const controller = useMemo(() => createDebouncedPrefetch({ delayMs }), [delayMs]);
  useEffect(() => () => controller.dispose(), [controller]);
  return controller;
}
