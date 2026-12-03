import assert from 'node:assert/strict';
import test from 'node:test';
import { mergePolledPage, pollLimit, readCachedList, threadListUrl, writeCachedList } from './thread-list-cache.mjs';

test('a poll covers every loaded thread within the server limit', () => {
  assert.equal(pollLimit(0), 50);
  assert.equal(pollLimit(120), 120);
  assert.equal(pollLimit(900), 500);
});

test('a poll replaces the threads it covers and keeps loaded threads beyond it', () => {
  const previous = ['a', 'b', 'c', 'd'].map(id => ({ id }));
  assert.deepEqual(mergePolledPage(previous, [{ id: 'd' }, { id: 'a' }], 2).map(item => item.id), ['d', 'a', 'c']);
  assert.deepEqual(mergePolledPage(previous.slice(0, 2), [{ id: 'x' }], 2).map(item => item.id), ['x']);
});

test('the cached list keeps only summaries and survives blocked storage', () => {
  const store = new Map();
  const storage = { getItem: key => store.get(key) ?? null, setItem: (key, value) => store.set(key, value) };
  const summary = { id: 'a', title: 'A', discussions: [], records: { artifacts: [] } };
  writeCachedList(storage, 'o', 'p', [summary]);
  assert.deepEqual(readCachedList(storage, 'o', 'p'), [summary]);
  assert.deepEqual(readCachedList(storage, 'o', 'other'), [], 'each project keeps its own first page');
  store.set('thread-list:o:p', JSON.stringify([{ id: 'b', title: 'B' }]));
  assert.deepEqual(readCachedList(storage, 'o', 'p'), []);
  const blocked = { getItem() { throw Error('blocked'); }, setItem() { throw Error('blocked'); } };
  assert.deepEqual(readCachedList(blocked, 'o', 'p'), []);
  writeCachedList(blocked, 'o', 'p', [summary]);
});

test("the list asks the server for the open project's threads, a page at a time", () => {
  assert.equal(threadListUrl({ orgId: 'o 1', projectId: 'p', limit: 50 }), '/api/v1/threads?orgId=o+1&projectId=p&limit=50');
  assert.equal(threadListUrl({ orgId: 'o', projectId: 'p', limit: 50, cursor: 'a&b' }), '/api/v1/threads?orgId=o&projectId=p&limit=50&cursor=a%26b');
  assert.equal(threadListUrl({ orgId: 'o', projectId: '', limit: 50 }), '/api/v1/threads?orgId=o&limit=50', 'no open project lists the organization');
});
