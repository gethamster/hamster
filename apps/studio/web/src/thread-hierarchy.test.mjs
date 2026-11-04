import test from 'node:test';
import assert from 'node:assert/strict';
import { createThread, transition, addMember, encode, decode } from './workflow.mjs';
import { saveArtifactDraft, submitArtifactDraft } from './artifact-edits.mjs';
import { threadKind, parentThreadId, parentThreadIds, addThreadMembership, removeThreadMembership, moveThreadMembership, threadParents, validThreadHierarchy, updateThreadHierarchy, hierarchyParentCandidates, threadChildren, threadAncestors } from './thread-hierarchy.mjs';
const fixture = () => [createThread('Outcome','goal',{threadKind:'goal'}),createThread('Coordinate','initiative',{threadKind:'initiative',parentThreadId:'goal'}),createThread('Build','work',{parentThreadId:'initiative'})];

test('goal, initiative, work hierarchy navigates in both directions with optional grouping', () => {
  const threads = fixture();
  assert.equal(validThreadHierarchy(threads),true);
  assert.deepEqual(threadChildren(threads,'goal').map(t=>t.id),['initiative']);
  assert.deepEqual(threadAncestors(threads,'work').map(t=>t.id),['goal','initiative']);
  assert.deepEqual(hierarchyParentCandidates(threads,'work').map(t=>t.id),['initiative']);
  assert.deepEqual(hierarchyParentCandidates(threads,'initiative').map(t=>t.id),['goal']);
  assert.deepEqual(hierarchyParentCandidates(threads,'goal'),[]);
  const standalone = updateThreadHierarchy(threads,'work',{parentThreadId:null});
  assert.equal(parentThreadId(standalone[2]),null);
  assert.equal(parentThreadId(threads[2]),'initiative');
  assert.deepEqual(threadAncestors(standalone,'work'),[]);
});

test('reparent and classification reject missing, self, cycles, wrong levels and invalidated children', () => {
  const threads = fixture();
  for (const [id,change] of [['work',{parentThreadId:'missing'}],['work',{parentThreadId:'work'}],['goal',{parentThreadId:'work'}],['work',{parentThreadId:'goal'}],['initiative',{threadKind:'work'}],['goal',{threadKind:'initiative'}],['work',{threadKind:'strategy'}],['work',{ownerId:'goal'}]]) {
    assert.throws(()=>updateThreadHierarchy(threads,id,change));
  }
  assert.throws(()=>updateThreadHierarchy(threads,'missing',{parentThreadId:null}));
  assert.equal(validThreadHierarchy([...threads,threads[0]]),false);
  const other = createThread('Other coordination','other',{threadKind:'initiative'});
  const regrouped = updateThreadHierarchy([...threads,other],'work',{parentThreadId:'other'});
  assert.equal(parentThreadId(regrouped[2]),'other');
  assert.equal(regrouped[0],threads[0]);
});

test('schema 3 migration adds organization defaults while preserving owned artifacts and drafts', () => {
  const original = transition(transition(createThread('Original scope','old'),'build','owner'),'complete','owner');
  const artifactId = original.records.artifacts[0].id;
  const edited = saveArtifactDraft(original,artifactId,{title:'Purpose',body:'Revised scope',document:{type:'doc',content:[{type:'paragraph',content:[{type:'text',text:'Revised scope'}]}]}});
  const {threadKind: ignoredKind,parentThreadIds: ignoredParents,parentThreadId: ignoredParent,...legacy} = edited;
  const restored = decode(JSON.stringify({version:3,threads:[legacy]}));
  assert.equal(threadKind(restored[0]),'work');
  assert.equal(parentThreadId(restored[0]),null);
  assert.deepEqual(restored[0].records,edited.records);
  assert.deepEqual(restored[0].jobs,edited.jobs);
  const grouped = updateThreadHierarchy([...fixture().slice(0,2),restored[0]],'old',{parentThreadId:'initiative'});
  assert.equal(grouped[2].records,restored[0].records);
  assert.equal(grouped[2].jobs,restored[0].jobs);
  const roundTrip = decode(encode(grouped));
  assert.deepEqual(roundTrip[2].records.artifacts,restored[0].records.artifacts);
  assert.equal(roundTrip[2].records.artifacts[0].id,artifactId);
  assert.equal(roundTrip[1].records.artifacts.length,0);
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
  const { reconcileConversations, conversationForRecord, createConversation } = await import('./conversations.mjs');
  const { approveArtifact } = await import('./jobs.mjs');
  let work = transition(transition(createThread('Calculator','owned-work'),'build','owner'),'complete','owner');
  work = addMember(work,'Sam','reviewer');
  const reviewer = work.members.find(member=>member.name==='Sam').id;
  const artifactId = work.records.artifacts[0].id;
  work = saveArtifactDraft(work,artifactId,{title:'Calculator purpose',body:'Keyboard calculator',document:{type:'doc',content:[{type:'paragraph',content:[{type:'text',text:'Keyboard calculator'}]}]}});
  work = approveArtifact(submitArtifactDraft(work,artifactId,reviewer),artifactId,reviewer);
  const threads = [...fixture().slice(0,2),work];
  let graph = reconcileConversations([],threads);
  const artifact = conversationForRecord(graph,work.id,'artifact',artifactId);
  graph = createConversation(graph,{id:'edge-cases',ownerId:work.id,parentId:artifact.id,title:'Keyboard edge cases'});
  const other = createThread('Second initiative','other',{threadKind:'initiative'});
  const grouped = addThreadMembership(addThreadMembership([...threads,other],'initiative',work.id),'other',work.id);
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

test('memberships add idempotently, move only one relationship, and reject type mutation', () => {
  const base = [...fixture(),createThread('Other','other',{threadKind:'initiative'})];
  const added = addThreadMembership(base,'other','work');
  assert.deepEqual(parentThreadIds(added[2]),['initiative','other']);
  assert.equal(parentThreadId(added[2]),null);
  assert.deepEqual(threadParents(added,'work').map(t=>t.id),['initiative','other']);
  assert.deepEqual(addThreadMembership(added,'other','work'),added);
  assert.deepEqual(parentThreadIds(removeThreadMembership(added,'initiative','work')[2]),['other']);
  assert.deepEqual(parentThreadIds(moveThreadMembership(base,'initiative','other','work')[2]),['other']);
  assert.throws(()=>updateThreadHierarchy(base,'work',{threadKind:'initiative'}));
  assert.throws(()=>addThreadMembership(base,'work','goal'));
  assert.throws(()=>moveThreadMembership(base,'missing','other','work'));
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
  const invalid = [...restored,createThread('Other goal','other-goal',{threadKind:'goal'})];
  assert.throws(()=>addThreadMembership(invalid,'other-goal','initiative'));
  assert.deepEqual(parentThreadIds(moveThreadMembership(invalid,'goal','other-goal','initiative')[1]),['other-goal']);
});
