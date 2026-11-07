import test from 'node:test';
import assert from 'node:assert/strict';
import { mergeThreadList, newerThread } from './thread-list-merge.mjs';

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

test('an older thread response does not replace the newer thread the page holds', () => {
  const held = { id: 't1', version: 4, messages: [{ text: 'Latest' }] };
  assert.equal(newerThread(held, { id: 't1', version: 3, messages: [] }), held);
  const incoming = { id: 't1', version: 4, messages: [{ text: 'Latest' }, { text: 'Reply' }] };
  assert.equal(newerThread(held, incoming), incoming, 'a response at the same version is taken');
});
