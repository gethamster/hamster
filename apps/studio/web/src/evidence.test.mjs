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

test('summarizeBlockedReason keeps single sentences with abbreviations inline', () => {
  const cases = [
    'Skipped live checks, e.g. Studio and Signals, because no cluster is running.',
    'Blocked on auth, i.e. OAuth callback, in this local sandbox.',
    'Applies to e.g., foo and i.e., bar routes only.',
    'Live smoke vs. Unit tests cannot run in the U.S. East staging cluster.',
    'Reported by Dr. Ada and Mr. Lin in ticket No. 42, etc. (see notes).',
  ];
  for (const reason of cases) {
    const result = summarizeBlockedReason(reason);
    assert.equal(result.collapsible, false, reason);
    assert.deepEqual(result.items, [reason], reason);
  }
});

test('summarizeBlockedReason keeps filenames, domains, identifiers, versions, and decimals inline', () => {
  const cases = [
    'Checks for auth.md, evidence.mjs, and ManagedReleases.tsx need foundry.tryhamster.dev.',
    'Calling foo.bar() on v0.1.1465 failed after 0.5s with a 1.21 MB payload.',
    'Release v2.0.0-rc.1 timed out after 3.14 seconds without a live cluster.',
  ];
  for (const reason of cases) {
    const result = summarizeBlockedReason(reason);
    assert.equal(result.collapsible, false, reason);
    assert.deepEqual(result.items, [reason], reason);
  }
});

test('summarizeBlockedReason does not split on ellipses inside a sentence', () => {
  for (const reason of [
    'Waiting for cluster... Studio was unreachable.',
    'Checking ... Next step is manual.',
    'Waiting for cluster… Studio was unreachable.',
  ]) {
    const result = summarizeBlockedReason(reason);
    assert.equal(result.collapsible, false, reason);
    assert.deepEqual(result.items, [reason], reason);
  }
});

test('summarizeBlockedReason splits sentences ending in quotes or parentheses', () => {
  const cases = [
    [
      'Live check skipped (see auth.md). Next sentence explains how to run it.',
      ['Live check skipped (see auth.md).', 'Next sentence explains how to run it.'],
    ],
    [
      'Live check skipped (see auth.md.) Next sentence explains how to run it.',
      ['Live check skipped (see auth.md.)', 'Next sentence explains how to run it.'],
    ],
    [
      'Server returned "not ready." Retry against a live Studio stack.',
      ['Server returned "not ready."', 'Retry against a live Studio stack.'],
    ],
  ];
  for (const [reason, expected] of cases) {
    const result = summarizeBlockedReason(reason);
    assert.equal(result.collapsible, true, reason);
    assert.deepEqual(result.items, expected, reason);
    assert.equal(result.expandLabel, `Show all ${expected.length} items`);
  }
});

test('summarizeBlockedReason splits semicolon, bulleted, numbered, and newline lists cleanly', () => {
  const semicolonList = summarizeBlockedReason('No live stack; DB tests skipped; CLI tests flaky');
  assert.equal(semicolonList.collapsible, true);
  assert.deepEqual(semicolonList.items, ['No live stack', 'DB tests skipped', 'CLI tests flaky']);
  assert.equal(semicolonList.expandLabel, 'Show all 3 items');

  const bulletedSemicolon = summarizeBlockedReason('- item one; - item two');
  assert.equal(bulletedSemicolon.collapsible, true);
  assert.deepEqual(bulletedSemicolon.items, ['item one', 'item two']);
  assert.equal(bulletedSemicolon.expandLabel, 'Show all 2 items');

  const numberedInline = summarizeBlockedReason('1. first 2. second');
  assert.equal(numberedInline.collapsible, true);
  assert.deepEqual(numberedInline.items, ['first', 'second']);
  assert.equal(numberedInline.expandLabel, 'Show all 2 items');

  const numberedSentences = summarizeBlockedReason('1. First check on v2.0.0-rc.1. 2. Second check on U.S. East.');
  assert.equal(numberedSentences.collapsible, true);
  assert.deepEqual(numberedSentences.items, ['First check on v2.0.0-rc.1.', 'Second check on U.S. East.']);
  assert.equal(numberedSentences.expandLabel, 'Show all 2 items');

  const newlineBullets = summarizeBlockedReason('- No live stack\n- DB tests skipped\n- CLI tests flaky');
  assert.equal(newlineBullets.collapsible, true);
  assert.deepEqual(newlineBullets.items, ['No live stack', 'DB tests skipped', 'CLI tests flaky']);
  assert.equal(newlineBullets.expandLabel, 'Show all 3 items');

  // A single prose sentence with an explanatory semicolon or soft line wrap stays inline.
  const proseSemicolon = 'Live check skipped because there is no live Studio stack; run Studio locally to verify.';
  assert.equal(summarizeBlockedReason(proseSemicolon).collapsible, false);
  assert.deepEqual(summarizeBlockedReason(proseSemicolon).items, [proseSemicolon]);

  const wrappedProse = 'Live Slack delivery requires a workspace bot token\nnot available in this sandbox.';
  const wrappedResult = summarizeBlockedReason(wrappedProse);
  assert.equal(wrappedResult.collapsible, false);
  assert.deepEqual(wrappedResult.items, ['Live Slack delivery requires a workspace bot token not available in this sandbox.']);

  const wrappedProperNoun = 'Live check skipped because there is no live\nStudio stack in this sandbox.';
  const wrappedProperResult = summarizeBlockedReason(wrappedProperNoun);
  assert.equal(wrappedProperResult.collapsible, false);
  assert.deepEqual(wrappedProperResult.items, ['Live check skipped because there is no live Studio stack in this sandbox.']);

  // Lowercase words like `ref.` or `no.` at the end of a sentence still split.
  const lowercaseRef = summarizeBlockedReason('Could not resolve the branch ref. Live smoke was not run.');
  assert.equal(lowercaseRef.collapsible, true);
  assert.deepEqual(lowercaseRef.items, ['Could not resolve the branch ref.', 'Live smoke was not run.']);

  const lowercaseNo = summarizeBlockedReason('The live check answered no. Studio was unreachable.');
  assert.equal(lowercaseNo.collapsible, true);
  assert.deepEqual(lowercaseNo.items, ['The live check answered no.', 'Studio was unreachable.']);

  // Colon-introduced numbered items do not split right after `1.`.
  const introNumbered = summarizeBlockedReason('Live check skipped: 1. No live stack. 2. DB tests skipped.');
  assert.equal(introNumbered.collapsible, true);
  assert.deepEqual(introNumbered.items, ['Live check skipped: 1. No live stack.', '2. DB tests skipped.']);

  // Ports, timestamps, ISO dates, and hyphenated numbers at sentence ends still split.
  for (const [reason, expected] of [
    [
      'Studio was unreachable at localhost:8080. Live smoke was not run.',
      ['Studio was unreachable at localhost:8080.', 'Live smoke was not run.'],
    ],
    [
      'Failed on 2026-12-03. Live check was skipped.',
      ['Failed on 2026-12-03.', 'Live check was skipped.'],
    ],
    [
      'See issue OSS-42. Live check was skipped.',
      ['See issue OSS-42.', 'Live check was skipped.'],
    ],
  ]) {
    const result = summarizeBlockedReason(reason);
    assert.equal(result.collapsible, true, reason);
    assert.deepEqual(result.items, expected, reason);
  }
});
