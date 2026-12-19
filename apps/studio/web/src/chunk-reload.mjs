// A tab opened before a release asks for chunk files the new release no longer serves, and
// during a release two Studio builds can answer the same address for a few seconds. Either
// way a lazy import fails. One reload loads the current index.html and its chunks.

const KEY = 'studio:chunk-reload-at';
/** A second failure this soon after a reload is not a stale tab: show the error screen instead. */
export const RELOAD_WINDOW_MS = 30_000;

const CHUNK_ERROR = /Failed to fetch dynamically imported module|Importing a module script failed|error loading dynamically imported module|Failed to load module script|Unable to preload CSS/i;

/** True for the errors browsers and Vite give when a lazy chunk or its CSS cannot load. */
export function isChunkLoadError(error) {
  const message = typeof error === 'string' ? error : error && typeof error === 'object' ? String(error.message ?? '') : '';
  return CHUNK_ERROR.test(message);
}

/** Reloads the page unless it already reloaded for this within RELOAD_WINDOW_MS, or the browser is
 * offline (a reload would swap the app for the browser's offline page). Returns true when it reloads. */
export function reloadOnceForChunkError({
  storage = globalThis.sessionStorage,
  now = Date.now(),
  reload = () => globalThis.location.reload(),
  online = globalThis.navigator?.onLine !== false,
} = {}) {
  if (!online) return false;
  try {
    const last = storage.getItem(KEY);
    if (last !== null && now - Number(last) < RELOAD_WINDOW_MS) return false;
    storage.setItem(KEY, String(now));
  } catch {
    return false; // ponytail: no storage means no loop guard, so never reload automatically
  }
  reload();
  return true;
}
