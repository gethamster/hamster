import test from 'node:test';
import assert from 'node:assert/strict';
import { statusGroupOrder, threadListPresentation, threadRows } from './thread-list-presentation.mjs';
const idle = { attention: { stage: 'Shape the idea', state: 'Needs you', waitingFor: null } };
const owner = { title: 'Calculator', brief: 'Calculate everyday sums.', phase: 'discovery', teamWork: idle };
const row = { title: 'Calculator', parentId: null, state: 'Needs you' };
test('root description uses grounded brief and discovery requests input', () => {
  assert.deepEqual(threadListPresentation(row, {}, owner), { description: owner.brief, status: 'Needs your input' });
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
  assert.equal(threadListPresentation({...row,state:'Done'}, {}, owner).status,'No action needed');
  assert.equal(threadListPresentation({...row,parentId:'root',state:'Working',object:{kind:'artifact'}}, {}, owner).status,'In progress');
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
  assert.equal(threadListPresentation({ ...row, state: 'Done', stage: 'Verified' }, {}, owner).status, 'No action needed');
});
test('description skips section headings in favor of document prose', () => {
  const child = { ...row, title: 'Brief', parentId: 'root', object: {kind:'artifact'} };
  assert.equal(threadListPresentation(child, {handoff:'# Brief\n\n## Scope\n\nSupport keyboard input.'}, owner).description, 'Support keyboard input.');
});
test('status groups follow the attention states every emitted stage maps to', () => {
  const row = (stage, state) => ({ stage, state });
  const grouped = new Map([
    ['No action needed', [row('Released', 'Done')]],
    ['In progress', [row('Execution in progress', 'Working')]],
    ['Needs your input', [row('Shape the idea', 'Needs you')]],
    ['Unknown', [row('?', undefined)]],
    ['Open', [row('Shape the idea', 'Open')]],
    ['Question for you', [row('Question for you', 'Needs you')]],
  ]);
  assert.deepEqual(statusGroupOrder(grouped), ['Needs your input', 'Question for you', 'In progress', 'Open', 'No action needed', 'Unknown']);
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
