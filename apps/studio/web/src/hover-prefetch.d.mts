export const DEFAULT_PREFETCH_DELAY_MS: number;

export interface DebouncedPrefetchController {
  schedule(key: string, run: () => void): void;
  cancel(key?: string): void;
  dispose(): void;
}

export function createDebouncedPrefetch(options?: {
  delayMs?: number;
  setTimer?: (fn: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}): DebouncedPrefetchController;
