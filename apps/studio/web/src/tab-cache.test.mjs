import assert from 'node:assert/strict';
import test from 'node:test';
import { MAX_CHARS, clearTabCaches, tabCache } from './tab-cache.mjs';

const slot = { name: 'thread', version: 1 };
const memory = () => {
  const store = new Map();
  return {
    store, get length() { return store.size; }, key: index => [...store.keys()][index] ?? null,
    getItem: key => store.get(key) ?? null, setItem: (key, value) => store.set(key, value), removeItem: key => store.delete(key),
  };
};

test('a slot keeps one record, for its own id and user', () => {
  const storage = memory();
  const cache = tabCache('u', storage);
  cache.write(slot, 't', { title: 'T' });
  assert.deepEqual(cache.read(slot, 't'), { title: 'T' });
  assert.equal(cache.read(slot, 'other'), null);
  assert.equal(tabCache('someone-else', storage).read(slot, 't'), null);
  cache.write(slot, 'v', { title: 'V' });
  assert.equal(cache.read(slot, 't'), null, 'writing another id replaces the record');
});

test('a record of another version or of another shape is dropped', () => {
  const storage = memory();
  const cache = tabCache('u', storage);
  cache.write({ name: 'thread', version: 1 }, 't', { title: 'T' });
  assert.deepEqual(cache.read({ name: 'thread', version: 1 }, 't'), { title: 'T' }, 'a deploy that keeps the version keeps the record');
  assert.equal(cache.read({ name: 'thread', version: 2 }, 't'), null, 'a raised version drops older records');
  assert.equal(storage.length, 0);
  cache.write(slot, 't', { title: 'T' });
  assert.equal(cache.read({ ...slot, valid: value => Array.isArray(value.messages) }, 't'), null, 'an invalid copy is not shown');
  assert.equal(storage.length, 0, 'and is dropped');
  cache.write(slot, 't', { title: 'T' });
  assert.equal(cache.read({ ...slot, valid: value => value.records.artifacts.length >= 0 }, 't'), null, 'a throwing check fails');
});

test('a value too large to keep drops the slot instead of keeping an older copy', () => {
  const storage = memory();
  const cache = tabCache('u', storage);
  cache.write(slot, 't', { title: 'old' });
  cache.write(slot, 't', { body: 'x'.repeat(MAX_CHARS) });
  assert.equal(cache.read(slot, 't'), null);
});

test('a failed write drops the older copy', () => {
  const storage = memory();
  const cache = tabCache('u', storage);
  cache.write(slot, 't', { title: 'old' });
  storage.setItem = () => { throw Error('QuotaExceededError'); };
  cache.write(slot, 't', { title: 'new' });
  assert.equal(cache.read(slot, 't'), null);
});

test('forget drops only the matching record', () => {
  const cache = tabCache('u', memory());
  cache.write(slot, 't', {});
  cache.forget(slot, 'other');
  assert.deepEqual(cache.read(slot, 't'), {});
  cache.forget(slot, 't');
  assert.equal(cache.read(slot, 't'), null);
});

test('sign-out clears every cached record and nothing else', () => {
  const storage = memory();
  tabCache('u', storage).write(slot, 't', {});
  tabCache('w', storage).write({ name: 'conversation', version: 1 }, 'c', []);
  storage.setItem('studio:u:thread-list:o', '[]');
  clearTabCaches(storage);
  assert.deepEqual([...storage.store.keys()], ['studio:u:thread-list:o']);
});

test('blocked or corrupt storage keeps nothing and throws nothing', () => {
  const blocked = { length: 0, key() { throw Error('blocked'); }, getItem() { throw Error('blocked'); }, setItem() { throw Error('blocked'); }, removeItem() { throw Error('blocked'); } };
  const cache = tabCache('u', blocked);
  cache.write(slot, 't', {});
  assert.equal(cache.read(slot, 't'), null);
  cache.forget(slot, 't');
  clearTabCaches(blocked);
  const corrupt = memory();
  corrupt.store.set('studio:u:cache:thread', '{');
  assert.equal(tabCache('u', corrupt).read(slot, 't'), null);
  assert.equal(corrupt.length, 0, 'a corrupt record is dropped');
});
