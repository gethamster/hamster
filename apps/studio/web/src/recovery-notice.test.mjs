import test from 'node:test';
import assert from 'node:assert/strict';
import { recoveryNotice, recoveryDividerIndex } from './recovery-notice.mjs';

const base = { restarted: false, captureWindowSeconds: 45, captureBoundSeconds: 120, withinBound: true, reconciledAt: null,
  checkpointSavedAt: '2026-01-01T00:00:10Z', lostAt: '2026-01-01T00:00:55Z' };

test('notice states the window, variants, and goes quiet once reconciled', () => {
  assert.equal(recoveryNotice(null), null);
  assert.match(recoveryNotice(base).detail, /about 45 seconds before the loss.*redoing/);
  assert.match(recoveryNotice({ ...base, captureWindowSeconds: 1 }).detail, /about 1 second before/);
  assert.match(recoveryNotice({ ...base, captureWindowSeconds: 300, withinBound: false }).detail, /longer than the 120 seconds/);
  assert.match(recoveryNotice({ ...base, captureWindowSeconds: null, withinBound: false }).detail, /could not be measured/);
  const restarted = recoveryNotice({ ...base, restarted: true });
  assert.match(restarted.detail, /Files were kept; the step in progress was interrupted/);
  assert.equal(recoveryNotice({ ...base, reconciledAt: '2026-01-01T00:05:00Z' }).quiet, true);
});

test('divider sits at the first message after the checkpoint and not after the loss', () => {
  const at = s => ({ at: `2026-01-01T00:00:${s}Z` });
  const messages = [at('05'), at('20'), at('40'), at('58')];
  assert.equal(recoveryDividerIndex(messages, base), 1);
  assert.equal(recoveryDividerIndex([at('05'), at('58')], base), -1);
  assert.equal(recoveryDividerIndex(messages, { ...base, restarted: true }), -1);
  assert.equal(recoveryDividerIndex(messages, { ...base, checkpointSavedAt: null }), -1);
  assert.equal(recoveryDividerIndex([{}, at('20')], base), 1);
});
