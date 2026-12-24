import test from 'node:test';
import assert from 'node:assert/strict';
import { recoveryNotice, recoveryDividerIndex, recoveryDividerText, redoesLostWork } from './recovery-notice.mjs';
import { workRecoveryNotice, workSummaryText } from './work-summary-text.mjs';
import { timelineEvents } from './thread-timeline.mjs';
import { sandboxSummary } from './sandbox-summary.mjs';
import { statusCard } from './status-card.mjs';
import { threadArtifacts } from './thread-artifacts.mjs';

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

// Foundry, 30 November 2026: generation 1 was lost and its replacement moved to Docker. The
// server's progress line names generations, a timestamp and the capture window; the notice
// already says what happened in plain words, so Details, the status and the timeline do not repeat it.
test('a replaced sandbox is told once: a timeline line that says replaced, the notice, and a short status', () => {
  const raw = 'Delivery sandbox replaced after provider-confirmed loss of generation 1; repositories were restored from the code checkpoint saved at 2026-11-30T17:36:29.357960Z, and work after it was not recovered. Capture window: 0s of work could have been lost, within the agreed 120s bound.';
  const recovery = { ...base, generation: 2, lostGeneration: 1, sandboxId: 'sb-2', replaces: [], filesLost: false, captureWindowSeconds: 0,
    checkpointSavedAt: '2026-11-30T17:36:29.357960Z', restoreLostAt: '2026-11-30T17:36:29Z', lostAt: '2026-11-30T17:36:29Z' };
  const work = {
    state: 'running', progress: raw, updatedAt: '2026-11-30T17:37:00Z', recovery,
    attention: { stage: 'Execution in progress', state: 'Working', waitingFor: null },
    startImages: [
      { sandboxId: 'sb-1', generation: 1, source: 'thread-image', reason: 'standard-image', at: '2026-11-30T17:20:00Z' },
      { sandboxId: 'sb-2', generation: 2, promoted: true, source: 'thread-image', reason: 'standard-image', dependencyPreparation: { status: 'installing_normally' }, at: '2026-11-30T17:37:00Z' },
    ],
  };
  const starts = timelineEvents({ id: 't', title: 'T', teamWork: work }).filter(event => event.key.startsWith('start:')).map(event => event.text);
  assert.deepEqual(starts, ['Delivery sandbox started', 'Delivery sandbox replaced']);
  assert.deepEqual(sandboxSummary(work), { summary: null, report: null });
  assert.equal(workRecoveryNotice(work).detail, 'Code was restored to a checkpoint from about 0 seconds before the loss. The agent is redoing the work after that.');
  const label = workSummaryText(work).headline;
  assert.equal(label, 'Execution in progress · Delivery sandbox replaced');
  assert.equal(statusCard(label, work).title, 'Delivery sandbox replaced');
  // Once the agent reports again, its own words are the status.
  const moved = { ...work, progress: 'Rerunning the tests.' };
  assert.equal(workSummaryText(moved).headline, 'Execution in progress · Rerunning the tests.');
  assert.equal(sandboxSummary(moved).summary, 'Rerunning the tests.');
  // Agent words that only open like the server's line are the agent's, shown as written.
  const agent = { ...work, progress: 'Delivery sandbox replaced after the outage; the smoke tests now pass.' };
  assert.equal(workSummaryText(agent).headline, 'Execution in progress · Delivery sandbox replaced after the outage; the smoke tests now pass.');
  assert.equal(sandboxSummary(agent).summary, 'Delivery sandbox replaced after the outage; the smoke tests now pass.');
});

// The server's own mixed fold (`a_fold_covers_every_earlier_recovery_in_notice_and_progress` in
// `team_work/recovery.rs`): files lost, a separate restore, a restart that kept its files and an
// unknown window. The notice says one of them, so Details keeps the server's account once, under it.
test('a recovery that folds in earlier losses keeps its full account once in Details, with a short status', () => {
  const raw = "Delivery sandbox restarted in place after generation 3 stopped serving, following the earlier losses of generations 1, 2; a lost sandbox had no code checkpoint, so its files were not recovered; repositories were restored from the code checkpoint saved at 2026-11-07T15:03:04.805757Z, and work after it was not recovered; the restarted sandbox's files were kept. Capture window: unknown, because coding ran in the lost sandbox and no code checkpoint was saved from it; that does not meet the agreed 120s bound.";
  const recovery = { ...base, generation: 4, lostGeneration: 3, sandboxId: 'sb-3', restarted: true, replaces: [1, 2], filesLost: true,
    captureWindowSeconds: null, withinBound: false, checkpointSavedAt: '2026-11-07T15:03:04.805757Z', restoreLostAt: '2026-11-07T15:05:00Z', lostAt: '2026-11-07T15:05:00Z' };
  const work = { state: 'running', progress: raw, recovery, attention: { stage: 'Execution in progress', state: 'Working', waitingFor: null } };
  const { summary, report } = sandboxSummary(work);
  assert.equal(summary, null);
  assert.equal(report.replace(/\s+/g, ' '), raw);
  const label = workSummaryText(work).headline;
  assert.equal(label, 'Execution in progress · Delivery sandbox restarted');
  assert.equal(statusCard(label, work).title, 'Delivery sandbox restarted');
});

// The server's line is left out only where the plain notice is on the page (`progressInNotice`).
const simpleRaw = 'Delivery sandbox replaced after provider-confirmed loss of generation 1; repositories were restored from the code checkpoint saved at 2026-11-30T17:36:29.357960Z, and work after it was not recovered. Capture window: 0s of work could have been lost, within the agreed 120s bound.';
const simpleWork = { state: 'running', progress: simpleRaw, attention: { stage: 'Execution in progress', state: 'Working', waitingFor: null },
  recovery: { ...base, generation: 2, lostGeneration: 1, sandboxId: 'sb-2', replaces: [], filesLost: false, captureWindowSeconds: 0,
    checkpointSavedAt: '2026-11-30T17:36:29.357960Z', restoreLostAt: '2026-11-30T17:36:29Z', lostAt: '2026-11-30T17:36:29Z' } };

function assertServerLineShown(work, stage) {
  const label = workSummaryText(work).headline;
  assert.equal(label, `${stage} · ${simpleRaw}`);
  assert.equal(statusCard(label, work).title, simpleRaw);
  const { summary, report } = sandboxSummary(work);
  assert.ok(simpleRaw.startsWith(summary.replace(/…$/, '')), summary);
  assert.equal(report.replace(/\s+/g, ' '), simpleRaw);
}

test('an open preview makes the sandbox row a link with no Details, so the status keeps the server\'s line', () => {
  const work = { ...simpleWork, previews: [{ port: 3000, name: 'app', active: true, canOpen: true, at: '2026-11-30T17:20:00Z' }] };
  const [row] = threadArtifacts({ id: '0b6f9e2c-4c1d-4f5e-9a3b-2d7c8e1f0a42', teamWork: work }).filter(artifact => artifact.kind === 'sandbox');
  assert.equal(row.href, '/sandbox-previews/open/0b6f9e2c-4c1d-4f5e-9a3b-2d7c8e1f0a42/3000');
  assertServerLineShown(work, 'Execution in progress');
});

test('blocked work has no recovery notice, so the status and Details keep the server\'s line', () => {
  const work = { ...simpleWork, state: 'blocked', attention: { stage: 'Blocked', state: 'Blocked', waitingFor: null } };
  assert.equal(workRecoveryNotice(work), null);
  assertServerLineShown(work, 'Blocked');
});

// A planned move to Docker by replacement (`recovery::MOVED_TO_DOCKER`) is said as a move.
const movedRaw = 'Delivery sandbox moved to Docker after generation 1; the code continues from the code checkpoint saved at 2026-12-01T19:29:10Z.';
const movedWork = { state: 'running', progress: movedRaw, attention: { stage: 'Execution in progress', state: 'Working', waitingFor: null },
  recovery: { ...base, moved: true, generation: 2, lostGeneration: 1, sandboxId: 'sb-2', replaces: [], filesLost: false,
    checkpointSavedAt: '2026-12-01T19:29:10Z', restoreLostAt: '2026-12-01T19:29:50Z', lostAt: '2026-12-01T19:29:50Z' } };

test('a move to Docker reads as a move, never as a loss or a recovery', () => {
  const notice = recoveryNotice(movedWork.recovery);
  assert.equal(notice.title, 'Moved to Docker');
  assert.equal(notice.quiet, true);
  assert.doesNotMatch(notice.detail, /lost|loss|recover/i);
  assert.equal(recoveryNotice({ ...movedWork.recovery, reconciledAt: '2026-12-01T19:40:00Z' }).title, 'Moved to Docker');
  assert.equal(workRecoveryNotice({ ...movedWork, state: 'failed' }).title, 'Moved to Docker');
  assert.equal(recoveryDividerText(movedWork), 'Work after this point was not carried to the Docker sandbox and is being redone.');
  const label = workSummaryText(movedWork).headline;
  assert.equal(label, 'Execution in progress · Moved to Docker');
  const [start] = timelineEvents({ teamWork: { ...movedWork, startImages: [{ generation: 2, at: '2026-12-01T19:31:00Z', image: null }] } })
    .filter(event => event.text === 'Moved to Docker');
  assert.ok(start);
  // A real loss folded in before the move still warns about its files.
  assert.equal(recoveryNotice({ ...movedWork.recovery, filesLost: true }).quiet, false);
});

// Test cluster, 24 December 2026: a sandbox that ran out of memory moved up to Large with its
// files. The server's lines are those of `team_work/recovery.rs`.
test('a move that copied the files says so, and never that work was lost', () => {
  const copied = { ...base, ...noRestore, generation: 2, lostGeneration: 1, sandboxId: 'sb-2', replaces: [], filesLost: false,
    filesCopied: true, filesUnknown: false, captureWindowSeconds: 0 };
  const raw = 'Delivery sandbox moved to a new sandbox after generation 1; its files were copied to the new sandbox. Capture window: 0s of work could have been lost, within the agreed 120s bound.';
  const work = { state: 'running', progress: raw, recovery: copied, attention: { stage: 'Execution in progress', state: 'Working', waitingFor: null } };
  const notice = workRecoveryNotice(work);
  assert.equal(notice.title, 'Delivery sandbox moved');
  assert.match(notice.detail, /files were copied to the new delivery sandbox/);
  assert.doesNotMatch(notice.detail, /lost|loss|restored|redoing/);
  assert.equal(workSummaryText(work).headline, 'Execution in progress · Delivery sandbox moved');
  assert.deepEqual(sandboxSummary(work), { summary: null, report: null });
  assert.equal(recoveryDividerIndex([{ at: '2026-01-01T00:00:20Z' }], copied), -1);
  const docker = { ...work, recovery: { ...copied, moved: true }, progress: 'Delivery sandbox moved to Docker after generation 1; its files were copied to the new sandbox.' };
  assert.equal(workRecoveryNotice(docker).detail, 'The delivery sandbox moved to one that can run Docker. Its files were copied. The agent continues there.');
  assert.equal(workSummaryText(docker).headline, 'Execution in progress · Moved to Docker');
});

test('files nobody knows about are said to be unknown', () => {
  const unknown = { ...base, ...noRestore, filesLost: false, filesCopied: false, filesUnknown: true, captureWindowSeconds: null, withinBound: false };
  for (const recovery of [unknown, { ...unknown, restarted: true }, { ...unknown, moved: true }]) {
    const { detail } = recoveryNotice(recovery);
    assert.match(detail, /not known if .*files .*came along\. The agent is checking what is there/);
    assert.doesNotMatch(detail, /were kept|were copied|last saved code|could not be recovered/);
  }
  const raw = 'Delivery sandbox replaced after provider-confirmed loss of generation 1; it is not known if the files of an earlier sandbox came along. Capture window: unknown, because System does not know if the files came along; that does not meet the agreed 120s bound.';
  const work = { state: 'running', progress: raw, recovery: { ...unknown, replaces: [] }, attention: { stage: 'Execution in progress', state: 'Working', waitingFor: null } };
  assert.equal(workSummaryText(work).headline, 'Execution in progress · Delivery sandbox replaced');
});

test('a move that folds in an earlier loss is still recognised as the server line', () => {
  const raw = 'Delivery sandbox moved to Docker after generation 2, following the earlier loss of generation 1; the code continues from the code checkpoint saved at 2026-12-01T19:29:10Z. Capture window: 0s of work could have been lost, within the agreed 120s bound.';
  assert.equal(workSummaryText({ ...movedWork, progress: raw }).headline, 'Execution in progress · Moved to Docker');
  assert.equal(workSummaryText({ ...movedWork, progress: 'Delivery sandbox moved to Docker but more' }).headline,
    'Execution in progress · Delivery sandbox moved to Docker but more');
});

test('a move names the docker command that asked for it, when one was recorded', () => {
  const notice = recoveryNotice({ ...movedWork.recovery, trigger: 'docker compose up -d' });
  assert.equal(notice.detail, 'Moved because the agent ran: docker compose up -d. The delivery sandbox moved to one that can run Docker. The agent continues there from its last saved code.');
  assert.doesNotMatch(recoveryNotice({ ...movedWork.recovery, trigger: null }).detail, /agent ran/);
});
