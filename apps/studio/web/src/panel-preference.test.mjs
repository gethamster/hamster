import assert from 'node:assert/strict';
import test from 'node:test';
import { readPanelOpen, writePanelOpen } from './panel-preference.mjs';

const memory = () => { const values = new Map(); return { getItem: k => values.get(k) ?? null, setItem: (k, v) => values.set(k, v) }; };

test('open and closed are remembered per viewer', () => {
  const storage = memory();
  assert.equal(readPanelOpen(storage, 'max'), null);
  writePanelOpen(storage, 'max', true);
  assert.equal(readPanelOpen(storage, 'max'), true);
  assert.equal(readPanelOpen(storage, 'edwin'), null);
  writePanelOpen(storage, 'max', false);
  assert.equal(readPanelOpen(storage, 'max'), false);
});

test('storage that refuses or is missing remembers nothing and throws nothing', () => {
  const refusing = { getItem: () => { throw new Error('denied'); }, setItem: () => { throw new Error('denied'); } };
  assert.equal(readPanelOpen(refusing, 'max'), null);
  assert.doesNotThrow(() => writePanelOpen(refusing, 'max', true));
  assert.equal(readPanelOpen(undefined, 'max'), null);
  assert.doesNotThrow(() => writePanelOpen(undefined, 'max', true));
});
