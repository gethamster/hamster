// Whether a viewer keeps the thread's side panel open, remembered across reloads and threads in
// this browser. Storage can be missing or refuse (private windows, blocked site data): reading then
// says nothing is remembered, and writing does nothing, so the page works as before.

const key = userId => `studio-thread-panel:${userId || 'anonymous'}`;

/** true (open), false (closed), or null when nothing is remembered. */
export function readPanelOpen(storage, userId) {
  try {
    const value = storage?.getItem(key(userId));
    return value === 'open' ? true : value === 'closed' ? false : null;
  } catch {
    return null;
  }
}

export function writePanelOpen(storage, userId, open) {
  try {
    storage?.setItem(key(userId), open ? 'open' : 'closed');
  } catch {
    /* Only a convenience: the panel still opens and closes. */
  }
}
