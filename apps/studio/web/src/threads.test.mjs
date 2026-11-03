import test from 'node:test';
import assert from 'node:assert/strict';
import { threads, filterThreads, selectedThread } from './threads.mjs';
test('search matches title, project and concrete work case-insensitively', () => {
 assert.equal(filterThreads(threads, 'All', '  CANARY  ').length, 1);
 assert.ok(filterThreads(threads, 'All', 'Discovery').length > 0);
 assert.deepEqual(filterThreads(threads, 'All', 'unfindable'), []);
});
test('filters intersect with search without modifying fixtures', () => {
 const before = JSON.stringify(threads);
 for (const filter of ['Needs you', 'Working', 'Done']) assert.ok(filterThreads(threads, filter, '').every(t => t.state === filter));
 assert.deepEqual(filterThreads(threads, 'Done', 'canary'), []);
 assert.equal(JSON.stringify(threads), before);
});
test('selection survives filtering when visible and falls back when hidden', () => {
 assert.equal(selectedThread(threads, threads[2].id).id, threads[2].id);
 assert.equal(selectedThread(threads, 'missing').id, threads[0].id);
 assert.equal(selectedThread([], 'missing'), null);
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
test('multiple status selections are combined and intersect with search', () => {
  const items = [{id:'1',title:'First',state:'Working'}, {id:'2',title:'Second',state:'Done'}, {id:'3',title:'Third',state:'Needs you',pinned:true}];
  assert.deepEqual(filterThreads(items,['Working','Done'],'').map(item=>item.id),['1','2']);
  assert.deepEqual(filterThreads(items,['Working','Pinned'],'third').map(item=>item.id),['3']);
  assert.equal(filterThreads(items,[],'').length,3);
});
