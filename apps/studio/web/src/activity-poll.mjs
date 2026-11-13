import { singleFlight } from './single-flight.mjs';

/**
 * The thread activity read lifecycle shared by the thread list and the thread detail. Each
 * generation aborts the previous one and builds its refresh behind a fresh single-flight guard.
 * While `live`, it refreshes every 3 s while visible, starts a new generation (a read at once) on
 * focus, online and return to the tab, and aborts its read while the tab is hidden. It never
 * decides freshness: an observation's age does (docs/implementation.md). Callers keep their own
 * first read in `begin`.
 * @param {{
 *   live: boolean,
 *   generation: (signal: AbortSignal) => () => Promise<void>,
 *   begin: (refresh: () => Promise<void>, signal: AbortSignal) => void,
 * }} options
 * @returns {() => void} Stops the poll: aborts the current generation and removes its timer and listeners.
 */
export function pollActivity({ live, generation, begin }) {
  /** @type {AbortController | undefined} */
  let controller;
  /** @type {() => Promise<void>} */
  let refresh;
  function restart() {
    controller?.abort();
    const current = controller = new AbortController();
    refresh = singleFlight(generation(current.signal));
    begin(refresh, current.signal);
  }
  function wake() { if (live && !document.hidden) restart(); }
  function visibility() {
    if (!live) return;
    if (document.hidden) controller?.abort();
    else restart();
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
