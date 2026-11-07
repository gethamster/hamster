import test from 'node:test';
import assert from 'node:assert/strict';
import { recordAttentionState, recordStatusGroup, statusGroupOrder, threadListPresentation } from './thread-list-presentation.mjs';
import { compareTypeGroups, recordTypeGroup } from './thread-hierarchy-navigation.mjs';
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
    ['Question for you', [row('Question for you', 'Needs you')]],
  ]);
  assert.deepEqual(statusGroupOrder(grouped), ['Needs your input', 'Question for you', 'In progress', 'No action needed', 'Unknown']);
});
test('type groups follow the type table; records join goals and initiatives', () => {
  assert.deepEqual(['Threads', 'Briefs', 'Initiatives', 'Goals'].sort(compareTypeGroups), ['Goals', 'Initiatives', 'Briefs', 'Threads']);
  assert.equal(recordTypeGroup({ kind: 'measure' }), 'Goals');
  assert.equal(recordTypeGroup({ kind: 'initiative' }), 'Initiatives');
});
test('records join status groups by their state and rank with the threads', () => {
  const active = { data: { state: 'active' } }, achieved = { data: { state: 'achieved' } };
  assert.equal(recordStatusGroup(active), 'In progress');
  assert.equal(recordStatusGroup(achieved), 'Achieved');
  assert.equal(recordStatusGroup({ data: {} }), 'No action needed');
  const grouped = new Map([
    ['In progress', [{ state: 'Working' }, { state: recordAttentionState(active) }]],
    ['Achieved', [{ state: recordAttentionState(achieved) }]],
    ['Question for you', [{ state: 'Needs you' }]],
  ]);
  assert.deepEqual(statusGroupOrder(grouped), ['Question for you', 'In progress', 'Achieved']);
});
