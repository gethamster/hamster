import test from 'node:test';
import assert from 'node:assert/strict';
import { filterThreads, pickStatuses } from './threads.mjs';
const threads = [
 {id:'SYS-142', title:'Bring the first customer workspace online', project:'System', state:'Needs you', stage:'Waiting for your decision', summary:'Choose the workspace to use for the first live canary.'},
 {id:'SYS-139', title:'Keep conversations intact after reconnecting', project:'Discovery', state:'Working', stage:'Testing the reconnect fix', summary:'Checking that messages appear once, in the right order.'},
 {id:'SYS-128', title:'Find the evidence behind an alert', project:'Signals', state:'Done', stage:'Completed', summary:'Alerts now carry the relevant evidence and originating thread.'},
];
test('search matches title, project and concrete work case-insensitively', () => {
 assert.equal(filterThreads(threads, 'All', '  CANARY  ').length, 1);
 assert.ok(filterThreads(threads, 'All', 'Discovery').length > 0);
 assert.deepEqual(filterThreads(threads, 'All', 'unfindable'), []);
});
test('filters intersect with search without modifying fixtures', () => {
 const before = JSON.stringify(threads);
 for (const filter of ['Needs you', 'Working', 'Done']) assert.ok(filterThreads(threads, filter, '').every(t => t.state === filter));
 // A row with a status key filters by it.
 assert.deepEqual(filterThreads([{ title: 'a', state: 'Working', statusKey: 'idle' }, { title: 'b', state: 'Working', statusKey: 'waiting' }], ['idle'], '').map(t => t.title), ['a']);
 assert.deepEqual(filterThreads(threads, 'Done', 'canary'), []);
 assert.equal(JSON.stringify(threads), before);
});
test('search includes displayed descriptions without replacing summaries', () => {
 const row = {...threads[0], description: 'Keyboard shortcuts for calculations.'};
 const before = JSON.stringify(row);
 assert.equal(filterThreads([row], 'All', 'KEYBOARD').length, 1);
 assert.equal(filterThreads([row], 'Done', 'keyboard').length, 0);
 assert.equal(JSON.stringify(row), before);
});

test('Pinned filter includes pinned work regardless of status and respects search', () => {
  const items = [{id:'1', title:'Calculator', state:'Done', pinned:true}, {id:'2',title:'Brief',state:'Needs you',pinned:false}];
  assert.deepEqual(filterThreads(items, 'Pinned', '').map(item => item.id), ['1']);
  assert.equal(filterThreads(items, 'Pinned', 'brief').length, 0);
});
test('Open keeps every status but Done and Closed', () => {
  const items = [{id:'1',title:'a',state:'Working',statusKey:'in_progress'}, {id:'2',title:'b',state:'Done',statusKey:'done'}, {id:'3',title:'c',state:'Done',statusKey:'closed'}, {id:'4',title:'d',state:'Needs you'}];
  assert.deepEqual(filterThreads(items, ['open'], '').map(item => item.id), ['1','4']);
  assert.deepEqual(filterThreads(items, ['open'], 'd').map(item => item.id), ['4']);
});
test('Open leaves a finished thread out when its status arrives as a label', () => {
  const items = [{id:'1',title:'a',state:'Done'}, {id:'2',title:'b',state:'Closed'}, {id:'3',title:'c',state:'Working'}];
  assert.deepEqual(filterThreads(items, ['open'], '').map(item => item.id), ['3']);
});
test('a thread finished with no change merged stays out of Open', () => {
  // The server sends done_no_change for finished work whose commits were never merged; the row still reads Done.
  const items = [{id:'1',title:'a',state:'Done',statusKey:'done_no_change'}, {id:'2',title:'b',state:'Open',statusKey:'open'}];
  assert.deepEqual(filterThreads(items, ['open'], '').map(item => item.id), ['2']);
});
test('a thread that reads Closed from a stopped attention key stays out of Open', () => {
  // An older server sends `stopped` where a current one sends `closed`, and the row reads Closed.
  const items = [{id:'1',title:'a',state:'Open',statusKey:'stopped'}, {id:'2',title:'b',state:'Working',statusKey:'in_progress'}];
  assert.deepEqual(filterThreads(items, ['open'], '').map(item => item.id), ['2']);
});
test('a Done thread that still asks for Send for review stays out of Open, and Done lists it', () => {
  // Finished work whose commits were never sent for review, with the action still on the row.
  const action = {kind:'send_for_review',repositoryId:'repo-1',head:'a'.repeat(40)};
  const items = [{id:'1',title:'a',state:'Done',statusKey:'done',action}, {id:'2',title:'b',state:'Working',statusKey:'in_progress'}];
  assert.deepEqual(filterThreads(items, ['open'], '').map(item => item.id), ['2']);
  assert.deepEqual(filterThreads(items, ['done'], '').map(item => item.id), ['1']);
});
test('multiple status selections are combined and intersect with search', () => {
  const items = [{id:'1',title:'First',state:'Working'}, {id:'2',title:'Second',state:'Done'}, {id:'3',title:'Third',state:'Needs you',pinned:true}];
  assert.deepEqual(filterThreads(items,['Working','Done'],'').map(item=>item.id),['1','2']);
  assert.deepEqual(filterThreads(items,['Working','Pinned'],'third').map(item=>item.id),['3']);
  assert.equal(filterThreads(items,[],'').length,3);
});

import { filterByOwner, formatUpdated, sortThreads, threadHash, threadRoute } from './threads.mjs';
test('owner filter keeps the chosen creators and nothing is chosen keeps all', () => {
  const rows = [{id:'1',creatorId:'a'},{id:'2',creatorId:'b'},{id:'3',creatorId:null}];
  assert.deepEqual(filterByOwner(rows, ['a']).map(row => row.id), ['1']);
  assert.deepEqual(filterByOwner(rows, ['a','b']).map(row => row.id), ['1','2']);
  assert.equal(filterByOwner(rows, []).length, 3);
});
test('sort orders by updated time or title, puts rows without a time last and leaves the input alone', () => {
  const rows = [{title:'b',updatedAt:'2026-11-02T00:00:00Z'},{title:'a'},{title:'c',updatedAt:'2026-11-03T00:00:00Z'}];
  const before = JSON.stringify(rows);
  assert.deepEqual(sortThreads(rows, {key:'updated',direction:'desc'}).map(row => row.title), ['c','b','a']);
  assert.deepEqual(sortThreads(rows, {key:'updated',direction:'asc'}).map(row => row.title), ['b','c','a']);
  assert.deepEqual(sortThreads(rows, {key:'title',direction:'desc'}).map(row => row.title), ['c','b','a']);
  assert.equal(JSON.stringify(rows), before);
});
test('updated time reads as a short age with the full time for the tooltip', () => {
  const now = Date.parse('2026-11-24T12:00:00Z');
  assert.equal(formatUpdated('2026-11-24T11:59:30Z', now).short, 'Just now');
  assert.equal(formatUpdated('2026-11-24T11:55:00Z', now).short, '5m ago');
  assert.equal(formatUpdated('2026-11-24T09:00:00Z', now).short, '3h ago');
  assert.equal(formatUpdated('2026-11-21T12:00:00Z', now).short, '3d ago');
  assert.deepEqual(formatUpdated(undefined, now), {short:'',full:''});
});

test('status and owner sorts use the displayed values and keep equal rows stable', () => {
 const rows=[{title:'a',status:'Open',creator:'Zoe'},{title:'b',status:'In progress',creator:'Amy'},{title:'c',status:'Open',creator:'Amy'}];
 assert.deepEqual(sortThreads(rows,{key:'status',direction:'asc'}).map(row=>row.title),['b','a','c']);
 assert.deepEqual(sortThreads(rows,{key:'creator',direction:'desc'}).map(row=>row.title),['a','b','c']);
});

test('threadRoute and threadHash round-trip thread and optional document deep links', () => {
 const thread = '76bc04c9-9880-4a82-a9eb-41dd2a350a2c';
 const doc = '28f4858c-7ba5-4d29-ace6-71955e566dec';
 assert.deepEqual(threadRoute(`#thread=${thread}&doc=${doc}`), { thread, doc });
 assert.deepEqual(threadRoute(`#thread=${thread}`), { thread, doc: null });
 assert.deepEqual(threadRoute(`#thread=${thread}&doc=not-a-uuid`), { thread, doc: null });
 assert.deepEqual(threadRoute(`#doc=${doc}`), { thread: null, doc: null });
 assert.equal(threadHash({ thread, doc }), `thread=${thread}&doc=${doc}`);
 assert.equal(threadHash({ thread }), `thread=${thread}`);
});

test('Open stands alone in the status filter, and Pinned stays beside it', () => {
  assert.deepEqual(pickStatuses(['Pinned'], ['Pinned', 'open']), ['Pinned', 'open'], 'Pinned stays picked beside Open');
  assert.deepEqual(pickStatuses(['open'], ['open', 'Pinned']), ['Pinned', 'open'], 'Pinned picked on Open does not drop Open');
  assert.deepEqual(pickStatuses(['Pinned', 'open'], ['Pinned', 'done']), ['Pinned', 'done'], 'Pinned stays picked when another status replaces Open');
  assert.deepEqual(pickStatuses(['open'], ['open', 'needs_you']), ['needs_you'], 'another status replaces Open');
  assert.deepEqual(pickStatuses(['needs_you', 'done'], ['needs_you', 'done', 'open']), ['open'], 'Open replaces the others');
  assert.deepEqual(pickStatuses(['needs_you'], ['needs_you', 'done']), ['needs_you', 'done'], 'other statuses still combine');
  assert.deepEqual(pickStatuses(['open'], []), [], 'clearing leaves All statuses');
});
