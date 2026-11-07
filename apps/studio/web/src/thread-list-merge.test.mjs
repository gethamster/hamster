import test from 'node:test';
import assert from 'node:assert/strict';
import { mergeThreadList, singleFlight } from './thread-list-merge.mjs';

const running = { id: 't1', version: 1, teamWork: { state: 'running', progress: 'Completing thread delivery', attention: { stage: 'Execution in progress' } } };
const done = { id: 't1', version: 1, teamWork: { state: 'completed', progress: 'Delivered', attention: { stage: 'Execution complete' } } };

test('team work that changes without a new thread version still updates the list', () => {
  const next = mergeThreadList([running], [done]);
  assert.equal(next[0].teamWork.state, 'completed');
});

test('an unchanged poll keeps the same list so the page does not re-render', () => {
  const previous = [running];
  assert.equal(mergeThreadList(previous, [{ ...running, teamWork: { ...running.teamWork } }]), previous);
});

test('a locally newer thread version is not replaced by an older poll', () => {
  const local = { id: 't1', version: 3, teamWork: running.teamWork };
  assert.equal(mergeThreadList([local], [{ ...done, version: 2 }])[0], local);
});

test('a poll issued before a thread was created keeps that thread', () => {
  const created = { id: 't2', version: 1, teamWork: null };
  const next = mergeThreadList([created, running], [running], ['t2']);
  assert.deepEqual(next.map(item => item.id), ['t2', 't1']);
});

test('a poll issued after a create treats a missing thread as removed', () => {
  const created = { id: 't2', version: 1, teamWork: null };
  assert.deepEqual(mergeThreadList([created, running], [running]).map(item => item.id), ['t1']);
});

test('a poll while the previous list request is pending is skipped, and the next one after it runs', async () => {
  const finishes = [];
  const poll = singleFlight(() => new Promise(resolve => finishes.push(resolve)));
  const first = poll();
  await poll();
  await poll();
  assert.equal(finishes.length, 1, 'only one list request is in flight');
  finishes[0]();
  await first;
  const next = poll();
  assert.equal(finishes.length, 2);
  finishes[1]();
  await next;
});

test('a failed list request does not stop later polls', async () => {
  let calls = 0;
  const poll = singleFlight(async () => { calls++; throw new Error('Studio is unavailable'); });
  await assert.rejects(poll());
  await assert.rejects(poll());
  assert.equal(calls, 2);
});
