import assert from 'node:assert/strict';
import test from 'node:test';
import { RELOAD_WINDOW_MS, isChunkLoadError, reloadOnceForChunkError } from './chunk-reload.mjs';

const memory = () => {
  const store = new Map();
  return { getItem: key => store.get(key) ?? null, setItem: (key, value) => store.set(key, String(value)) };
};

test('the first chunk failure reloads, a second one inside the window does not', () => {
  const storage = memory();
  let reloads = 0;
  const reload = () => { reloads += 1; };
  assert.equal(reloadOnceForChunkError({ storage, now: 1_000, reload }), true);
  assert.equal(reloadOnceForChunkError({ storage, now: 1_000 + RELOAD_WINDOW_MS - 1, reload }), false);
  assert.equal(reloads, 1);
});

test('a chunk failure after the window reloads again', () => {
  const storage = memory();
  let reloads = 0;
  const reload = () => { reloads += 1; };
  reloadOnceForChunkError({ storage, now: 1_000, reload });
  assert.equal(reloadOnceForChunkError({ storage, now: 1_000 + RELOAD_WINDOW_MS, reload }), true);
  assert.equal(reloads, 2);
});

test('without session storage it never reloads, so it cannot loop', () => {
  const broken = { getItem: () => { throw new Error('denied'); }, setItem: () => { throw new Error('denied'); } };
  let reloads = 0;
  assert.equal(reloadOnceForChunkError({ storage: broken, now: 1_000, reload: () => { reloads += 1; } }), false);
  assert.equal(reloads, 0);
});

test('offline it does not reload, and a later online failure still can', () => {
  const storage = memory();
  let reloads = 0;
  const reload = () => { reloads += 1; };
  assert.equal(reloadOnceForChunkError({ storage, now: 1_000, reload, online: false }), false);
  assert.equal(reloads, 0);
  assert.equal(reloadOnceForChunkError({ storage, now: 2_000, reload, online: true }), true);
  assert.equal(reloads, 1);
});

test('chunk load errors from each browser are recognised, other errors are not', () => {
  for (const message of [
    'Failed to fetch dynamically imported module: https://x/assets/SignalsPage-abc.js',
    'Importing a module script failed.',
    'error loading dynamically imported module: https://x/assets/a.js',
    "Failed to load module script: Expected a JavaScript-or-Wasm module script but the server responded with a MIME type of \"text/html\".",
    'Unable to preload CSS for /assets/SignalsPage-abc.css',
  ]) assert.equal(isChunkLoadError(new TypeError(message)), true, message);
  assert.equal(isChunkLoadError(new Error('Cannot read properties of undefined')), false);
  assert.equal(isChunkLoadError(null), false);
  assert.equal(isChunkLoadError('Failed to fetch dynamically imported module'), true);
});
