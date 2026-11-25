import test from 'node:test';
import assert from 'node:assert/strict';
import { authorizeInPopup, finishAuthorizationPopup } from './authorization-window.mjs';

const storage = () => { const items = new Map(); return { getItem: key => items.get(key) ?? null, setItem: (key, value) => items.set(key, value), removeItem: key => items.delete(key), items }; };
/** A page that opened (or will open) the popup; `open` copies its session storage, as browsers do. */
function opener(popupResult = 'open') {
  const focus = new Set();
  const page = {
    sessionStorage: storage(), assigned: [], popup: null,
    location: { assign: href => page.assigned.push(href) },
    BroadcastChannel,
    screenX: 0, screenY: 0, outerWidth: 1200, outerHeight: 900,
    addEventListener: (_, listener) => focus.add(listener), removeEventListener: (_, listener) => focus.delete(listener),
    focus: () => focus.forEach(listener => listener()), focusListeners: focus,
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
  let done = 0;
  await authorizeInPopup('https://provider.test/auth', () => { done += 1; }, page);
  page.popup.opener = null; // a provider's COOP severs it
  assert.equal(finishAuthorizationPopup(page.popup), true);
  assert.equal(page.popup.closed, true);
  await delivered();
  assert.equal(done, 1);
  assert.equal(page.focusListeners.size, 0, 'a finished flow stops refreshing on focus');
});

test('coming back to the page refreshes until the landing reports', async () => {
  const page = opener();
  let done = 0;
  await authorizeInPopup('https://provider.test/auth', () => { done += 1; }, page);
  page.focus(); page.focus();
  assert.equal(done, 2);
  finishAuthorizationPopup(page.popup);
  await delivered();
  page.focus();
  assert.equal(done, 3);
});

test('a page opened as a full tab is not a popup', () => {
  const tab = { sessionStorage: storage(), close: () => assert.fail('a full tab stays open') };
  assert.equal(finishAuthorizationPopup(tab), false);
});
