import test from 'node:test';
import assert from 'node:assert/strict';
import { buildTarget, captionFromFile, changeTarget, evidenceRows, hasAttachedEvidence, mediaLinks, summarizeBlockedReason, takenAt } from './evidence.mjs';

const submission = '3f2a1c9e-1b2c-4d5e-8f90-0123456789ab';
const entry = (id, attachment = {}) => ({ media: { id, kind: 'image', caption: id }, attachment: { id: `a-${id}`, side: null, pair: null, headSha: null, ...attachment } });

test('only raised changes and pull requests take evidence', () => {
  assert.equal(changeTarget(`submission:${submission}`), `change:submission:${submission}`);
  assert.equal(changeTarget('github:12:7'), 'change:github:12:7');
  for (const id of [`thread:${submission}`, `thread:${submission}:${submission}`, `revision:${submission}`, 'github:0:1', 'submission:x', null]) {
    assert.equal(changeTarget(id), null, String(id));
  }
  assert.equal(buildTarget('AB'.repeat(32)), `release:${'ab'.repeat(32)}`);
  assert.equal(buildTarget('abc'), null);
});

test('an item taken at an older head says which commit', () => {
  const head = '876c6bb9aa00112233445566778899aabbccddee';
  assert.equal(takenAt({ headSha: head }, head), null);
  assert.equal(takenAt({ headSha: head.toUpperCase() }, head), null);
  assert.equal(takenAt({ headSha: 'abc1234def' }, head), 'abc1234');
  assert.equal(takenAt({ headSha: null }, head), null);
  assert.equal(takenAt({ headSha: 'abc1234def' }, ''), null);
});

test('a before and an after with one pair key sit side by side, before first', () => {
  const rows = evidenceRows([
    entry('after', { side: 'after', pair: 'picker' }),
    entry('alone'),
    entry('before', { side: 'before', pair: 'picker' }),
    entry('lone-before', { side: 'before', pair: 'menu' }),
    entry('second-before', { side: 'before', pair: 'menu' }),
  ]);
  assert.deepEqual(rows.map(row => row.map(item => item.media.id)), [
    ['before', 'after'], ['alone'], ['lone-before'], ['second-before'],
  ]);
});

test('links name the session routes; a video without a poster has no still', () => {
  assert.deepEqual(mediaLinks({ id: 'm1', kind: 'image' }), { src: '/api/v1/media/m1', still: '/api/v1/media/m1/preview' });
  assert.deepEqual(mediaLinks({ id: 'v1', kind: 'video', posterId: null }), { src: '/api/v1/media/v1', still: null });
  assert.deepEqual(mediaLinks({ id: 'v2', kind: 'video', posterId: 'p' }), { src: '/api/v1/media/v2', still: '/api/v1/media/v2/preview' });
});

test('a file name gives a starting caption', () => {
  assert.equal(captionFromFile('plan-picker_after.png'), 'plan picker after');
  assert.equal(captionFromFile('x'.repeat(300) + '.png').length, 200);
});

test('hasAttachedEvidence is true only when at least one item is attached', () => {
  assert.equal(hasAttachedEvidence({ attached: 0 }), false);
  assert.equal(hasAttachedEvidence({ attached: undefined }), false);
  assert.equal(hasAttachedEvidence(null), false);
  assert.equal(hasAttachedEvidence({ attached: 1 }), true);
});

test('summarizeBlockedReason keeps short single-sentence reasons inline', () => {
  const short = 'Live Slack delivery requires a workspace bot token not available in this sandbox.';
  const result = summarizeBlockedReason(short);
  assert.equal(result.collapsible, false);
  assert.equal(result.summary, short);
  assert.equal(result.full, short);
  assert.deepEqual(result.items, [short]);
});

test('summarizeBlockedReason collapses multi-sentence reasons to the first sentence with item count', () => {
  const full = [
    'Screenshots of passing and failing verdict checks on a real change were not produced because there is no live Studio stack; run Studio with the verdict service and real change verdicts to capture them.',
    'The controller-to-Studio journey was not run end to end because the judging runner is separate and there is no live Studio stack.',
    'Postgres change lookup and Studio approval and merge were not run because there is no Postgres stack.',
  ].join(' ');
  const result = summarizeBlockedReason(full);
  assert.equal(result.collapsible, true);
  assert.equal(result.items.length, 3);
  assert.equal(result.summary, result.items[0]);
  assert.equal(result.expandLabel, 'Show all 3 items');
  assert.equal(result.full, full);
});

test('summarizeBlockedReason does not falsely split abbreviations or file names', () => {
  const reason = 'Live check skipped for e.g. Studio routes in src/changes.rs because no external token is configured.';
  const result = summarizeBlockedReason(reason);
  assert.equal(result.collapsible, false);
  assert.deepEqual(result.items, [reason]);
});

test('summarizeBlockedReason collapses a single very long sentence at a word boundary', () => {
  const longSentence = 'The staging cluster required for this verification cannot be reached from this local sandbox because outbound traffic to the private cluster endpoint is restricted by network policy and requires an operator VPN session that is unavailable here';
  assert.ok(longSentence.length > 240);
  const result = summarizeBlockedReason(longSentence);
  assert.equal(result.collapsible, true);
  assert.equal(result.items.length, 1);
  assert.equal(result.expandLabel, 'Show details');
  assert.ok(result.summary.endsWith('…'));
  assert.ok(result.summary.length <= 221);
  // Ensure the word before the ellipsis was not sliced mid-word.
  const withoutEllipsis = result.summary.slice(0, -1);
  assert.equal(longSentence[withoutEllipsis.length], ' ');
});

test('summarizeBlockedReason falls back cleanly when reason is missing or blank', () => {
  for (const blank of [undefined, null, '', '   ']) {
    const result = summarizeBlockedReason(blank);
    assert.equal(result.collapsible, false);
    assert.equal(result.summary, 'the description says why.');
  }
});
