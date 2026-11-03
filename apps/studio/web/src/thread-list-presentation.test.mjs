import test from 'node:test';
import assert from 'node:assert/strict';
import { compareThreadGroups, recordTypeGroup, threadListPresentation } from './thread-list-presentation.mjs';
const owner = { title: 'Calculator', brief: 'Calculate everyday sums.', phase: 'discovery' };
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
  assert.equal(threadListPresentation(row, {}, {title:'Calculator'}).description, '');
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
test('description skips section headings in favor of document prose', () => {
  const child = { ...row, title: 'Brief', parentId: 'root', object: {kind:'artifact'} };
  assert.equal(threadListPresentation(child, {handoff:'# Brief\n\n## Scope\n\nSupport keyboard input.'}, owner).description, 'Support keyboard input.');
});
test('list groups follow one order: needs you, progress, then types; unknown last', () => {
  assert.deepEqual(['No action needed', 'Unknown', 'Question for you', 'In progress'].sort(compareThreadGroups), ['Question for you', 'In progress', 'No action needed', 'Unknown']);
  assert.deepEqual(['Threads', 'Initiatives', 'Goals'].sort(compareThreadGroups), ['Goals', 'Initiatives', 'Threads']);
  assert.equal(recordTypeGroup({ kind: 'measure' }), 'Goals');
  assert.equal(recordTypeGroup({ kind: 'initiative' }), 'Initiatives');
});
