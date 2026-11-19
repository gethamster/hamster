import test from 'node:test';
import assert from 'node:assert/strict';
import { statusCard, STALE_SUFFIX } from './status-card.mjs';

const progress = 'Added a remaining open todo counter.\n\n- /sandbox/repos/todo-app: branch threads/a at cfdc469ce747, pull request https://github.com/o/todo-app/pull/10';
const run = (command, exitCode) => ({ command, exitCode });
const done = (delivered, runs = []) => ({
  state: 'completed',
  progress,
  attention: { stage: 'Execution complete', state: 'Done', waitingFor: null },
  results: [{ delivered: { title: 'Old result' } }, { delivered, validationRuns: runs }],
});
const label = work => `${work.attention.stage} · ${work.progress}`;

test('a completed result shows its delivered title, details, repositories and checks', () => {
  const work = done(
    { title: 'Open todo count under the page title', details: 'Shows N left.', repositories: [{ name: 'todo-app', branch: 'threads/a', commit: 'cfdc469ce747', pullRequest: null }] },
    [run(['npm', 'test'], 0), run(['system', 'terminology-check'], 0), run(['npm', 'run', 'lint'], 1)],
  );
  assert.deepEqual(statusCard(label(work), work), {
    state: 'Done',
    stage: 'Execution complete',
    title: 'Open todo count under the page title',
    body: 'Shows N left.',
    repositories: [{ name: 'todo-app', branch: 'threads/a', commit: 'cfdc469', pullRequest: null }],
    checks: [{ command: 'npm test', passed: true }, { command: 'npm run lint', passed: false }],
    stale: false,
  });
});

test('a result from an agent before delivered fields shows the progress as written', () => {
  const work = done(undefined);
  const card = statusCard(label(work) + STALE_SUFFIX, work);
  assert.equal(card.title, progress);
  assert.equal(card.body, null);
  assert.deepEqual(card.repositories, []);
  assert.equal(card.stale, true);
  // A delivered title without details keeps the progress below it.
  assert.equal(statusCard(label(done({ title: 'T', repositories: [] })), done({ title: 'T', repositories: [] })).body, progress);
});

test('work that is not completed shows its progress and no earlier result', () => {
  const working = { ...done({ title: 'Earlier' }), state: 'running', progress: 'Editing files', attention: { stage: 'Execution in progress', state: 'Working', waitingFor: null } };
  const card = statusCard(label(working), working);
  assert.equal(card.title, 'Editing files');
  assert.equal(card.state, 'Working');
  assert.deepEqual(card.checks, []);
  const stopped = { ...working, state: 'stopped', progress: 'Stopped by Ada.', attention: { stage: 'Execution stopped', state: 'Done', waitingFor: null } };
  assert.equal(statusCard(label(stopped), stopped).state, 'Stopped');
  const review = { ...working, state: 'failed', progress: 'Build broke.', attention: { stage: 'Review needed', state: 'Needs you', waitingFor: null } };
  assert.equal(statusCard(label(review), review).state, 'Review needed');
});

test('labels without progress, or from another stage, stay a plain line', () => {
  const work = done(undefined);
  for (const plain of ['Starting…', 'Queued', 'Paused', 'Waiting for an answer', 'Waiting for a message', 'Review needed', 'Activity unavailable', 'Merged', 'Execution failed', `Execution stopped${STALE_SUFFIX}`, 'Execution in progress · Old words', '']) {
    assert.equal(statusCard(plain, work), null, plain);
  }
  assert.equal(statusCard('Execution complete · x', undefined), null);
  assert.equal(statusCard('Execution complete · ', { ...work, progress: '' }), null);
});
