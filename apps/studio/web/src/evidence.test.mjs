import test from 'node:test';
import assert from 'node:assert/strict';
import { buildTarget, captionFromFile, changeTarget, evidenceRows, hasAttachedEvidence, mediaLinks, takenAt } from './evidence.mjs';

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
