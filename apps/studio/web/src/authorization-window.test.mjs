import test from 'node:test';
import assert from 'node:assert/strict';
import { authorizeInPopup, finishAuthorizationPopup, githubReturnHashKey } from './authorization-window.mjs';

const storage = () => { const items = new Map(); return { getItem: key => items.get(key) ?? null, setItem: (key, value) => items.set(key, value), removeItem: key => items.delete(key), items }; };
/** A page that opened (or will open) the popup; `open` copies its session storage, as browsers do. */
function opener(popupResult = 'open') {
  const listeners = { focus: new Set(), blur: new Set(), visibilitychange: new Set() };
  const fire = type => [...listeners[type]].forEach(listener => listener());
  const document = {
    visibilityState: 'visible', focused: true, hasFocus: () => document.focused,
    addEventListener: (type, listener) => listeners[type].add(listener), removeEventListener: (type, listener) => listeners[type].delete(listener),
  };
  const page = {
    sessionStorage: storage(), assigned: [], popup: null, document,
    location: { assign: href => page.assigned.push(href) },
    BroadcastChannel,
    screenX: 0, screenY: 0, outerWidth: 1200, outerHeight: 900,
    addEventListener: (type, listener) => listeners[type].add(listener), removeEventListener: (type, listener) => listeners[type].delete(listener),
    /** The person goes to the popup, then comes back to this page. */
    leave: () => { document.focused = false; fire('blur'); },
    focus: () => { document.focused = true; fire('focus'); },
    hide: () => { document.visibilityState = 'hidden'; fire('visibilitychange'); },
    show: () => { document.visibilityState = 'visible'; fire('visibilitychange'); },
    focusListeners: listeners.focus,
    open: () => {
      if (popupResult === 'blocked') return null;
      const copy = storage(); page.sessionStorage.items.forEach((value, key) => copy.setItem(key, value));
      page.popup = { sessionStorage: copy, location: { href: '' }, opener: page, closed: false, BroadcastChannel, close() { this.closed = true; } };
      return page.popup;
    },
  };
  return page;
}
const delivered = () => new Promise(resolve => setTimeout(resolve, 20));

test('a blocked popup sends this tab to the provider instead', async () => {
  const page = opener('blocked');
  assert.equal(await authorizeInPopup(Promise.resolve('https://provider.test/auth'), () => assert.fail('nothing to finish'), page), null);
  assert.deepEqual(page.assigned, ['https://provider.test/auth']);
  assert.equal(page.sessionStorage.getItem('studio.authorizationPopup'), null, 'this tab keeps no popup marker');
});

test('only the popup keeps the marker, and it has no opener', async () => {
  const page = opener();
  await authorizeInPopup('https://provider.test/auth', () => {}, page);
  assert.equal(page.popup.location.href, 'https://provider.test/auth');
  assert.equal(page.popup.opener, null);
  assert.equal(page.sessionStorage.getItem('studio.authorizationPopup'), null);
  assert.equal(page.popup.sessionStorage.getItem('studio.authorizationPopup'), '1');
  finishAuthorizationPopup(page.popup);
  await delivered();
});

test('a failed or empty url closes the popup and finishes nothing', async () => {
  const failed = opener();
  await assert.rejects(authorizeInPopup(Promise.reject(new Error('refused')), () => assert.fail('not started'), failed), /refused/);
  assert.equal(failed.popup.closed, true);
  const empty = opener();
  assert.equal(await authorizeInPopup(Promise.resolve(null), () => assert.fail('not started'), empty), null);
  assert.equal(empty.popup.closed, true);
});

test('the landing in the popup tells the opener over the channel, even cut off from it, and closes', async () => {
  const page = opener();
  const received = [];
  await authorizeInPopup('https://provider.test/auth', result => { received.push(result); }, page);
  page.popup.opener = null; // a provider's COOP severs it
  assert.equal(finishAuthorizationPopup(page.popup), true);
  assert.equal(page.popup.closed, true);
  await delivered();
  assert.deepEqual(received, [{ type: 'done' }]);
  assert.equal(page.focusListeners.size, 0, 'a finished flow stops refreshing on focus');
});

test('coming back to the page refreshes until the landing reports', async () => {
  const page = opener();
  const received = [];
  await authorizeInPopup('https://provider.test/auth', result => { received.push(result); }, page);
  page.focus();
  assert.deepEqual(received, [], 'focus without leaving is no return');
  page.leave(); page.focus(); page.leave(); page.focus();
  assert.deepEqual(received, [undefined, undefined]);
  finishAuthorizationPopup(page.popup);
  await delivered();
  page.leave(); page.focus();
  assert.deepEqual(received, [undefined, undefined, { type: 'done' }]);
});

test('the popup took focus before the url resolved, so the first focus back is a return', async () => {
  const page = opener();
  const received = [];
  let resolveUrl;
  const flow = authorizeInPopup(new Promise(resolve => { resolveUrl = resolve; }), result => { received.push(result); }, page);
  page.leave();
  resolveUrl('https://github.test/installations/new');
  await flow;
  page.focus();
  assert.deepEqual(received, [undefined]);
});

test('with closeOnReturn, coming back closes a popup GitHub never sent back, and finishes once', async () => {
  const page = opener();
  const received = [];
  await authorizeInPopup('https://github.test/settings/installations/1', result => { received.push(result); }, page, { closeOnReturn: true });
  page.leave();
  page.hide(); page.show(); page.focus();
  assert.equal(page.popup.closed, true);
  assert.deepEqual(received, [undefined], 'visibility and focus report one return');
  assert.equal(page.focusListeners.size, 0, 'a finished flow stops listening');
  page.leave(); page.focus();
  assert.deepEqual(received, [undefined]);
});

test('a page opened as a full tab is not a popup', () => {
  const tab = { sessionStorage: storage(), close: () => assert.fail('a full tab stays open') };
  assert.equal(finishAuthorizationPopup(tab), false);
});

test('a blocked popup in Chief saves its #system return hash before same-tab redirect', async () => {
  const page = opener('blocked');
  page.location.hash = '#system&conversation=chat-123';
  assert.equal(await authorizeInPopup('https://provider.test/auth', () => assert.fail('nothing to finish'), page), null);
  assert.equal(page.sessionStorage.getItem(githubReturnHashKey), '#system&conversation=chat-123');
  // Non-#system hashes (like #settings) are not saved.
  const settingsPage = opener('blocked');
  settingsPage.location.hash = '#settings/organization-source';
  await authorizeInPopup('https://provider.test/auth', () => {}, settingsPage);
  assert.equal(settingsPage.sessionStorage.getItem(githubReturnHashKey), null);
});

test('a popup landing on githubConnectionError broadcasts the error code and scope before closing', async () => {
  const page = opener();
  let received = null;
  await authorizeInPopup('https://provider.test/auth', result => { received = result; }, page);
  page.popup.location.search = '?githubConnectionError=not-installed&githubScope=organization';
  assert.equal(finishAuthorizationPopup(page.popup), true);
  assert.equal(page.popup.closed, true);
  await delivered();
  assert.deepEqual(received, { type: 'error', code: 'not-installed', scope: 'organization' });
});

test('a popup closed while the url is still resolving attaches no focus listener', async () => {
  const page = opener();
  let resolveUrl;
  const pending = authorizeInPopup(new Promise(resolve => { resolveUrl = resolve; }), () => assert.fail('closed popup should not notify'), page);
  page.popup.close();
  resolveUrl('https://provider.test/auth');
  assert.equal(await pending, null);
  assert.equal(page.focusListeners.size, 0);
});

test('a newly opened popup renders a loading state instead of a blank page', async () => {
  const page = opener();
  let html = '';
  const origOpen = page.open;
  page.open = (...args) => {
    const popup = origOpen(...args);
    popup.document = { open() {}, write(chunk) { html += chunk; }, close() {} };
    return popup;
  };
  await authorizeInPopup('https://provider.test/auth', () => {}, page);
  assert.match(html, /Connecting…/);
  assert.match(html, /role="status"/);
  finishAuthorizationPopup(page.popup);
  await delivered();
});

test('GitHub returning after Save on Configure, with no Studio flow, finishes the flow in this page', async () => {
  const page = opener();
  let received;
  await authorizeInPopup('https://github.test/settings/installations/1', result => { received = result; }, page, { closeOnReturn: true });
  page.popup.location.search = '?githubConnectionError=finish-in-studio&githubScope=organization';
  assert.equal(finishAuthorizationPopup(page.popup), true);
  await delivered();
  assert.deepEqual(received, { type: 'done' });
});
