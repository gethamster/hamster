// @ts-check

/** Default hover/focus prefetch debounce (ms) — prevents rapid pointer-sweep storms. */
export const DEFAULT_PREFETCH_DELAY_MS = 100;

/**
 * Debounced hover/focus prefetch scheduler. Only one target is armed at a time;
 * moving across rows or blurring cancels the pending timer immediately so rapid
 * sweeps fire zero prefetch requests.
 *
 * @param {{
 *   delayMs?: number;
 *   setTimer?: (fn: () => void, ms: number) => any;
 *   clearTimer?: (handle: any) => void;
 * }} [options]
 */
export function createDebouncedPrefetch({
  delayMs = DEFAULT_PREFETCH_DELAY_MS,
  setTimer = (fn, ms) => globalThis.setTimeout(fn, ms),
  clearTimer = handle => globalThis.clearTimeout(handle),
} = {}) {
  /** @type {any} */
  let timer = null;
  /** @type {string | null} */
  let pendingKey = null;

  /**
   * @param {string} key
   * @param {() => void} run
   */
  function schedule(key, run) {
    if (timer !== null) {
      clearTimer(timer);
      timer = null;
    }
    pendingKey = key;
    timer = setTimer(() => {
      timer = null;
      pendingKey = null;
      run();
    }, delayMs);
  }

  /** @param {string} [key] */
  function cancel(key) {
    if (timer === null) return;
    if (key !== undefined && pendingKey !== key) return;
    clearTimer(timer);
    timer = null;
    pendingKey = null;
  }

  function dispose() {
    cancel();
  }

  return { schedule, cancel, dispose };
}
