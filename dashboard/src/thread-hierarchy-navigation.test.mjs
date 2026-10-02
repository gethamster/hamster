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

test('tree keeps matching paths, repeated brief identity, and standalone threads', async () => {
  const { threadTree } = await import('./thread-hierarchy-navigation.mjs');
  const roots = [{id:'g',threadKind:'goal'}, {id:'i',threadKind:'initiative',parentThreadIds:['g']}, {id:'j',threadKind:'initiative'}, {id:'w',parentThreadIds:['i','j']},{id:'alone'}];
  const tree = threadTree(roots);
  assert.deepEqual(tree.map(row=>[row.id,row.depth]),[['g',0],['i',1],['w',2],['j',0],['w',1],['alone',0]]);
  assert.equal(new Set(tree.map(row=>row.key)).size,tree.length);
  assert.strictEqual(tree[2].thread,tree[4].thread);
  const filtered = threadTree(roots,new Set(['w']));
  assert.deepEqual(filtered.map(row=>[row.id,row.context]),[['g',true],['i',true],['w',false],['j',true],['w',false]]);
  assert.deepEqual(threadTree(roots,new Set(['alone'])).map(row=>row.id),['alone']);
});
