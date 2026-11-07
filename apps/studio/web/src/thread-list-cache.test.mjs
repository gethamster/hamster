import assert from 'node:assert/strict';
import test from 'node:test';
import { mergePolledPage, pollLimit, readCachedList, writeCachedList } from './thread-list-cache.mjs';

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
  writeCachedList(storage, 'o', [summary]);
  assert.deepEqual(readCachedList(storage, 'o'), [summary]);
  store.set('thread-list:o', JSON.stringify([{ id: 'b', title: 'B' }]));
  assert.deepEqual(readCachedList(storage, 'o'), []);
  const blocked = { getItem() { throw Error('blocked'); }, setItem() { throw Error('blocked'); } };
  assert.deepEqual(readCachedList(blocked, 'o'), []);
  writeCachedList(blocked, 'o', [summary]);
});
