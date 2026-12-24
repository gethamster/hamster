import test from 'node:test';
import assert from 'node:assert/strict';
import { readThreadActivity, THREAD_ACTIVITY_FRESHNESS_MS } from './thread-activity.mjs';

const now = Date.parse('2026-11-12T12:00:00Z');
const execution = { conversationId: 'conversation', sessionId: 'session', retryId: null, generation: 1 };
const work = { state: 'running', progress: 'Editing files', attention: { state: 'Working', stage: 'Execution in progress' } };
const input = (kind = 'active', extra = {}) => ({
  activity: { kind, reason: 'test', execution: { ...execution }, observedAt: new Date(now).toISOString() },
  work,
  response: { receivedAt: now },
  now,
  ...extra,
});
const read = (kind, extra, state) => readThreadActivity(input(kind, extra), state);

test('only fresh active and starting animate; every other kind stays static', () => {
  const expected = {
    active: [true, 'Execution in progress · Editing files'],
    starting: [true, 'Starting…'],
    waiting: [false, 'Waiting for a message'],
    asleep: [false, 'Paused'],
    queued: [false, 'Queued'],
    terminal: [false, 'Execution in progress · Editing files'],
    unknown: [false, 'Execution in progress · Editing files'],
  };
  for (const [kind, [animate, label]] of Object.entries(expected)) {
    const value = read(kind);
    assert.equal(value.animate, animate, kind);
    assert.equal(value.label, label, kind);
  }
});

test('a start that waits for a free machine says so, and says Starting… again once it has one', () => {
  const waiting = read('starting', { activity: { ...input('starting').activity, reason: 'machine' } });
  assert.equal(waiting.label, 'Waiting for a free machine');
  assert.equal(read('starting', {}, waiting.state).label, 'Starting…');
});

test('waiting, needs-you and merged outcomes read the stored stage, else the waiting or list label', () => {
  assert.equal(read('waiting', { work: { attention: { stage: 'Connect a coding subscription' } } }).label, 'Connect a coding subscription');
  const merged = { state: 'failed', progress: 'Old failure', attention: { state: 'Done', stage: 'Merged' } };
  assert.equal(read('terminal', { work: merged }).label, 'Merged');
  const owner = { title: 'Thread', phase: 'discovery', teamWork: { attention: {} } };
  const presentation = { row: { title: 'Thread', state: 'Needs you', stage: 'Waiting' }, node: {}, owner };
  assert.equal(read('waiting', { work: null, presentation }).label, 'Waiting for a message');
  presentation.row.state = 'Working';
  assert.equal(read('active', { work: null, presentation }).label, 'In progress');
});

test('waiting list rows show their stored stage and active rows show In progress', () => {
  for (const stage of ['Waiting for an answer', 'Waiting for a message']) {
    const owner = { title: 'Thread', phase: 'discovery', teamWork: { attention: { state: 'Working', stage } } };
    const presentation = { row: { title: 'Thread', state: 'Working', stage }, node: {}, owner };
    const waiting = read('waiting', { work: null, presentation });
    assert.equal(waiting.animate, false);
    assert.equal(waiting.label, stage);
    const active = read('active', { work: null, presentation });
    assert.equal(active.animate, true);
    assert.equal(active.label, 'In progress');
  }
});

test('waiting facts replace a lagging progress heading with the label for their reason', () => {
  const expected = {
    failed_turn: 'Execution needs attention',
    blocked: 'Execution needs attention',
    exhausted: 'Execution needs attention',
    question: 'Waiting for an answer',
    ready: 'Waiting for a message',
    waiting: 'Waiting for a message',
    knowledge_acceptance: 'Review needed',
    coding_subscription: 'Waiting for a coding subscription',
    unrecognized: 'Waiting for a message',
  };
  for (const [reason, label] of Object.entries(expected)) {
    const value = read('waiting', { activity: { ...input('waiting').activity, reason } });
    assert.equal(value.animate, false, reason);
    assert.equal(value.label, label, reason);
  }
});

test('waiting facts reject missing and clearly non-waiting stored stages', () => {
  const stages = [
    undefined, 'Execution in progress', 'In progress', 'No action needed', 'Released',
    'Execution complete', 'Execution stopped', 'Execution failed', 'Merged', 'Execution cancelled',
  ];
  for (const stage of stages) {
    const activity = { ...input('waiting').activity, reason: 'question' };
    const waitingWork = { ...work, attention: { state: 'Working', stage } };
    assert.equal(read('waiting', { activity, work: waitingWork }).label, 'Waiting for an answer', String(stage));
    const owner = { title: 'Thread', phase: 'discovery', teamWork: waitingWork };
    const presentation = { row: { title: 'Thread', state: 'Working', stage }, node: {}, owner };
    assert.equal(read('waiting', { activity, work: null, presentation }).label, 'Waiting for an answer', String(stage));
  }
});

test('an explicit waiting stage keeps the progress, and active work shows stage and progress', () => {
  const waitingWork = { ...work, attention: { state: 'Working', stage: 'Waiting for an answer' } };
  assert.equal(read('waiting', { work: waitingWork }).label, 'Waiting for an answer · Editing files');
  assert.equal(read('active').label, 'Execution in progress · Editing files');
});

test('browser response freshness expires at the fifteen-second boundary', () => {
  assert.equal(THREAD_ACTIVITY_FRESHNESS_MS, 15_000);
  for (const age of [14_999, 15_000, 15_001]) {
    const value = read('starting', { response: { receivedAt: now - age } });
    assert.equal(value.animate, age < THREAD_ACTIVITY_FRESHNESS_MS);
    if (age >= THREAD_ACTIVITY_FRESHNESS_MS) assert.equal(value.label, 'Starting… · Status may be out of date');
  }
});

test('staleness is decided by the observation, never by a wake', () => {
  // Nothing observed in this page (cached data after mount) never animates.
  assert.equal(read('active', { response: { receivedAt: null } }).animate, false);
  const previous = read('active');
  // A wake re-reads the clock: an observation inside the limit stays fresh, with its mark.
  for (const later of [1, 14_999]) {
    const waking = read('active', { now: now + later }, previous.state);
    assert.deepEqual([waking.animate, waking.label], [true, 'Execution in progress · Editing files'], `${later} ms later`);
  }
  // A return after the limit (a hidden tab or a sleeping machine, by the wall clock) is out of date by its age...
  const returned = read('active', { now: now + 20_000 }, previous.state);
  assert.deepEqual([returned.animate, returned.label], [false, 'Execution in progress · Editing files · Status may be out of date']);
  // ...until the read it started answers.
  const answered = read('active', {
    now: now + 20_001, response: { receivedAt: now + 20_001 },
    activity: { ...input().activity, observedAt: new Date(now + 20_000).toISOString() },
  }, returned.state);
  assert.deepEqual([answered.animate, answered.label], [true, 'Execution in progress · Editing files']);
});

test('all refresh failures immediately stop animation and retain the last label', () => {
  const previous = read('starting');
  for (const response of [{ receivedAt: now, failed: true }, ...[401, 403, 404, 500, 503].map((status) => ({ receivedAt: now, status }))]) {
    const value = read('active', { response }, previous.state);
    assert.equal(value.animate, false);
    assert.equal(value.label, 'Starting… · Status may be out of date');
  }
  const failed = read('active', { response: { receivedAt: now, failed: true } }, previous.state);
  assert.equal(read('active', {}, failed.state).animate, true);
});

test('a fresh read that cannot confirm the execution says what it read, never that it is out of date', () => {
  const previous = read('starting');
  for (const kind of ['unknown', 'future-kind']) {
    const value = read('unknown', { activity: { ...input().activity, kind } }, previous.state);
    assert.equal(value.animate, false);
    assert.equal(value.label, 'Execution in progress · Editing files', kind);
  }
  assert.equal(read('unknown', { work: null }).label, 'Activity unavailable');
  // Only a refresh that failed or is overdue is out of date.
  assert.equal(read('unknown', { response: { receivedAt: now, failed: true } }, previous.state).label, 'Starting… · Status may be out of date');
  assert.equal(read('active', { now: now + THREAD_ACTIVITY_FRESHNESS_MS }, previous.state).label, 'Execution in progress · Editing files · Status may be out of date');
});

test('no activity to report shows nothing: no delegated work, no source access, or nothing ever read', () => {
  const previous = read('starting');
  for (const activity of [{ ...input().activity, kind: 'none', reason: 'no_delegated_work', execution: null }, { ...input().activity, kind: 'restricted', reason: 'source_access', execution: null }]) {
    for (const response of [{ receivedAt: now }, { receivedAt: now, failed: true }]) {
      const value = read('none', { activity, response }, previous.state);
      assert.deepEqual([value.animate, value.label], [false, ''], activity.kind);
    }
  }
  for (const activity of [null, undefined]) {
    assert.deepEqual([read('none', { activity }).label, read('none', { activity }).animate], ['', false], 'Nothing read yet');
    // Activity read before and now missing could not be refreshed: its last label is out of date.
    assert.equal(read('none', { activity }, previous.state).label, 'Starting… · Status may be out of date');
  }
});

test('terminal memory is structural, immutable and sticky against out-of-order active snapshots', () => {
  const initial = read('active');
  const ended = read('terminal', { work: { state: 'completed', attention: { stage: 'Done' } } }, initial.state);
  assert.deepEqual(initial.state.terminalByExecution, {});
  for (const age of [1, 0, -1]) {
    const activity = { ...input().activity, observedAt: new Date(now - age).toISOString() };
    const value = read('active', { activity, now: now + 1 }, ended.state);
    assert.equal(value.animate, false);
    assert.match(value.label, /^Done(?: · Status may be out of date)?$/);
  }
});

test('an older terminal snapshot also suppresses already-observed active work', () => {
  const initial = read('active');
  const activity = { ...input('terminal').activity, observedAt: new Date(now - 1).toISOString() };
  const value = read('terminal', { activity, work: { attention: { stage: 'Stopped' } } }, initial.state);
  assert.equal(value.animate, false);
  assert.equal(value.label, 'Stopped · Status may be out of date');
});

test('a new explicit retry execution can animate but its predecessor cannot revive', () => {
  const ended = read('terminal', { work: { attention: { stage: 'Execution failed' } } });
  const activity = { ...input().activity, execution: { ...execution, sessionId: 'retry-session', retryId: 'retry' } };
  const retry = read('active', { activity }, ended.state);
  assert.equal(retry.animate, true);
  assert.equal(read('active', {}, retry.state).animate, false);
  const generation = { ...activity, execution: { ...activity.execution, generation: 2 } };
  assert.equal(read('starting', { activity: { ...generation, kind: 'starting' } }, ended.state).animate, true);
});

test('each execution identity field independently permits a new execution', () => {
  const ended = read('terminal', { work: { attention: { stage: 'Execution failed' } } });
  for (const change of [{ retryId: 'retry' }, { generation: 2 }, { sessionId: 'new-session' }, { conversationId: 'new-conversation' }]) {
    const activity = { ...input().activity, execution: { ...execution, ...change } };
    const value = read('active', { activity }, ended.state);
    assert.equal(value.animate, true, JSON.stringify(change));
  }
});

test('failed terminal responses cannot poison terminal memory', () => {
  const initial = read('active');
  for (const response of [{ receivedAt: now, failed: true }, { receivedAt: now, status: 403 }]) {
    const activity = { ...input('terminal').activity, reason: 'failed' };
    const failed = read('terminal', { activity, response }, initial.state);
    assert.equal(failed.animate, false);
    assert.deepEqual(failed.state.terminalByExecution, {});
    assert.equal(read('active', {}, failed.state).animate, true);
  }
});

test('older terminal observations cannot replace a newer merged outcome', () => {
  const activity = { ...input('terminal').activity, reason: 'merged' };
  const merged = read('terminal', { activity });
  const older = { ...activity, reason: 'failed', observedAt: new Date(now - 1).toISOString() };
  const value = read('terminal', { activity: older }, merged.state);
  assert.equal(value.animate, false);
  assert.equal(value.label, 'Merged · Status may be out of date');
  assert.deepEqual(value.state.terminalByExecution, merged.state.terminalByExecution);
  const active = read('active', {}, value.state);
  assert.equal(active.animate, false);
  assert.equal(active.label, 'Merged');
});

test('stale responses cannot replace newer labels or revive activity', () => {
  const previous = read('waiting', { work: { attention: { stage: 'Question for you' } } });
  const activity = { ...input().activity, observedAt: new Date(now - 1).toISOString() };
  const value = read('active', { activity }, previous.state);
  assert.equal(value.animate, false);
  assert.equal(value.label, 'Question for you · Status may be out of date');
});

test('missing execution identity and bad timestamps cannot animate', () => {
  for (const change of [{ execution: null }, { observedAt: 'not-a-date' }]) {
    assert.equal(read('active', { activity: { ...input().activity, ...change } }).animate, false);
  }
  assert.equal(read('active', { response: { receivedAt: now + 1 } }).animate, false);
});

test('server clock skew does not change browser response freshness', () => {
  for (const skew of [-3_600_000, 3_600_000]) {
    const activity = { ...input().activity, observedAt: new Date(now + skew).toISOString() };
    assert.equal(read('active', { activity }).animate, true);
    const terminal = { ...activity, kind: 'terminal', reason: 'completed' };
    const ended = read('terminal', { activity: terminal });
    assert.equal(ended.animate, false);
    assert.equal(ended.label, 'Execution complete');
    assert.equal(read('active', { activity }, ended.state).animate, false);
  }
});

test('terminal reasons override lagging running work and use established outcome labels', () => {
  const outcomes = { completed: 'Execution complete', stopped: 'Execution stopped', failed: 'Execution failed', merged: 'Merged', cancelled: 'Execution cancelled' };
  for (const [reason, label] of Object.entries(outcomes)) {
    const activity = { ...input('terminal').activity, reason };
    const value = read('terminal', { activity });
    assert.equal(value.animate, false);
    assert.equal(value.label, label);
  }
  const activity = { ...input('terminal').activity, reason: 'failed' };
  const merged = { state: 'failed', progress: 'Old failure', attention: { state: 'Done', stage: 'Merged' } };
  assert.equal(read('terminal', { activity, work: merged }).label, 'Merged');
  // A merge ends work that still runs as a stop does, and a lagging stopped outcome reads Merged too.
  const ended = { state: 'stopped', progress: 'Its change was merged, so its work ended.', attention: { state: 'Done', stage: 'Merged' } };
  assert.equal(read('terminal', { activity: { ...activity, reason: 'stopped' }, work: ended }).label, 'Merged');
  // Completed work whose pull request merged reads Merged, even beside a lagging completed outcome.
  const delivered = { state: 'completed', progress: 'Added date-fns and a line under the Home heading.', attention: { state: 'Done', stage: 'Merged' } };
  assert.equal(read('terminal', { activity: { ...activity, reason: 'completed' }, work: delivered }).label, 'Merged');
});

test('a completed or stopped stage that matches the outcome keeps its progress', () => {
  for (const [reason, stage] of [['completed', 'Execution complete'], ['stopped', 'Execution stopped']]) {
    const activity = { ...input('terminal').activity, reason };
    const work = { state: reason, progress: 'Validation passed', attention: { state: 'Done', stage } };
    const value = read('terminal', { activity, work });
    assert.equal(value.animate, false);
    assert.equal(value.label, `${stage} · Validation passed`);
  }
});
