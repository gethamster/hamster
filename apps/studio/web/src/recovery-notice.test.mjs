import test from 'node:test';
import assert from 'node:assert/strict';
import { recoveryNotice, recoveryDividerIndex, recoveryDividerText, redoesLostWork } from './recovery-notice.mjs';

// The server's shape: `checkpointSavedAt` and `restoreLostAt` come from the same restore,
// so both are set or both are null.
const base = { restarted: false, captureWindowSeconds: 45, captureBoundSeconds: 120, withinBound: true, reconciledAt: null,
  checkpointSavedAt: '2026-01-01T00:00:10Z', restoreLostAt: '2026-01-01T00:00:55Z', lostAt: '2026-01-01T00:00:55Z' };
const noRestore = { checkpointSavedAt: null, restoreLostAt: null };

test('notice states the window, variants, and goes quiet once reconciled', () => {
  assert.equal(recoveryNotice(null), null);
  assert.match(recoveryNotice(base).detail, /about 45 seconds before the loss.*redoing/);
  assert.match(recoveryNotice({ ...base, captureWindowSeconds: 1 }).detail, /about 1 second before/);
  assert.match(recoveryNotice({ ...base, captureWindowSeconds: 300, withinBound: false }).detail, /longer than the 120 seconds/);
  assert.match(recoveryNotice({ ...base, captureWindowSeconds: null, withinBound: false }).detail, /could not be measured/);
  const restarted = recoveryNotice({ ...base, restarted: true, ...noRestore });
  assert.match(restarted.detail, /Files were kept; the step in progress was interrupted/);
  // A restart after an unsent loss without a checkpoint does not claim the files were kept.
  assert.match(recoveryNotice({ ...base, restarted: true, filesLost: true }).detail, /could not be recovered/);
  // Nor after an unsent replacement that restored a checkpoint: the code was rolled back.
  const restoredFirst = recoveryNotice({ ...base, restarted: true });
  assert.equal(restoredFirst.title, 'Environment restarted');
  assert.match(restoredFirst.detail, /restored to a checkpoint from about 45 seconds/);
  assert.equal(recoveryNotice({ ...base, reconciledAt: '2026-01-01T00:05:00Z' }).quiet, true);
});

test('divider sits at the first message after the checkpoint and not after the loss', () => {
  const at = s => ({ at: `2026-01-01T00:00:${s}Z` });
  const messages = [at('05'), at('20'), at('40'), at('58')];
  assert.equal(recoveryDividerIndex(messages, { recovery: base }), 1);
  assert.equal(recoveryDividerIndex([at('05'), at('58')], { recovery: base }), -1);
  // A restart that folds in an earlier restore marks the work lost since that checkpoint,
  // up to the loss the restore recovered from, not the restart: work after it was kept.
  const folded = { ...base, restarted: true, restoreLostAt: '2026-01-01T00:00:30Z' };
  assert.equal(recoveryDividerIndex(messages, { recovery: folded }), 1);
  assert.equal(recoveryDividerIndex([at('05'), at('40'), at('58')], { recovery: folded }), -1);
  assert.equal(recoveryDividerIndex(messages, { recovery: { ...base, restarted: true, ...noRestore } }), -1);
  assert.equal(recoveryDividerIndex(messages, { recovery: { ...base, ...noRestore } }), -1);
  assert.equal(recoveryDividerIndex([{}, at('20')], { recovery: base }), 1);
});

test('only active work promises to redo lost work; ended work keeps the divider as a past fact', () => {
  const at = s => ({ at: `2026-01-01T00:00:${s}Z` });
  const messages = [at('05'), at('20'), at('40'), at('58')];
  const redone = 'Work after this point was lost with the old environment and is being redone.';
  const lost = 'Work after this point was lost with the old environment.';
  for (const state of ['running', 'waiting', undefined]) {
    assert.equal(redoesLostWork({ state }), true, state);
    assert.equal(recoveryDividerText({ state, recovery: base }), redone, state);
  }
  for (const state of ['failed', 'completed', 'stopped']) {
    assert.equal(redoesLostWork({ state }), false, state);
    assert.equal(recoveryDividerIndex(messages, { state, recovery: base }), 1, state);
    assert.equal(recoveryDividerText({ state, recovery: base }), lost, state);
  }
  assert.equal(recoveryDividerIndex(messages, undefined), -1);
});
