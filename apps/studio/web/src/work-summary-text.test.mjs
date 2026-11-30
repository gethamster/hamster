import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { AGENT_TAKES_TEXT_ONLY, canStop, deliveryAgentTakes, messagesReachChief, pausedDeliveries, threadChangeLinks, spendLine, threadPullRequest, workRecoveryNotice, workSummaryText, workspaceLine } from './work-summary-text.mjs';
const hint = 'Build broke. An authorized teammate can retry it.';
const failed = { state: 'failed', progress: 'Build broke.', attention: { stage: 'Execution failed', state: 'x', waitingFor: { kind: 'failed', message: hint, actionRequired: false } } };
test('failed work shows the server recovery hint once', () => {
  assert.deepEqual(workSummaryText(failed), { headline: 'Execution failed', detail: hint });
});
test('failed work whose change is merged reads Merged, with no retry hint and its last progress named', () => {
  const merged = { state: 'failed', progress: 'Delivery execution failed: the model budget is used up.', attention: { stage: 'Merged', state: 'Done', waitingFor: null, progressBeforeMerge: true } };
  assert.deepEqual(workSummaryText(merged), { headline: 'Merged', detail: 'Last progress: Delivery execution failed: the model budget is used up.' });
  assert.deepEqual(workSummaryText({ ...merged, progress: '' }), { headline: 'Merged', detail: null });
  // Failed work that waits on another decision keeps its stage and progress on one line.
  const review = { state: 'failed', progress: 'Build broke.', attention: { stage: 'Review needed', state: 'Needs you', waitingFor: { kind: 'knowledge_acceptance', message: '1 proposed knowledge change is awaiting acceptance or rejection.', actionRequired: true } } };
  assert.deepEqual(workSummaryText(review), { headline: 'Review needed · Build broke.', detail: null });
});
test('work a merge ended reads Merged, with why it ended below, and a member stop keeps its stage', () => {
  const merged = { state: 'stopped', progress: 'Its change was merged, so its work ended. Last progress: Running its checks', attention: { stage: 'Merged', state: 'Done', waitingFor: null, progressBeforeMerge: false } };
  assert.deepEqual(workSummaryText(merged), { headline: 'Merged', detail: merged.progress });
  assert.deepEqual(workSummaryText({ ...merged, progress: '' }), { headline: 'Merged', detail: null });
  const stopped = { state: 'stopped', progress: 'Stopped by Ada.', attention: { stage: 'Execution stopped', state: 'Done', waitingFor: null } };
  assert.deepEqual(workSummaryText(stopped), { headline: 'Execution stopped · Stopped by Ada.', detail: null });
});
test('completed work whose change is merged reads Merged, with its progress below named as its last, and unmerged completed work keeps its stage', () => {
  const merged = { state: 'completed', progress: 'Added pluralize. PR is open and unmerged.', attention: { stage: 'Merged', state: 'Done', waitingFor: null, progressBeforeMerge: true } };
  assert.deepEqual(workSummaryText(merged), { headline: 'Merged', detail: 'Last progress: Added pluralize. PR is open and unmerged.' });
  assert.deepEqual(workSummaryText({ ...merged, progress: '' }), { headline: 'Merged', detail: null });
  const complete = { ...merged, attention: { stage: 'Execution complete', state: 'Done', waitingFor: null } };
  assert.deepEqual(workSummaryText(complete), { headline: `Execution complete · ${merged.progress}`, detail: null });
});
test('only work that has not completed or stopped can be stopped', () => {
  for (const state of ['queued', 'running', 'waiting', 'ready', 'blocked', 'failed']) assert.equal(canStop({ state }), true, state);
  for (const state of ['completed', 'stopped']) assert.equal(canStop({ state }), false, state);
  assert.equal(canStop(undefined), false);
});
test('other work keeps stage and progress', () => {
  const working = { state: 'running', progress: 'Editing', attention: { stage: 'Working', state: 'x', waitingFor: null } };
  assert.deepEqual(workSummaryText(working), { headline: 'Working · Editing', detail: null });
});
test('the workspace line follows its phase, and a preview hold is not shown as pausing', () => {
  const at = (workspace, state = 'running') => workspaceLine({ state, workspace });
  assert.equal(at({ phase: 'active' }), 'Delivery sandbox available');
  assert.equal(at({ phase: 'suspending' }), 'Saving draft and pausing the delivery sandbox…');
  assert.equal(at({ phase: 'suspended' }), 'Delivery sandbox paused · private draft saved');
  // The runtime reports suspending before Studio holds it for an open preview.
  assert.equal(at({ phase: 'suspending', previewHeld: true }), 'Preview in use · the delivery sandbox pauses when no one uses it');
  assert.equal(at({ phase: 'active', previewHeld: true }), 'Preview in use · the delivery sandbox pauses when no one uses it');
  assert.equal(at(null), null);
  assert.equal(workspaceLine(undefined), null);
});
test('stopped work shows no workspace, and ended work no live recovery notice', () => {
  // A stop leaves the last workspace observation behind, but its environment is retired.
  assert.equal(workspaceLine({ state: 'stopped', workspace: { phase: 'active' } }), null);
  const lost = { restarted: true, replaces: [], filesLost: true, captureWindowSeconds: null, captureBoundSeconds: 60, withinBound: false, reconciledAt: null, checkpointSavedAt: null, restoreLostAt: null, lostAt: '2026-11-07T12:00:00Z' };
  assert.equal(workRecoveryNotice({ state: 'running', recovery: lost })?.title, 'Delivery sandbox restarted');
  for (const state of ['blocked', 'failed', 'completed', 'stopped']) assert.equal(workRecoveryNotice({ state, recovery: lost }), null, state);
  // A quiet notice only records what happened, so it stays.
  assert.equal(workRecoveryNotice({ state: 'stopped', recovery: { ...lost, reconciledAt: '2026-11-07T12:05:00Z' } })?.quiet, true);
  assert.equal(workRecoveryNotice(undefined), null);
});
test('a delivery reads paused only after attempts; a failed thread\'s held continuation was never tried', () => {
  const spent = { id: 'd-1', state: 'exhausted', attempts: 5 };
  const held = { id: 'd-2', state: 'exhausted', attempts: 0 };
  assert.deepEqual(pausedDeliveries({ state: 'failed', deliveries: [spent, held, { id: 'd-3', state: 'queued', attempts: 0 }] }), [spent]);
  assert.deepEqual(pausedDeliveries(undefined), []);
});
test('a thread links to each of its changes in Releases, including one awaiting approval', () => {
  const pending = { id: 'submission:s-1', repository: 'fixture/repo', state: 'pending' };
  assert.deepEqual(threadChangeLinks('project-1', { state: 'waiting', sourceChanges: [pending] }),
    [{ id: 'submission:s-1', label: 'Open change', href: '#releases?project=project-1&change=submission%3As-1' }]);
  const links = threadChangeLinks('project-1', { sourceChanges: [pending, { id: 'submission:s-2', repository: 'fixture/docs', state: 'merged' }] });
  assert.deepEqual(links.map(link => link.label), ['Open change in fixture/repo', 'Open change in fixture/docs']);
  assert.deepEqual(threadChangeLinks('project-1', { state: 'running' }), []);
  assert.deepEqual(threadChangeLinks(null, { sourceChanges: [pending] }), []);
});
test('a thread links to its own pull request when the server sends one, and to none otherwise', () => {
  const pullRequest = 'https://github.com/acme/app/pull/92';
  assert.deepEqual(threadPullRequest({ state: 'completed', pullRequest }), { label: 'Pull request', href: pullRequest });
  assert.equal(threadPullRequest({ state: 'completed' }), null);
  assert.equal(threadPullRequest({ state: 'completed', pullRequest: null }), null);
  assert.equal(threadPullRequest(undefined), null);
});
test('spend line shows what models and sandbox time add to the bill', () => {
  assert.equal(spendLine({}), null);
  assert.equal(spendLine({ spend: { billedUsd: 0.4843, modelUsd: 0.0043, sandboxUsd: 0.48, tokens: 28_493, sandboxSeconds: 10_800 } }),
    'Cost on your bill: about $0.48 · models under $0.01 (28k tokens) · delivery sandbox about $0.48 (3.0 h) · estimate');
  // A thread coded on the team's own provider pays only for its sandbox.
  assert.equal(spendLine({ spend: { billedUsd: 0.0027, modelUsd: 0, sandboxUsd: 0.0027, tokens: 0, sandboxSeconds: 59 } }),
    'Cost on your bill: under $0.01 · delivery sandbox under $0.01 (1 min) · estimate');
  assert.equal(spendLine({ spend: { billedUsd: 0.375, modelUsd: 0.375, sandboxUsd: 0, tokens: 2_500_000, sandboxSeconds: 0 } }),
    'Cost on your bill: about $0.38 · models about $0.38 (2.5M tokens) · estimate');
  // Until the account site charges sandbox time, it is estimated but not on the bill.
  assert.equal(spendLine({ spend: { billedUsd: 0.0043, modelUsd: 0.0043, sandboxUsd: 0.96, sandboxCharging: false, tokens: 28_493, sandboxSeconds: 10_800 } }),
    'Cost on your bill: under $0.01 · models under $0.01 (28k tokens) · delivery sandbox about $0.96 (3.0 h, not charged yet) · estimate');
  // Studio could not read the account site's prices and used its built-in ones.
  assert.equal(spendLine({ spend: { billedUsd: 0, modelUsd: 0, sandboxUsd: 0.32, sandboxCharging: false, sandboxPricesCurrent: false, tokens: 0, sandboxSeconds: 3600 } }),
    'Cost on your bill: under $0.01 · delivery sandbox about $0.32 (1.0 h, not charged yet, current prices unavailable) · estimate');
});
test('the delivery agent takes a message only while its work runs and no question is open, as Studio routes it', () => {
  for (const state of ['queued', 'running', 'waiting', 'ready']) assert.equal(deliveryAgentTakes({ state, questions: [{ answer: 'Blue.' }] }), true, state);
  assert.equal(deliveryAgentTakes({ state: 'running' }), true);
  // Blocked or ended work, an open question and a thread without work all leave the message with Chief.
  for (const state of ['blocked', 'failed', 'completed', 'stopped']) assert.equal(deliveryAgentTakes({ state }), false, state);
  assert.equal(deliveryAgentTakes({ state: 'running', questions: [{ answer: null }] }), false);
  assert.equal(deliveryAgentTakes({ state: null }), false);
  assert.equal(deliveryAgentTakes(undefined), false);
  // Where the message goes is decided once: the work Chief gets is never work the agent takes.
  for (const work of [{ state: 'blocked' }, { state: 'completed' }, { state: 'running' }, { state: 'running', questions: [{ answer: null }] }]) {
    assert.equal(messagesReachChief(work) && deliveryAgentTakes(work), false, JSON.stringify(work));
  }
});
test('the sentence for files a delivery agent cannot take is the one Studio refuses them with', () => {
  const server = readFileSync(new URL('../../server/src/team_work.rs', import.meta.url), 'utf8');
  assert.ok(server.includes(AGENT_TAKES_TEXT_ONLY), 'Studio still words the refusal this way');
});
