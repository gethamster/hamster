import assert from 'node:assert/strict';
import test from 'node:test';
import { normalizeThreadView } from './thread-view.mjs';

test('saved Build setup opens current conversation without creating work', () => {
  assert.equal(normalizeThreadView('brief', 0), 'conversation');
  assert.equal(normalizeThreadView('prototype', 0), 'conversation');
  assert.equal(normalizeThreadView('release', 0), 'conversation');
});
test('historical prototype and release selections remain readable', () => {
  assert.equal(normalizeThreadView('brief', 3), 'prototype');
  assert.equal(normalizeThreadView('prototype', 3), 'prototype');
  assert.equal(normalizeThreadView('release', 3), 'release');
  assert.equal(normalizeThreadView('artifacts', 0), 'artifacts');
});
