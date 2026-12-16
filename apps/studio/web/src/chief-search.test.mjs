import test from 'node:test';
import assert from 'node:assert/strict';
import { fuzzyScore, groupResults, matches, relativeTime, scoreSearchMatch, starterLabel } from './chief-search.mjs';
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

test('groupResults includes Settings group and ranks items by score descending', () => {
  const groups = groupResults([
    { kind: 'settings', id: 'low', score: 35 },
    { kind: 'settings', id: 'exact', score: 100 },
    { kind: 'settings', id: 'prefix', score: 94 },
    { kind: 'thread', id: 't1', score: 50 },
    { kind: 'thread', id: 't2', score: 90 },
  ]);
  assert.deepEqual(groups.map(g => g.label), ['Threads', 'Settings']);
  assert.deepEqual(groups[0].items.map(i => i.id), ['t2', 't1']);
  assert.deepEqual(groups[1].items.map(i => i.id), ['exact', 'prefix', 'low']);
});

test('fuzzyScore matches abbreviations, subsequences, and typos while rejecting noise', () => {
  assert.ok(fuzzyScore('notf', 'Notifications') > 0);
  assert.ok(fuzzyScore('bp', 'Blueprint') > 0);
  assert.ok(fuzzyScore('cmd', 'Command Palette') > 0);
  assert.ok(fuzzyScore('bluprint', 'Blueprint') > 0);
  assert.ok(fuzzyScore('commnad', 'Command Palette') > 0);
  assert.ok(fuzzyScore('slcak', 'Slack') > 0);
  assert.equal(fuzzyScore('xyz', 'Command Palette'), 0);
  assert.equal(fuzzyScore('test', 'The quick brown fox jumps over the lazy dog and sends a note'), 0);
});

test('scoreSearchMatch enforces strict ranking bands: exact > prefix > word-boundary > substring > multi-token > fuzzy', () => {
  const exact = scoreSearchMatch('models', 'Models');
  const prefix = scoreSearchMatch('models', 'Models configuration');
  const wordBoundary = scoreSearchMatch('models', 'Instance models');
  const substring = scoreSearchMatch('model', 'Remodeled workspace');
  const multiTokenPrimary = scoreSearchMatch('ext prot', 'External prototype sharing');
  const multiTokenCrossField = scoreSearchMatch('set mod', 'Models', ['Settings · Personal']);
  const fuzzyPrimary = scoreSearchMatch('notf', 'Notifications');
  const fuzzySecondary = scoreSearchMatch('notf', 'Alerts', ['notifications']);

  assert.ok(exact > prefix, `exact (${exact}) > prefix (${prefix})`);
  assert.ok(prefix > wordBoundary, `prefix (${prefix}) > wordBoundary (${wordBoundary})`);
  assert.ok(wordBoundary > substring, `wordBoundary (${wordBoundary}) > substring (${substring})`);
  assert.ok(substring > multiTokenPrimary, `substring (${substring}) > multiTokenPrimary (${multiTokenPrimary})`);
  assert.ok(multiTokenPrimary > multiTokenCrossField, `multiTokenPrimary (${multiTokenPrimary}) > multiTokenCrossField (${multiTokenCrossField})`);
  assert.ok(multiTokenCrossField > fuzzyPrimary, `multiTokenCrossField (${multiTokenCrossField}) > fuzzyPrimary (${fuzzyPrimary})`);
  assert.ok(fuzzyPrimary > fuzzySecondary, `fuzzyPrimary (${fuzzyPrimary}) > fuzzySecondary (${fuzzySecondary})`);
  assert.ok(fuzzySecondary > 0);
});

test('scoreSearchMatch supports out-of-order multi-token partial queries', () => {
  const forward = scoreSearchMatch('set mod', 'Models', ['Settings · Personal']);
  const reversed = scoreSearchMatch('mod set', 'Models', ['Settings · Personal']);
  assert.ok(forward > 0);
  assert.ok(reversed > 0);
  assert.ok(scoreSearchMatch('prot ext', 'External prototype sharing') > 0);
  assert.ok(scoreSearchMatch('rel chk', 'Release checklist automation') > 0);
  assert.equal(scoreSearchMatch('rel xyz', 'Release checklist automation'), 0);
});

test('long pasted tokens skip quadratic typo DP and return cleanly without stalling', () => {
  const longToken = 'eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9'.repeat(20); // 720 chars
  const longCandidate = `${longToken.slice(0, -3)}xyz`;
  const start = performance.now();
  for (let i = 0; i < 50; i += 1) {
    assert.equal(fuzzyScore(longToken, longCandidate), 0);
    assert.equal(scoreSearchMatch(longToken, longCandidate, [longCandidate]), 0);
  }
  const elapsedMs = performance.now() - start;
  assert.ok(elapsedMs < 200, `Expected 50 long-token evaluations to stay fast, took ${elapsedMs.toFixed(1)}ms`);
  // Exact/substring matches on long strings still work cleanly
  assert.equal(fuzzyScore(longToken, longToken), 1);
});
