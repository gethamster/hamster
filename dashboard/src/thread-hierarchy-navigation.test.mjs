import test from 'node:test';
import assert from 'node:assert/strict';
import { hierarchyNavigation, threadTypeGroup } from './thread-hierarchy-navigation.mjs';

test('organizational navigation projects roots without changing artifact ownership or saved parents', () => {
  const roots = [{ id: 'goal', threadKind: 'goal', parentThreadId: null }, { id: 'initiative', threadKind: 'initiative', parentThreadId: 'goal' }, { id: 'work', threadKind: 'work', parentThreadId: 'initiative' }];
  const artifact = { id: 'brief-doc', ownerId: 'work', parentId: 'work', object: { kind: 'artifact' } };
  const graph = [...roots.map(thread => ({ id: thread.id, ownerId: thread.id, parentId: null })), artifact];
  const projected = hierarchyNavigation(graph, roots);
  assert.equal(projected[2].parentId, 'initiative');
  assert.equal(projected[1].parentId, 'goal');
  assert.equal(graph[2].parentId, null);
  assert.strictEqual(projected[3], artifact);
  assert.equal(projected[3].ownerId, 'work');
});
test('type grouping identifies root roles while contextual conversations retain their types', () => {
  assert.equal(threadTypeGroup({ id: 'g', ownerId: 'g', threadKind: 'goal' }), 'Goals');
  assert.equal(threadTypeGroup({ id: 'i', ownerId: 'i', threadKind: 'initiative' }), 'Initiatives');
  assert.equal(threadTypeGroup({ id: 'w', ownerId: 'w' }), 'Briefs');
  assert.equal(threadTypeGroup({ id: 'a', ownerId: 'g', threadKind: 'goal', object: { kind: 'artifact' } }), 'Artifacts');
  assert.equal(threadTypeGroup({ id: 'c', ownerId: 'g', threadKind: 'goal' }), 'Threads');
});
