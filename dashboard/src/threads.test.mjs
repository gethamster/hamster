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
