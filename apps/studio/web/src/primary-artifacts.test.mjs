import test from 'node:test';
import assert from 'node:assert/strict';
import { createThread, transition, encode, decode } from './workflow.mjs';
import { primaryArtifacts, currentBrief } from './primary-artifacts.mjs';
import { saveArtifactDraft } from './artifact-edits.mjs';
const doc = body => ({type:'doc',content:[{type:'paragraph',content:[{type:'text',text:body}]}]});
test('new threads have a persistent Brief, without empty Spec or Plan', () => {
  const t = createThread('Build a calculator', 'primary');
  assert.deepEqual(primaryArtifacts(t).map(a => a.label), ['Brief']);
  assert.deepEqual(primaryArtifacts(decode(encode([t]))[0]), primaryArtifacts(t));
});
test('roles survive renamed documents and build preserves the Brief identity and edited content', () => {
  const t = createThread('Original', 'edited');
  const id = primaryArtifacts(t)[0].id;
  const edited = saveArtifactDraft(t, id, {title:'Different title',body:'Revised scope',document:doc('Revised scope')});
  const built = transition(edited, 'build', 'owner');
  assert.deepEqual(primaryArtifacts(built).map(a=>a.label), ['Brief','Spec','Plan']);
  assert.equal(primaryArtifacts(built)[0].id, id);
  assert.equal(built.brief, 'Revised scope');
  assert.equal(currentBrief(built).body, 'Revised scope');
  assert.equal(built.records.artifacts.filter(a=>a.kind==='brief').length,1);
});
test('legacy discovery gains a Brief and discussion appends without losing document edits', () => {
  const t = createThread('Original', 'legacy');
  const legacy = {...t,records:{...t.records,artifacts:[]}};
  const restored = decode(encode([legacy]))[0];
  const id = primaryArtifacts(restored)[0].id;
  const edited = saveArtifactDraft(restored,id,{title:'Purpose',body:'Edited',document:doc('Edited')});
  const discussed = transition(edited,'message','owner','Support keyboard');
  assert.equal(currentBrief(discussed).body,'Edited\nSupport keyboard');
  assert.equal(currentBrief(discussed).title,'Purpose');
});
test('custom filenames never confer a primary role and an oversized Brief cannot corrupt thread storage', () => {
  const t = createThread('Original', 'bounded');
  const custom = {...t,jobs:{artifacts:[{id:'custom',kind:'custom',title:'Spec'}]}};
  assert.deepEqual(primaryArtifacts(custom).map(a=>a.label),['Brief']);
  const edited = saveArtifactDraft(t, primaryArtifacts(t)[0].id, {title:'Brief',body:'x'.repeat(4001),document:doc('x'.repeat(4001))});
  assert.throws(()=>transition(edited,'build','owner'),/4,000/);
  assert.ok(decode(encode([edited])));
});
test('a revised primary document wins over the original record with the same identity', () => {
  const t = createThread('Original', 'override');
  const original = t.records.artifacts[0];
  const revised = {...t,jobs:{artifacts:[{...original,title:'Renamed purpose',body:'New scope',version:2}]}};
  assert.equal(primaryArtifacts(revised)[0].id,original.id);
  assert.equal(currentBrief(revised).body,'New scope');
  assert.equal(transition(revised,'build','owner').brief,'New scope');
  assert.equal(t.records.artifacts[0].body,'Original');
});
