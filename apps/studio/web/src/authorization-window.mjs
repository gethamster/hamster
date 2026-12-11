/** The popup window every authorization (Slack, GitHub, sign-in accounts, providers) opens in. A provider's
 * Cross-Origin-Opener-Policy (Claude, Slack and others) cuts the popup off from this page: it loses its name and
 * opener, and this page sees it as closed at once. So the popup knows itself by the session storage it copies
 * from this page when it opens, and says it finished on a BroadcastChannel, which both still share.
 * `apps/studio/server/src/providers/oauth.rs` repeats `marker` and `channel` in its callback page. */
const name = 'studio-authorization';
const marker = 'studio.authorizationPopup';
const channel = 'studio-authorization';
export const githubReturnHashKey = 'studio.githubReturnHash';

/** Renders a lightweight loading page inside a newly opened `about:blank` popup so the user sees
 * progress instead of a blank white window while Studio prepares the redirect and GitHub completes. */
function writePopupLoadingState(popup, view) {
  const doc = popup?.document;
  if (!doc) return;
  const dark = Boolean(
    view?.document?.documentElement?.classList?.contains('dark')
    || view?.matchMedia?.('(prefers-color-scheme: dark)')?.matches,
  );
  if (typeof doc.open === 'function' && typeof doc.write === 'function' && typeof doc.close === 'function') {
    doc.open();
    doc.write(`<!doctype html>
<html lang="en"${dark ? ' data-theme="dark"' : ''}>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Connecting…</title>
<style>
  :root{color-scheme:light dark;--bg:#ffffff;--fg:#111827;--muted:#6b7280;--track:rgba(17,24,39,.12);--spin:#111827}
  html[data-theme="dark"]{--bg:#0b0c0e;--fg:#f3f4f6;--muted:#9ca3af;--track:rgba(243,244,246,.16);--spin:#f3f4f6}
  @media (prefers-color-scheme:dark){:root{--bg:#0b0c0e;--fg:#f3f4f6;--muted:#9ca3af;--track:rgba(243,244,246,.16);--spin:#f3f4f6}}
  *{box-sizing:border-box}
  body{margin:0;min-height:100vh;display:grid;place-items:center;background:var(--bg);color:var(--fg);font:14px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif}
  main{display:grid;justify-items:center;gap:12px;padding:24px;text-align:center}
  .spinner{width:24px;height:24px;border-radius:50%;border:2px solid var(--track);border-top-color:var(--spin);animation:spin .75s linear infinite}
  h1{margin:0;font-size:15px;font-weight:500}
  p{margin:0;font-size:13px;color:var(--muted)}
  @keyframes spin{to{transform:rotate(360deg)}}
</style>
</head>
<body>
<main role="status" aria-live="polite">
  <div class="spinner" aria-hidden="true"></div>
  <h1>Connecting…</h1>
  <p>Preparing sign-in and returning to Hamster.</p>
</main>
</body>
</html>`);
    doc.close();
  } else {
    doc.title = 'Connecting…';
  }
}

/** Opens the authorization popup. Call it synchronously in the click: a window opened after an await is blocked.
 * With `keepOpener`, the popup keeps this page as its opener, which is what lets this page close it once it shows
 * another origin's page.
 * @param {Window} [view]
 * @param {{ keepOpener?: boolean }} [options]
 * @returns {Window | null} null when the browser blocked it. */
export function openAuthorizationWindow(view = window, options = {}) {
  const width = 600, height = 760;
  const left = Math.max(0, view.screenX + (view.outerWidth - width) / 2), top = Math.max(0, view.screenY + (view.outerHeight - height) / 2);
  // The popup copies session storage as it opens, so only the popup keeps the marker. Sign-in flows do not need
  // its opener: dropping it keeps the provider's page from navigating this one. A flow this page closes on the
  // person's return keeps it: a browser lets only a window's opener close it once it shows another origin.
  view.sessionStorage.setItem(marker, '1');
  let popup;
  try { popup = view.open('', name, `popup,width=${width},height=${height},left=${left},top=${top}`); }
  finally { view.sessionStorage.removeItem(marker); }
  if (popup) {
    if (!options.keepOpener) popup.opener = null;
    try { writePopupLoadingState(popup, view); } catch { /* ignore cross-origin or synthetic popups */ }
  }
  return popup;
}

/** Sends a provider's authorize or install page to a popup and calls `onDone` when its Studio landing says it
 * finished (see `finishAuthorizationPopup`), and each time the person comes back to this page after leaving it,
 * as when they close the popup. A blocked popup sends this tab instead, as before, preserving any `#system` Chief
 * chat hash so the return lands back in Chief instead of opening Settings. Call it synchronously in the click;
 * `url` may still be pending. A null url, or a failure, closes the popup.
 *
 * With `closeOnReturn`, coming back also closes a popup still open and ends the flow. GitHub sends a person
 * back to Studio only from an install, or from an installation's Configure page after they press Save there
 * with "Redirect on update" on: a person who opens Configure for an App already installed and changes nothing
 * is never sent back, so the popup would stay open on GitHub.
 * @param {string | null | Promise<string | null>} url
 * @param {(result?: { type: 'done' } | { type: 'error'; code: string; scope?: string }) => void} onDone
 * @param {Window} [view]
 * @param {{ closeOnReturn?: boolean }} [options]
 * @returns {Promise<Window | null>} the popup, or null when nothing opened in one. */
export async function authorizeInPopup(url, onDone, view = window, options = {}) {
  const popup = openAuthorizationWindow(view, { keepOpener: Boolean(options.closeOnReturn) });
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
  // The person left for the popup; only a return after that counts. Focus and visibility both report a
  // return, so one return calls `onDone` once.
  const document = view.document;
  // The popup took focus as it opened, before `url` resolved: a page without focus is already left.
  let away = typeof document?.hasFocus === 'function' ? !document.hasFocus() : false;
  const onAway = () => { away = true; };
  const onVisibility = () => { if (document?.visibilityState === 'hidden') onAway(); else onReturn(); };
  const finished = new view.BroadcastChannel(channel);
  const stop = () => {
    finished.close();
    view.removeEventListener('blur', onAway);
    view.removeEventListener('focus', onReturn);
    document?.removeEventListener?.('visibilitychange', onVisibility);
  };
  // ponytail: without closeOnReturn the return refresh stays until the landing reports; an abandoned popup
  // leaves it for the page's life.
  function onReturn() {
    if (!away) return;
    away = false;
    if (options.closeOnReturn) {
      stop();
      try { if (!popup.closed) popup.close(); } catch { /* a provider page that cut itself off closes itself */ }
    }
    onDone();
  }
  finished.onmessage = event => {
    stop();
    const data = event?.data;
    const payload = data && typeof data === 'object' ? data : data === 'done' ? { type: 'done' } : undefined;
    // GitHub returned with no Studio flow, as after Save on an installation's Configure page with "Redirect on
    // update" on. Studio's landing then says to go back to where the person started: this page is that place.
    onDone(payload?.type === 'error' && payload.code === 'finish-in-studio' ? { type: 'done' } : payload);
  };
  view.addEventListener('blur', onAway);
  view.addEventListener('focus', onReturn);
  document?.addEventListener?.('visibilitychange', onVisibility);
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
