import test from 'node:test';
import assert from 'node:assert/strict';
import { canonicalStorageKey, migrateStorage } from './storage-migration.mjs';
const user = '12345678-1234-4234-8234-123456789abc';
const op = '87654321-4321-4321-8321-cba987654321';
function memory(entries) {
  const values = new Map(entries);
  return { values, get length() { return values.size; }, key: i => [...values.keys()][i] ?? null,
    getItem: key => values.get(key) ?? null, setItem: (key, value) => values.set(key, value), removeItem: key => values.delete(key) };
}
test('preserves exact pending command, decision and operation identities', () => {
  const command = JSON.stringify({ operationId: op, expectedVersion: 8, action: 'rename', payload: { title: 'Draft' } });
  const decision = JSON.stringify({ operationId: 'response:original-1', decision: 'approve' });
  const operation = JSON.stringify({ operationId: op, value: { label: 'Connection' } });
  const storage = memory([['previous:' + user + ':pending:[1]', command], ['previous:' + user + ':decision:choice', decision], ['previous:' + user + ':operation:add', operation]]);
  migrateStorage(storage);
  assert.equal(storage.getItem(`studio:${user}:pending:[1]`), command);
  assert.equal(storage.getItem(`studio:${user}:decision:choice`), decision);
  assert.equal(storage.getItem(`studio:${user}:operation:add`), operation);
  assert.equal(storage.length, 3);
  storage.removeItem(`studio:${user}:pending:[1]`);
  migrateStorage(storage);
  assert.equal(storage.getItem(`studio:${user}:pending:[1]`), null);
});
test('preserves drafts, view state and global and user preferences', () => {
  const entries = [['previous:draft:["user","thread"]', 'Unsent text'], ['previous.appearance', 'dark'],
    ['previous-sidebar', 'collapsed'], ['previous:panels:v1:thread', '["a","b"]'],
    ['previous-thread-view:' + user + ':thread', '{"view":"notes","draft":"Unsent","scroll":42}'],
    ['previous:' + user + ':previous.thread-list', '{"view":"tree","type":"goal"}']];
  const storage = memory(entries); migrateStorage(storage);
  assert.equal(storage.getItem('studio:draft:["user","thread"]'), 'Unsent text');
  assert.equal(storage.getItem('studio.appearance'), 'dark');
  assert.equal(storage.getItem('studio-sidebar'), 'collapsed');
  assert.equal(storage.getItem('studio:panels:v1:thread'), '["a","b"]');
  assert.equal(storage.getItem(`studio-thread-view:${user}:thread`), entries[4][1]);
  assert.equal(storage.getItem(`studio:${user}:studio.thread-list`), entries[5][1]);
});
test('does not overwrite newer canonical values or consume unrelated records', () => {
  const storage = memory([['previous.appearance', 'light'], ['studio.appearance', 'dark'], ['other:pending:x', '{}'], ['previous:draft:not-json', 'text']]);
  migrateStorage(storage);
  assert.equal(storage.getItem('studio.appearance'), 'dark');
  assert.equal(storage.getItem('previous.appearance'), null);
  assert.equal(storage.getItem('studio:migration-archive:previous.appearance'), 'light');
  assert.equal(storage.getItem('other:pending:x'), '{}');
  assert.equal(canonicalStorageKey('previous:draft:not-json', 'text'), null);
});
test('retains source on failed write and rejects ambiguous pending records', () => {
  const source = `previous:${user}:operation:add`;
  const raw = JSON.stringify({ operationId: op, value: {} });
  const storage = memory([[source, raw]]);
  storage.setItem = () => { throw new Error('quota'); };
  assert.throws(() => migrateStorage(storage), /quota/);
  assert.equal(storage.getItem(source), raw);
  const conflicting = memory([[source, raw], [`older:${user}:operation:add`, JSON.stringify({ operationId: user, value: {} })]]);
  assert.throws(() => migrateStorage(conflicting), /Conflicting/);
  assert.equal(conflicting.length, 2);
});
