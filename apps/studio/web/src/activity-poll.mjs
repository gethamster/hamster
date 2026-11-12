import { singleFlight } from './single-flight.mjs';

/**
 * The thread activity read lifecycle shared by the thread list and the thread detail
 * (docs/implementation.md: cached data cannot animate before a successful read after mount or
 * tab wake). Each generation aborts the previous one, invalidates the freshness boundary, then
 * builds its refresh behind a fresh single-flight guard. While `live`, it refreshes every 3 s
 * while visible, starts a new generation on focus, online and return to the tab, and aborts and
 * invalidates when the tab hides. Callers keep their own first read in `begin`.
 * @param {{
 *   live: boolean,
 *   invalidate: () => void,
 *   generation: (signal: AbortSignal) => () => Promise<void>,
 *   begin: (refresh: () => Promise<void>, signal: AbortSignal) => void,
 * }} options
 * @returns {() => void} Stops the poll: aborts the current generation and removes its timer and listeners.
 */
export function pollActivity({ live, invalidate, generation, begin }) {
  /** @type {AbortController | undefined} */
  let controller;
  /** @type {() => Promise<void>} */
  let refresh;
  function restart() {
    controller?.abort();
    invalidate();
    const current = controller = new AbortController();
    refresh = singleFlight(generation(current.signal));
    begin(refresh, current.signal);
  }
  function wake() { if (live && !document.hidden) restart(); }
  function visibility() {
    if (!live) return;
    if (document.hidden) {
      controller?.abort();
      invalidate();
    } else restart();
  }
  restart();
  const timer = live ? window.setInterval(() => { if (!document.hidden) void refresh(); }, 3000) : undefined;
  window.addEventListener('focus', wake);
  window.addEventListener('online', wake);
  document.addEventListener('visibilitychange', visibility);
  return () => {
    controller?.abort();
    window.clearInterval(timer);
    window.removeEventListener('focus', wake);
    window.removeEventListener('online', wake);
    document.removeEventListener('visibilitychange', visibility);
  };
}
