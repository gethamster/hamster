/** The popup window every authorization (Slack, GitHub, sign-in accounts, providers) opens in. A provider's
 * Cross-Origin-Opener-Policy (Claude, Slack and others) cuts the popup off from this page: it loses its name and
 * opener, and this page sees it as closed at once. So the popup knows itself by the session storage it copies
 * from this page when it opens, and says it finished on a BroadcastChannel, which both still share.
 * `apps/studio/server/src/providers/oauth.rs` repeats `marker` and `channel` in its callback page. */
const name = 'studio-authorization';
const marker = 'studio.authorizationPopup';
const channel = 'studio-authorization';
export const githubReturnHashKey = 'studio.githubReturnHash';

/** Opens the authorization popup. Call it synchronously in the click: a window opened after an await is blocked.
 * @param {Window} [view]
 * @returns {Window | null} null when the browser blocked it. */
export function openAuthorizationWindow(view = window) {
  const width = 600, height = 760;
  const left = Math.max(0, view.screenX + (view.outerWidth - width) / 2), top = Math.max(0, view.screenY + (view.outerHeight - height) / 2);
  // The popup copies session storage as it opens, so only the popup keeps the marker. Nothing needs its opener:
  // dropping it keeps the provider's page from navigating this one.
  view.sessionStorage.setItem(marker, '1');
  let popup;
  try { popup = view.open('', name, `popup,width=${width},height=${height},left=${left},top=${top}`); }
  finally { view.sessionStorage.removeItem(marker); }
  if (popup) {
    popup.opener = null;
    try { if (popup.document) popup.document.title = 'Connecting…'; } catch { /* ignore cross-origin or synthetic popups */ }
  }
  return popup;
}

/** Sends a provider's authorize or install page to a popup and calls `onDone` when its Studio landing says it
 * finished (see `finishAuthorizationPopup`), and each time this page gets focus back, as when the person closes
 * the popup. A blocked popup sends this tab instead, as before, preserving any `#system` Chief chat hash so the
 * return lands back in Chief instead of opening Settings. Call it synchronously in the click; `url` may still be
 * pending. A null url, or a failure, closes the popup.
 * @param {string | null | Promise<string | null>} url
 * @param {(result?: { type: 'done' } | { type: 'error'; code: string; scope?: string }) => void} onDone
 * @param {Window} [view]
 * @returns {Promise<Window | null>} the popup, or null when nothing opened in one. */
export async function authorizeInPopup(url, onDone, view = window) {
  const popup = openAuthorizationWindow(view);
  let target;
  try { target = await url; } catch (failure) { popup?.close(); throw failure; }
  if (!target) { popup?.close(); return null; }
  if (!popup) {
    const hash = view.location?.hash ?? '';
    if (hash.startsWith('#system')) {
      try { view.sessionStorage.setItem(githubReturnHashKey, hash); } catch { /* ignore storage failure */ }
    }
    view.location.assign(target);
    return null;
  }
  if (popup.closed) return null;
  popup.location.href = target;
  // ponytail: the focus refresh stays until the landing reports; an abandoned popup leaves it for the page's life.
  const onFocus = () => onDone();
  const finished = new view.BroadcastChannel(channel);
  finished.onmessage = event => {
    finished.close();
    view.removeEventListener('focus', onFocus);
    const data = event?.data;
    const payload = data && typeof data === 'object' ? data : data === 'done' ? { type: 'done' } : undefined;
    onDone(payload);
  };
  view.addEventListener('focus', onFocus);
  return popup;
}

/** On the Studio page an authorization returns to: inside its popup, tells the page that opened it and closes.
 * Opened as a full tab, it does nothing and the page loads as usual.
 * @param {Window} [view]
 * @returns {boolean} whether this page is closing. */
export function finishAuthorizationPopup(view = window) {
  if (!view.sessionStorage.getItem(marker)) return false;
  view.sessionStorage.removeItem(marker);
  const params = new URLSearchParams(view.location?.search ?? '');
  const error = params.get('githubConnectionError');
  const scope = params.get('githubScope');
  const finished = new view.BroadcastChannel(channel);
  finished.postMessage(error ? { type: 'error', code: error, ...(scope ? { scope } : {}) } : 'done');
  finished.close();
  view.close();
  return true;
}
