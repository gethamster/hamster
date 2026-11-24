/** The popup window every authorization (Slack, GitHub, sign-in accounts, providers) opens in. */
const name = 'studio-authorization';
const done = 'studio-authorization-done';

/** Opens the authorization popup. Call it synchronously in the click: a window opened after an await is blocked.
 * @param {Window} [view]
 * @returns {Window | null} null when the browser blocked it. */
export function openAuthorizationWindow(view = window) {
  const { width, height } = { width: 600, height: 760 };
  const left = Math.max(0, view.screenX + (view.outerWidth - width) / 2), top = Math.max(0, view.screenY + (view.outerHeight - height) / 2);
  return view.open('', name, `popup,width=${width},height=${height},left=${left},top=${top}`);
}

/** Sends a provider's authorize or install page to a popup, and calls `onDone` once when it ends: the page it returns
 * to says so (see `finishAuthorizationPopup`), or the popup closes. Slack and some providers cut the popup off from
 * this page, so a closed popup counts as finished too. A blocked popup sends this tab instead, as before.
 * Call it synchronously in the click; `url` may still be pending. A null url, or a failure, closes the popup.
 * @param {string | null | Promise<string | null>} url
 * @param {() => void} onDone
 * @param {Window} [view]
 * @returns {Promise<boolean>} whether the authorization started. */
export async function authorizeInPopup(url, onDone, view = window) {
  const popup = openAuthorizationWindow(view);
  let started = false;
  let target;
  try { target = await url; } catch (failure) { popup?.close(); throw failure; }
  if (!target) { popup?.close(); return false; }
  if (!popup) { view.location.assign(target); return true; }
  popup.location.href = target;
  started = true;
  let finished = false;
  const finish = () => {
    if (finished || !started) return;
    finished = true;
    view.clearInterval(timer);
    view.removeEventListener('message', message);
    onDone();
  };
  /** @param {MessageEvent} event */
  const message = event => { if (event.origin === view.location.origin && event.source === popup && event.data?.type === done) finish(); };
  const timer = view.setInterval(() => { if (popup.closed) finish(); }, 500);
  view.addEventListener('message', message);
  return true;
}

/** On the Studio page an authorization returns to: inside its popup, tells the page that opened it and closes.
 * Opened as a full tab (no opener), it does nothing and the page loads as usual.
 * @param {Window} [view]
 * @returns {boolean} whether this page is closing. */
export function finishAuthorizationPopup(view = window) {
  if (view.name !== name || !view.opener) return false;
  view.opener.postMessage({ type: done }, view.location.origin);
  view.close();
  return true;
}

/** Closes the authorization popup from the page that opened it. */
export function closeAuthorizationWindow(view = window) {
  const popup = view.open('', name);
  popup?.close();
}
