import test from 'node:test';
import assert from 'node:assert/strict';
import { threadKind, parentThreadId, parentThreadIds } from './thread-hierarchy.mjs';
const thread = (id, title, threadKind, parents = []) => ({ id, title, brief: title, threadKind, parentThreadIds: parents, revision: 0, messages: [], records: { artifacts: [], prototypes: [] } });
const fixture = () => [thread('goal','Outcome','goal'),thread('initiative','Coordinate','initiative',['goal']),thread('work','Build','work',['initiative'])];

test('a single membership names the parent; none or several name none', () => {
  const threads = fixture();
  assert.equal(parentThreadId(threads[2]),'initiative');
  assert.equal(parentThreadId({...threads[2], parentThreadIds: []}),null);
  assert.equal(parentThreadId({...threads[2], parentThreadIds: ['initiative','other']}),null);
  assert.equal(threadKind(threads[0]),'goal');
});

test('a thread saved before grouping is standalone work', () => {
  const legacy = { id: 'old', title: 'Original scope' };
  assert.equal(threadKind(legacy),'work');
  assert.equal(parentThreadId(legacy),null);
  assert.deepEqual(parentThreadIds(legacy),[]);
});

test('organizational regrouping preserves owned artifact conversations and contextual children', async () => {
  const { reconcileConversations, conversationForRecord } = await import('./conversations.mjs');
  const artifactId = 'owned-work:implementation:1';
  const work = {...thread('owned-work','Calculator','work'),revision:1,records:{artifacts:[{id:artifactId,kind:'implementation',title:'Implementation · v1',revision:1}],prototypes:[]}};
  const threads = [...fixture().slice(0,2),work];
  let graph = reconcileConversations([],threads);
  const artifact = conversationForRecord(graph,work.id,'artifact',artifactId);
  graph = [...graph,{id:'edge-cases',ownerId:work.id,parentId:artifact.id,title:'Keyboard edge cases',object:null,messages:[],recordIds:[],handoff:''}];
  const other = thread('other','Second initiative','initiative');
  const grouped = [...threads,other].map(thread => thread.id === work.id ? {...thread,parentThreadIds:['initiative','other']} : thread);
  const after = reconcileConversations(graph,grouped);
  const root = after.find(node=>node.id===work.id);
  assert.equal(root.ownerId,work.id);
  assert.equal(root.parentId,null);
  assert.deepEqual(conversationForRecord(after,work.id,'artifact',artifactId),artifact);
  assert.deepEqual(after.find(node=>node.id==='edge-cases'),graph.find(node=>node.id==='edge-cases'));
  assert.equal(conversationForRecord(after,'initiative','artifact',artifactId),undefined);
});


test('legacy scalar parents read as canonical memberships', () => {
  const legacy = fixture().map(thread => {
    const { parentThreadIds: ids, ...rest } = thread;
    return { ...rest, parentThreadId: ids[0] ?? null };
  });
  assert.deepEqual(legacy.map(parentThreadIds),[[],['goal'],['initiative']]);
  assert.deepEqual(legacy.map(parentThreadId),[null,'goal','initiative']);
});
