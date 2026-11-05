import test from 'node:test';
import assert from 'node:assert/strict';
import { createThread, transition, addMember, encode, decode } from './workflow.mjs';
import { threadKind, parentThreadId, parentThreadIds, threadParents, validThreadHierarchy, threadChildren } from './thread-hierarchy.mjs';
const fixture = () => [createThread('Outcome','goal',{threadKind:'goal'}),createThread('Coordinate','initiative',{threadKind:'initiative',parentThreadId:'goal'}),createThread('Build','work',{parentThreadId:'initiative'})];

test('goal, initiative, work hierarchy navigates in both directions with optional grouping', () => {
  const threads = fixture();
  assert.equal(validThreadHierarchy(threads),true);
  assert.equal(validThreadHierarchy([...threads,threads[0]]),false);
  assert.deepEqual(threadChildren(threads,'goal').map(t=>t.id),['initiative']);
  const standalone = threads.map(thread => thread.id === 'work' ? {...thread, parentThreadIds: []} : thread);
  assert.equal(parentThreadId(standalone[2]),null);
  assert.equal(parentThreadId(threads[2]),'initiative');
  assert.deepEqual(threadParents(standalone,'work'),[]);
});


test('schema 3 migration adds organization defaults while preserving owned artifacts and drafts', () => {
  const original = transition(transition(createThread('Original scope','old'),'build','owner'),'complete','owner');
  const artifactId = original.records.artifacts[0].id;
  const edited = {...original, jobs: {context: [], artifacts: [], build: {mode:'new',app:'',repository:''}, secondApprover:'', signoffs:[], documentDrafts:[{artifactId,title:'Purpose',body:'Revised scope',document:{type:'doc',content:[{type:'paragraph',content:[{type:'text',text:'Revised scope'}]}]},updatedAt:'2026-10-01T16:00:00.000Z'}]}};
  const {threadKind: ignoredKind,parentThreadIds: ignoredParents,parentThreadId: ignoredParent,...legacy} = edited;
  const restored = decode(JSON.stringify({version:3,threads:[legacy]}));
  assert.equal(threadKind(restored[0]),'work');
  assert.equal(parentThreadId(restored[0]),null);
  assert.deepEqual(restored[0].records,edited.records);
  assert.deepEqual(restored[0].jobs,edited.jobs);
  const roundTrip = decode(encode(restored));
  assert.deepEqual(roundTrip[0].records.artifacts,restored[0].records.artifacts);
  assert.equal(roundTrip[0].records.artifacts[0].id,artifactId);
});

test('invalid persisted hierarchy is rejected rather than silently detached or reclassified', () => {
  const threads = fixture();
  for (const changes of [{threadKind:null},{threadKind:'project'},{parentThreadIds:42},{parentThreadIds:['missing']},{parentThreadIds:['initiative','initiative']}]) {
    const invalid = threads.map(t=>t.id==='work'?{...t,...changes}:t);
    assert.equal(decode(JSON.stringify({version:3,threads:invalid})),null);
    assert.throws(()=>encode(invalid));
  }
  assert.deepEqual(decode(encode(threads)).map(t=>[t.threadKind,t.parentThreadIds]),[['goal',[]],['initiative',['goal']],['work',['initiative']]]);
  assert.throws(()=>createThread('Bad','bad',{threadKind:'project'}));
  assert.throws(()=>createThread('Bad','bad',{threadKind:'goal',parentThreadId:'initiative'}));
});

test('organizational regrouping preserves reviewed artifact conversations and contextual children', async () => {
  const { reconcileConversations, conversationForRecord } = await import('./conversations.mjs');
  let work = transition(transition(createThread('Calculator','owned-work'),'build','owner'),'complete','owner');
  work = addMember(work,'Sam','reviewer');
  const reviewer = work.members.find(member=>member.name==='Sam').id;
  const artifactId = work.records.artifacts[0].id;
  const at = '2026-10-01T16:00:00.000Z';
  const previous = {id:artifactId,title:'Original',body:'Original',approverId:reviewer,status:'draft',reviews:[],at,version:1};
  work = {...work,jobs:{context:[],build:{mode:'new',app:'',repository:''},secondApprover:'',signoffs:[],artifacts:[{id:artifactId,title:'Calculator purpose',body:'Keyboard calculator',approverId:reviewer,status:'approved',version:2,versions:[previous],at,approvedAt:at,reviews:[{reviewerId:reviewer,version:2,status:'approved',at,approvedAt:at}]}]}};
  const threads = [...fixture().slice(0,2),work];
  let graph = reconcileConversations([],threads);
  const artifact = conversationForRecord(graph,work.id,'artifact',artifactId);
  graph = [...graph,{id:'edge-cases',ownerId:work.id,parentId:artifact.id,title:'Keyboard edge cases',object:null,messages:[],recordIds:[],handoff:''}];
  const other = createThread('Second initiative','other',{threadKind:'initiative'});
  const grouped = [...threads,other].map(thread => thread.id === work.id ? {...thread,parentThreadIds:['initiative','other']} : thread);
  const restored = decode(encode(grouped));
  const after = reconcileConversations(graph,restored);
  const root = after.find(node=>node.id===work.id);
  assert.equal(root.ownerId,work.id);
  assert.equal(root.parentId,null);
  assert.deepEqual(conversationForRecord(after,work.id,'artifact',artifactId),artifact);
  assert.deepEqual(after.find(node=>node.id==='edge-cases'),graph.find(node=>node.id==='edge-cases'));
  assert.deepEqual(restored[2].jobs.artifacts,work.jobs.artifacts);
  assert.equal(restored[2].jobs.artifacts[0].status,'approved');
  assert.equal(restored[2].jobs.artifacts[0].version,2);
  assert.equal(restored[2].jobs.artifacts[0].versions.length,1);
  assert.equal(conversationForRecord(after,'initiative','artifact',artifactId),undefined);
});


test('legacy scalar parents migrate to canonical memberships without changing owned state', () => {
  const legacy = fixture().map(thread => {
    const { parentThreadIds: ids, ...rest } = thread;
    return { ...rest, parentThreadId: ids[0] ?? null };
  });
  const restored = decode(JSON.stringify({version:3,threads:legacy}));
  assert.deepEqual(restored.map(thread=>thread.parentThreadIds),[[],['goal'],['initiative']]);
  assert.ok(restored.every(thread=>!('parentThreadId' in thread)));
  assert.deepEqual(restored.map(thread=>thread.records),legacy.map(thread=>thread.records));

});
