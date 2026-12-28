import test from 'node:test';
import assert from 'node:assert/strict';
import { statusGroup, statusGroupOrder, statusTone, threadListPresentation, threadRows } from './thread-list-presentation.mjs';
const idle = { attention: { stage: 'Shape the idea', state: 'Needs you', waitingFor: null } };
const owner = { title: 'Calculator', brief: 'Calculate everyday sums.', phase: 'discovery', teamWork: idle };
const row = { title: 'Calculator', parentId: null, state: 'Needs you' };
test('root description uses grounded brief and discovery requests input', () => {
  assert.deepEqual(threadListPresentation(row, {}, owner), { description: owner.brief, status: 'Reply', statusKey: undefined, detail: '', action: null });
});
test('child descriptions skip duplicate headings and use document content', () => {
  const child = { ...row, title: 'Brief', parentId: 'root', object: {kind:'artifact'} };
  assert.equal(threadListPresentation(child, {handoff:'# Brief\n\nSupport keyboard input.'}, owner).description, 'Support keyboard input.');
});
test('rows without real context get no filler description', () => {
  assert.equal(threadListPresentation({...row,title:'Prototype',parentId:'root',object:{kind:'prototype'}}, {}, owner).description, '');
  assert.equal(threadListPresentation(row, {}, {title:'Calculator',teamWork:idle}).description, '');
});
test('statuses distinguish approval, incoming message, progress and no action', () => {
  assert.equal(threadListPresentation({...row,object:{kind:'artifact'}}, {}, owner).status,'Review needed');
  assert.equal(threadListPresentation({...row,stage:'New message'}, {}, owner).status,'New message');
  assert.equal(threadListPresentation({...row,state:'Working'}, {}, {...owner,phase:'building'}).status,'In progress');
  assert.equal(threadListPresentation({...row,state:'Done'}, {}, owner).status,'Done');
  assert.equal(threadListPresentation({...row,parentId:'root',state:'Working',object:{kind:'artifact'}}, {}, owner).status,'In progress');
});
test('Done needs completed work with no open change; stopped and no-change ends read as such', () => {
  const done = (key) => threadListPresentation({ ...row, state: 'Done' }, {}, { ...owner, teamWork: { attention: { key } } }).status;
  assert.equal(done('done'), 'Done');
  assert.equal(done('done_no_change'), 'Done');
  assert.equal(done('stopped'), 'Closed');
  assert.equal(done(undefined), 'Done');
  // Completed work with an open change is not Done: the server gives the change's own attention.
  const review = { ...owner, teamWork: { attention: { waitingFor: { kind: 'change_review', actionRequired: true } } } };
  assert.equal(threadListPresentation({ ...row, stage: 'Review the change' }, {}, review).status, 'Review the change');
  assert.equal(threadListPresentation({ ...row, state: 'Working', stage: 'Review the change' }, {}, owner).status, 'In progress');
  // No fallback reads "Needs your input" or "No action needed".
  assert.equal(threadListPresentation({ ...row, stage: 'Execution paused' }, {}, { ...owner, phase: 'building' }).status, 'Needs you');
  assert.equal(threadListPresentation({ ...row, stage: 'Waiting for your message' }, {}, { ...owner, phase: 'building' }).status, 'Reply');
});
test("the server's status names the label, reason and action of a root thread", () => {
  const status = { key: 'done', label: 'Done', detail: "Commits on this thread's branch were not sent for review", waitingOn: null, action: { kind: 'send_for_review', repositoryId: 'r', head: 'abc' } };
  const read = (extra) => threadListPresentation({ ...row, state: 'Done' }, {}, { ...owner, teamWork: { attention: { key: 'done_no_change', status, ...extra } } });
  assert.deepEqual(read(), { description: owner.brief, status: 'Done', statusKey: 'done', detail: status.detail, action: status.action });
  // Statuses never read the old words: Open and Not raised are gone.
  const waiting = { key: 'waiting', label: 'Waiting on Bo', detail: null, waitingOn: { id: 'u' }, action: { kind: 'nudge', recipientId: 'u' } };
  const result = threadListPresentation({ ...row, state: 'Working' }, {}, { ...owner, teamWork: { attention: { status: waiting } } });
  assert.equal(result.status, 'Waiting on Bo');
  assert.equal(result.action.kind, 'nudge');
});
test('only a thread closed as finished has the done mark, and its reason is said once', () => {
  const read = (reason, label, detail) => {
    const closed = { reason, note: null };
    const row_ = threadListPresentation(row, {}, { ...owner, teamWork: { attention: { status: { key: 'closed', label, detail, waitingOn: null, action: null, closed } } } });
    return [row_.status, row_.detail, statusTone(row_.statusKey, row_.closed)];
  };
  assert.deepEqual(read('finished', 'Closed', 'Finished'), ['Closed', 'Finished', 'done']);
  assert.deepEqual(read('replaced', 'Replaced', 'Replaced by “Next”'), ['Replaced', 'Replaced by “Next”', 'ended']);
  assert.deepEqual(read('dropped', 'Dropped', 'Dropped: Parked'), ['Dropped', 'Dropped: Parked', 'ended']);
});
test('waiting context keeps every name and the full question instead of the short status detail', () => {
  const names = ['Ada Lovelace', 'Bo Tester', 'Cy Reviewer', 'Dee Owner'];
  const message = 'Which option should we ship? '.repeat(8);
  const status = { key: 'waiting', label: 'Waiting on Ada Lovelace, Bo Tester and 2 others', detail: 'Question: Which option…',
    waitingOn: { id: 'u', members: names.map((name, id) => ({ id: String(id), name })) }, action: null };
  const result = threadListPresentation(row, {}, { ...owner, teamWork: { attention: { status, waitingFor: { message } } } });
  assert.equal(result.statusContext, `Waiting on ${names.join(', ')} · ${message}`);
});
test('each status key sorts into one of five groups, shown in a fixed order', () => {
  assert.deepEqual(['needs_you', 'failed', 'waiting', 'in_progress', 'idle', 'not_started', 'done', 'closed', 'stopped'].map(statusGroup),
    ['Needs you', 'Needs you', 'Waiting on others', 'In progress', 'In progress', 'In progress', 'Done', 'Closed', 'Closed']);
  assert.equal(statusGroup('a-key-from-a-newer-server'), 'In progress');
  assert.deepEqual(statusGroupOrder(new Map([['Done', []], ['In progress', []], ['Needs you', []], ['Waiting on others', []]])), ['Needs you', 'Waiting on others', 'In progress', 'Done']);
});
test('a record thread waits for nobody: in progress while worked on, open while quiet', () => {
  // Foundry, 2026-11-24: "A quieter thread timeline" (phase discovery, stage "Shape the idea", waitingFor null)
  // read "Needs your input" while a local session built it.
  const record = { ...owner, teamWork: { attention: { stage: 'In progress', state: 'Working', waitingFor: null } } };
  assert.equal(threadListPresentation({ ...row, stage: 'In progress', state: 'Working' }, {}, record).status, 'In progress');
  const quiet = { ...owner, teamWork: { attention: { stage: 'Shape the idea', state: 'Open', waitingFor: null } } };
  assert.equal(threadListPresentation({ ...row, stage: 'Shape the idea', state: 'Open' }, {}, quiet).status, 'Open');
});
test('team work that needs a person names the action', () => {
  const work = { ...owner, teamWork: { attention: { waitingFor: { kind: 'coding_subscription', actionRequired: true } } } };
  assert.equal(threadListPresentation({ ...row, stage: 'Connect a coding subscription' }, {}, work).status, 'Connect a coding subscription');
  assert.equal(threadListPresentation({ ...row, state: 'Working', stage: 'Execution in progress' }, {}, work).status, 'In progress');
});
test("a summary's open execution question for the viewer is shown as it is worded", () => {
  assert.equal(threadListPresentation({ ...row, stage: 'Question for you' }, {}, { ...owner, phase: 'building' }).status, 'Question for you');
  // Release statuses are read live with the detail and shown by its panels, not by rows.
  assert.equal(threadListPresentation({ ...row, state: 'Done', stage: 'Verified' }, {}, owner).status, 'Done');
});
test('description skips section headings in favor of document prose', () => {
  const child = { ...row, title: 'Brief', parentId: 'root', object: {kind:'artifact'} };
  assert.equal(threadListPresentation(child, {handoff:'# Brief\n\n## Scope\n\nSupport keyboard input.'}, owner).description, 'Support keyboard input.');
});
test('status groups follow the attention states every emitted stage maps to', () => {
  const row = (stage, state) => ({ stage, state });
  const grouped = new Map([
    ['Done', [row('Released', 'Done')]],
    ['In progress', [row('Execution in progress', 'Working')]],
    ['Reply', [row('Shape the idea', 'Needs you')]],
    ['Unknown', [row('?', undefined)]],
    ['Open', [row('Shape the idea', 'Open')]],
    ['Question for you', [row('Question for you', 'Needs you')]],
  ]);
  assert.deepEqual(statusGroupOrder(grouped), ['In progress', 'Done', 'Reply', 'Unknown', 'Open', 'Question for you']);
});
test('the threads page lists only threads: a thread\'s documents, prototypes and discussions are not rows', () => {
  // Foundry, 2026-11-24: each thread's knowledge documents ("Result: …" notes, lessons, decisions) listed as rows.
  const rows = [
    { id: 't1', ownerId: 't1', parentId: null, object: null },
    { id: 'a1', ownerId: 't1', parentId: 't1', object: { kind: 'artifact', recordId: 'doc-result' } },
    { id: 'p1', ownerId: 't1', parentId: 't1', object: { kind: 'prototype', recordId: 'preview' } },
    { id: 'd1', ownerId: 't1', parentId: 't1', object: null },
    { id: 't2', ownerId: 't2', parentId: null, object: null },
  ];
  assert.deepEqual(threadRows(rows).map((row) => row.id), ['t1', 't2']);
});
