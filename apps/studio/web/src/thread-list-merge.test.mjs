import test from 'node:test';
import assert from 'node:assert/strict';
import { acceptedThreadObservations, mergeThreadList, newerThread, summaryOf } from './thread-list-merge.mjs';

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
  assert.equal(newerThread(held, incoming), incoming, 'a response at the same version with changed fields is taken');
});

test('an identical same-version response keeps the previous object reference', () => {
  const held = {
    id: 't1',
    version: 4,
    phase: 'building',
    messages: [{ id: 'm1', text: 'Latest' }],
    teamWork: { state: 'running', attention: { stage: 'Working', state: 'Working', waitingFor: null } },
  };
  const identical = {
    id: 't1',
    version: 4,
    phase: 'building',
    messages: [{ id: 'm1', text: 'Latest' }],
    teamWork: { state: 'running', attention: { stage: 'Working', state: 'Working', waitingFor: null } },
  };
  assert.equal(newerThread(held, identical), held, 'identical payload at same version returns previous reference');
  const changedAttention = {
    ...identical,
    teamWork: { state: 'completed', attention: { stage: 'Done', state: 'Done', waitingFor: null } },
  };
  assert.equal(newerThread(held, changedAttention), changedAttention, 'same-version teamWork change is not dropped');
});

// A command's response: the thread's detail, refreshed live, so its statuses can differ from the list's.
const message = (id, text) => ({ id, authorId: 'u1', author: 'Ada', text, at: '2026-11-07T10:00:00Z' });
const detail = {
  id: 't1', orgId: 'o1', projectId: null, project: 'Workspace', version: 5, runId: 'run', title: 'Calculator',
  summary: 'Sums', brief: 'Sums', phase: 'review', revision: 2, stage: 'Release review', state: 'Needs you', pinned: true, viewerId: 'u1',
  approvedRevision: null, feedback: '', age: '', members: [], permissions: {}, messages: [message('m1', 'First'), message('m2', 'Latest')],
  teamWork: { attention: { stage: 'Execution complete', state: 'Done', waitingFor: null }, results: [] },
  lifecycle: { currentVersionId: 'v2', release: { status: 'verified' } },
  jobs: { artifacts: [] },
  discussions: [{ id: 'd1', ownerId: 't1', parentId: null, title: 'Talk', handoff: '', pinned: false, object: null, recordIds: [], messages: [message('m3', 'In talk')], conversationId: 'agent' }],
  records: {
    artifacts: [{ id: 'a1', documentId: 'a1', threadId: 't1', kind: 'brief', title: 'Brief', path: 'brief.md', status: 'draft', reviews: [], pinned: false, revision: 2, version: 3, body: 'Body', content: '# Body', messages: [] }],
    prototypes: [{ id: 'preview', threadId: 't1', revision: 2, versionId: 'v2', brief: 'Sums', url: 'https://preview', commit: 'abc' }],
    approvals: [{ id: 'approval' }], releases: [{ id: 'release' }], events: [], migrated: false,
  },
};

test("a command's detail keeps its listed row's statuses and gives the rest as the list does", () => {
  const listed = { id: 't1', version: 4, phase: 'building', stage: 'Question for you', state: 'Needs you', teamWork: { attention: { stage: 'Question for you', state: 'Needs you', waitingFor: null } } };
  const summary = summaryOf(detail, listed);
  assert.deepEqual({ phase: summary.phase, stage: summary.stage, state: summary.state, teamWork: summary.teamWork },
    { phase: 'building', stage: 'Question for you', state: 'Needs you', teamWork: listed.teamWork });
  assert.equal(summary.version, 5);
  assert.equal(summary.pinned, true);
  assert.deepEqual(summary.lastMessage, message('m2', 'Latest'));
  assert.deepEqual(summary.discussions, [{ id: 'd1', ownerId: 't1', parentId: null, title: 'Talk', handoff: '', pinned: false, lastMessage: message('m3', 'In talk') }]);
  assert.deepEqual(summary.records, {
    artifacts: [{ id: 'a1', documentId: 'a1', threadId: 't1', kind: 'brief', title: 'Brief', path: 'brief.md', status: 'draft', reviews: [], pinned: false, revision: 2, version: 3 }],
    prototypes: [{ id: 'preview', threadId: 't1', revision: 2, versionId: 'v2', brief: 'Sums' }],
  });
  for (const field of ['messages', 'members', 'permissions', 'lifecycle', 'jobs', 'approvedRevision'])
    assert.equal(field in summary, false, `${field} is detail-only`);
  assert.equal(newerThread(listed, summary), summary, 'the newer response replaces the row until the next poll');
});

test('a thread not listed yet takes its statuses from its detail', () => {
  const summary = summaryOf({ ...detail, messages: [] });
  assert.deepEqual({ phase: summary.phase, stage: summary.stage, state: summary.state, teamWork: summary.teamWork },
    { phase: 'review', stage: 'Release review', state: 'Needs you', teamWork: { attention: detail.teamWork.attention } });
  assert.equal(summary.lastMessage, null);
});

test("a poll at a command's version that moves only the phase still updates the row", () => {
  const listed = { id: 't1', version: 4, phase: 'building', stage: 'Question for you', state: 'Needs you', teamWork: { attention: { stage: 'Question for you', state: 'Needs you', waitingFor: null } } };
  const commanded = summaryOf(detail, listed);
  const polled = { ...commanded, phase: 'prototype' };
  const next = mergeThreadList([commanded], [polled]);
  assert.equal(next[0].phase, 'prototype');
  assert.equal(mergeThreadList(next, [{ ...polled }]), next, 'the same poll again changes nothing');
});

test('only returned rows accepted by version are successful list observations', () => {
  const retained = { id: 'tail', version: 1 };
  const created = { id: 'created', version: 1 };
  const previous = [{ ...running, version: 3 }, retained, created];
  const older = { ...done, version: 2 };
  assert.deepEqual(acceptedThreadObservations(previous, [older]), []);
  assert.deepEqual(acceptedThreadObservations(previous, []), []);
  const equal = { ...done, version: 3 };
  assert.deepEqual(acceptedThreadObservations(previous, [equal]), [equal]);
  assert.equal(mergeThreadList(previous, [equal, retained], ['created'])[1], equal);
});

test('same-version activity changes are accepted without changing listed statuses', () => {
  const active = { ...running, teamWork: { ...running.teamWork, activity: { kind: 'active' } } };
  const waiting = { ...active, teamWork: { ...active.teamWork, activity: { kind: 'waiting' } } };
  assert.deepEqual(acceptedThreadObservations([active], [waiting]), [waiting]);
  assert.equal(mergeThreadList([active], [waiting])[0], waiting);
});

test('pagination observes new rows but never discarded duplicate IDs', () => {
  const duplicate = { ...done, version: 9 };
  const added = { ...running, id: 't2' };
  assert.deepEqual(acceptedThreadObservations([running], [duplicate, added], true), [added]);
  assert.deepEqual(acceptedThreadObservations([running], [duplicate], true), []);
});

test('unlisted command summaries retain activity without adding unrelated detail fields', () => {
  const activity = { kind: 'starting', reason: 'dispatching', execution: null, observedAt: '2026-11-12T10:00:00Z' };
  const summary = summaryOf({ ...detail, teamWork: { ...detail.teamWork, activity } });
  assert.deepEqual(summary.teamWork, { attention: detail.teamWork.attention, activity });
  assert.equal('results' in summary.teamWork, false);
});

test('listed command summaries keep the list activity until a list response replaces it', () => {
  const activity = { kind: 'active', observedAt: '2026-11-12T10:00:00Z' };
  const listed = { ...running, teamWork: { ...running.teamWork, activity } };
  const commanded = summaryOf({ ...detail, teamWork: { ...detail.teamWork, activity: { ...activity, kind: 'terminal' } } }, listed);
  assert.equal(commanded.teamWork, listed.teamWork);
  assert.equal(commanded.teamWork.activity, activity);
});
