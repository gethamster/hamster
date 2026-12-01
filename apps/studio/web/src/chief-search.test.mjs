import test from 'node:test';
import assert from 'node:assert/strict';
import { groupResults, matches, relativeTime, starterLabel } from './chief-search.mjs';
import { PRODUCT_NAME } from './product-name.mjs';

test('every word must appear, in any case and order', () => {
  assert.equal(matches('Opened thread: A quieter thread timeline', 'TIMELINE quieter'), true);
  assert.equal(matches('Release checklist', 'release notes'), false);
  assert.equal(matches('anything', '   '), true);
});

test('times read as minutes, hours, then the date', () => {
  const now = Date.parse('2026-11-25T12:00:00Z');
  assert.equal(relativeTime('2026-11-25T11:59:40Z', now), 'just now');
  assert.equal(relativeTime('2026-11-25T11:48:00Z', now), '12 min ago');
  assert.equal(relativeTime('2026-11-25T09:00:00Z', now), '3 h ago');
  assert.equal(relativeTime('not a date', now), '');
});

test('the starter reads as who it was, with the agent connection when known', () => {
  assert.equal(starterLabel('studio', null), `You, in ${PRODUCT_NAME}`);
  assert.equal(starterLabel('own_agent', 'Claude Code'), 'Your agent (Claude Code)');
  assert.equal(starterLabel('own_agent', null), 'Your agent');
  assert.equal(starterLabel('automation', null), 'An automation');
});

test('results group by kind in a fixed order, waiting conversations first, five each', () => {
  const results = [
    { kind: 'knowledge', id: 'k' },
    ...Array.from({ length: 7 }, (_, i) => ({ kind: 'thread', id: `t${i}` })),
    { kind: 'conversation', id: 'old', waiting: 0 },
    { kind: 'conversation', id: 'asks', waiting: 1 },
  ];
  const groups = groupResults(results);
  assert.deepEqual(groups.map(g => g.label), ['Conversations', 'Threads', 'Knowledge']);
  assert.deepEqual(groups[0].items.map(i => i.id), ['asks', 'old']);
  assert.equal(groups[1].items.length, 5);
});
