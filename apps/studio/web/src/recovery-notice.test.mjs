import test from 'node:test';
import assert from 'node:assert/strict';
import { recoveryNotice, recoveryDividerIndex, recoveryDividerText, redoesLostWork } from './recovery-notice.mjs';
import { workRecoveryNotice } from './work-summary-text.mjs';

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
  // A restart after an earlier loss without a checkpoint does not claim the files were kept.
  assert.match(recoveryNotice({ ...base, restarted: true, filesLost: true }).detail, /could not be recovered/);
  // Nor after an earlier replacement that restored a checkpoint: the code was rolled back.
  const restoredFirst = recoveryNotice({ ...base, restarted: true });
  assert.equal(restoredFirst.title, 'Delivery sandbox restarted');
  assert.match(restoredFirst.detail, /restored to a checkpoint from about 45 seconds/);
  assert.equal(recoveryNotice({ ...base, reconciledAt: '2026-01-01T00:05:00Z' }).quiet, true);
});

test('divider sits at the first message after the checkpoint and not after the loss', () => {
  const at = s => ({ at: `2026-01-01T00:00:${s}Z` });
  const messages = [at('05'), at('20'), at('40'), at('58')];
  assert.equal(recoveryDividerIndex(messages, base), 1);
  assert.equal(recoveryDividerIndex([at('05'), at('58')], base), -1);
  // A restart that folds in an earlier restore marks the work lost since that checkpoint,
  // up to the loss the restore recovered from, not the restart: work after it was kept.
  const folded = { ...base, restarted: true, restoreLostAt: '2026-01-01T00:00:30Z' };
  assert.equal(recoveryDividerIndex(messages, folded), 1);
  assert.equal(recoveryDividerIndex([at('05'), at('40'), at('58')], folded), -1);
  assert.equal(recoveryDividerIndex(messages, { ...base, restarted: true, ...noRestore }), -1);
  assert.equal(recoveryDividerIndex(messages, { ...base, ...noRestore }), -1);
  assert.equal(recoveryDividerIndex([{}, at('20')], base), 1);
});

test('only active work promises to redo lost work; ended work keeps the divider as a past fact', () => {
  const at = s => ({ at: `2026-01-01T00:00:${s}Z` });
  const messages = [at('05'), at('20'), at('40'), at('58')];
  const redone = 'Work after this point was lost with the old delivery sandbox and is being redone.';
  const lost = 'Work after this point was lost with the old delivery sandbox.';
  for (const state of ['running', 'waiting', undefined]) {
    assert.equal(redoesLostWork({ state }), true, state);
    assert.equal(recoveryDividerText({ state, recovery: base }), redone, state);
  }
  for (const state of ['failed', 'completed', 'stopped']) {
    assert.equal(redoesLostWork({ state }), false, state);
    assert.equal(recoveryDividerText({ state, recovery: base }), lost, state);
  }
  assert.equal(recoveryDividerIndex(messages, base), 1);
  assert.equal(recoveryDividerIndex(messages, undefined), -1);
});

// After a recovery the server continues queued, running, waiting and ready work, and blocked
// work whose block was a spent retry budget, which it moves to `queued`; failed work and any
// other blocked work keep their state and their own line (`replacement_continuation`).
test('after a recovery, only work the server continued is told it continues', () => {
  const restarted = { ...base, restarted: true, ...noRestore };
  const continuing = /The agent is continuing from there/;
  const redone = 'Work after this point was lost with the old delivery sandbox and is being redone.';
  const lost = 'Work after this point was lost with the old delivery sandbox.';
  for (const state of ['queued', 'running', 'waiting', 'ready']) {
    assert.match(workRecoveryNotice({ state, recovery: restarted }).detail, continuing, state);
    assert.equal(recoveryDividerText({ state, recovery: base }), redone, state);
  }
  for (const state of ['blocked', 'failed']) {
    assert.equal(redoesLostWork({ state }), false, state);
    assert.equal(workRecoveryNotice({ state, recovery: restarted }), null, state);
    assert.equal(workRecoveryNotice({ state, recovery: base }), null, state);
    assert.equal(recoveryDividerText({ state, recovery: base }), lost, state);
  }
  // What the recovery did stays recorded once the restored work is validated again.
  assert.equal(workRecoveryNotice({ state: 'blocked', recovery: { ...base, reconciledAt: '2026-01-01T00:05:00Z' } }).quiet, true);
});
