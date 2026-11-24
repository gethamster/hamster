import test from 'node:test';
import assert from 'node:assert/strict';
import { authorizeInPopup, finishAuthorizationPopup, openAuthorizationWindow } from './authorization-window.mjs';

test('blocked popup falls back to same-tab navigation', async () => {
  const locations = [];
  const view = {
    location: { origin: 'https://studio.test', assign: href => locations.push(href) },
    open: () => null,
    addEventListener: () => {},
    removeEventListener: () => {},
    clearInterval: () => {},
    setInterval: () => 0,
    screenX: 0, screenY: 0, outerWidth: 1000, outerHeight: 800,
  };
  await authorizeInPopup(Promise.resolve('https://provider.test/auth'), () => {}, view);
  assert.deepEqual(locations, ['https://provider.test/auth']);
});

test('authorizeInPopup does not run onDone when the url fails before navigation', async () => {
  const view = {
    location: { origin: 'https://studio.test', assign: () => {} },
    open: () => ({ closed: false, location: { href: '' }, close() { this.closed = true; } }),
    addEventListener: () => {},
    removeEventListener: () => {},
    clearInterval: () => {},
    setInterval: () => 0,
    screenX: 0, screenY: 0, outerWidth: 1000, outerHeight: 800,
  };
  let done = 0;
  await assert.rejects(() => authorizeInPopup(Promise.reject(new Error('nope')), () => { done += 1; }, view), /nope/);
  assert.equal(done, 0);
});

test('authorizeInPopup runs onDone once for message and closed popup', async () => {
  const events = [];
  let onClosed;
  const popup = {
    closed: false,
    location: { href: '' },
    close() { this.closed = true; onClosed?.(); },
  };
  const view = {
    location: { origin: 'https://studio.test', assign: () => {} },
    open: () => popup,
    addEventListener: (_name, handler) => { events.push(handler); },
    removeEventListener: () => {},
    clearInterval: () => {},
    setInterval: (_fn) => { onClosed = _fn; return 1; },
    screenX: 0, screenY: 0, outerWidth: 1000, outerHeight: 800,
  };
  let done = 0;
  const pending = authorizeInPopup(Promise.resolve('https://provider.test/auth'), () => { done += 1; }, view);
  await pending;
  assert.equal(popup.location.href, 'https://provider.test/auth');
  events[0]({ origin: 'https://studio.test', source: popup, data: { type: 'studio-authorization-done' } });
  popup.close();
  onClosed?.();
  await new Promise(r => setTimeout(r, 0));
  assert.equal(done, 1);
});

test('finishAuthorizationPopup notifies opener and closes', () => {
  const posted = [];
  const view = {
    name: 'studio-authorization',
    opener: { postMessage: (data, origin) => posted.push({ data, origin }) },
    location: { origin: 'https://studio.test' },
    closed: false,
    close() { this.closed = true; },
  };
  assert.equal(finishAuthorizationPopup(view), true);
  assert.equal(view.closed, true);
  assert.deepEqual(posted, [{ data: { type: 'studio-authorization-done' }, origin: 'https://studio.test' }]);
  assert.equal(finishAuthorizationPopup({ ...view, opener: null }), false);
});

test('openAuthorizationWindow uses a named popup', () => {
  let features;
  const view = { open: (_url, name, f) => { features = { name, f }; return {}; }, screenX: 10, screenY: 20, outerWidth: 1200, outerHeight: 900 };
  openAuthorizationWindow(view);
  assert.equal(features.name, 'studio-authorization');
  assert.match(features.f, /popup/);
});