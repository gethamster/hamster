import test from 'node:test';
import assert from 'node:assert/strict';
import { lifecycleFor, updateLifecycle, validateLifecycle, advanceLocalLifecycle, calculatorLifecycleScenario } from './lifecycle.mjs';
const thread = {id:'example',revision:1,brief:'Calculate',members:[{id:'owner',name:'You',role:'owner'},{id:'sam',name:'Sam',role:'reviewer'}]};
const act = (t,type,rest={}) => updateLifecycle(t,{type,...(['release/deployed','release/verify'].includes(type) ? {versionId:lifecycleFor(t).currentVersionId} : {}),...rest});
function approved(policy='auto') {
 let t=act(thread,'preview/update',{status:'ready',checks:[{id:'acceptance',label:'Acceptance',status:'passed'}]});
 t=act(t,'release/policy',{policy});
 for(const actorId of ['owner','sam']) t=act(t,'review/record',{actorId,decision:'approved'});
 return t;
}
test('routes questions to owner fallback, reassigns and answers without mutating',()=>{
 const t=act(thread,'question/add',{id:'q',text:'Which behavior?',assigneeId:'missing'});
 assert.equal(t.lifecycle.questions[0].assigneeId,'owner'); assert.equal(thread.lifecycle,undefined);
 const reassigned=act(t,'question/reassign',{id:'q',assigneeId:'sam'});
 assert.throws(()=>act(reassigned,'question/answer',{id:'q',actorId:'owner',answer:'Yes'}));
 assert.equal(act(reassigned,'question/answer',{id:'q',actorId:'sam',answer:'Use decimals'}).lifecycle.questions[0].status,'answered');
});
test('approvals bind immutable versions and release needs passing checks',()=>{
 let t=approved(); assert.equal(t.lifecycle.release.status,'deploying');
 t=act(t,'version/create',{description:'Revise calculator'});
 assert.equal(t.lifecycle.reviews.length,2); assert.equal(t.lifecycle.release.status,'awaiting-approval');
 assert.notEqual(t.lifecycle.reviews[0].versionId,t.lifecycle.currentVersionId);
 assert.throws(()=>act(t,'release/start'));
});
test('hold and manual do not auto deploy; verification is distinct',()=>{
 let t=approved('hold'); assert.equal(t.lifecycle.release.status,'held');
 assert.throws(()=>act(t,'release/start'));
 t=act(t,'release/policy',{policy:'manual'}); assert.equal(t.lifecycle.release.status,'ready');
 t=act(t,'release/start'); assert.equal(t.lifecycle.release.status,'deploying');
 t=act(t,'release/deployed'); assert.equal(t.lifecycle.release.status,'verifying');
 t=act(t,'release/verify',{passed:false,evidence:'Smoke failed'}); assert.equal(t.lifecycle.release.status,'recovery-required');
 assert.throws(()=>act(t,'release/verify',{passed:true}));
});
test('events deduplicate and serializable state validates',()=>{
 const t=act(thread,'question/add',{eventId:'event-1',text:'Which behavior?'});
 assert.deepEqual(act(t,'question/add',{eventId:'event-1',text:'Which behavior?'}),t);
 assert.equal(validateLifecycle(JSON.parse(JSON.stringify(t.lifecycle))),true);
 assert.equal(validateLifecycle({...t.lifecycle,currentVersionId:'missing'}),false);
});
test('preview findings block release; scope changes route a question',()=>{
 let t=act(act(thread,'preview/update',{status:'ready',checks:[{id:'acceptance',label:'Acceptance',status:'passed'}]}),'finding/add',{id:'f',title:'Decimal failure',stage:'preview',scope:'changed',evidence:'0.1 + 0.2'});
 assert.equal(t.lifecycle.questions.length,1);
 for(const actorId of ['owner','sam']) t=act(t,'review/record',{actorId,decision:'approved'});
 assert.equal(t.lifecycle.release.status,'awaiting-approval');
 t=act(t,'finding/resolve',{id:'f',resolution:'Fixed and checked'});
 assert.equal(t.lifecycle.release.status,'awaiting-approval');
 const q=t.lifecycle.questions[0]; t=act(t,'question/answer',{id:q.id,actorId:q.assigneeId,answer:'Proceed with fix'});
 assert.equal(t.lifecycle.release.status,'deploying');
});
test('calculator fixture preserves failure and fix while current version is ready',()=>{
 const l=lifecycleFor({...thread,id:'DEMO-CALCULATOR',revision:2});
 assert.equal(l.versions.length,2); assert.equal(l.versions[0].preview.status,'failed');
 assert.equal(l.versions[1].preview.status,'ready'); assert.equal(l.findings[0].status,'resolved');
});

test('local calculator receipts advance deployment separately and are idempotent',()=>{
 let t={...approved(),id:'DEMO-CALCULATOR'};
 t=advanceLocalLifecycle(t); assert.equal(t.lifecycle.release.status,'verifying');
 t=advanceLocalLifecycle(t); assert.equal(t.lifecycle.release.status,'verified');
 assert.deepEqual(advanceLocalLifecycle(t),t);
});
test('scoped remediation creates a new reviewable version; scope changes cannot auto fix',()=>{
 let t=act(thread,'finding/add',{id:'f',title:'Decimals',stage:'preview'});
 t=act(t,'finding/fix',{id:'f'}); assert.equal(t.lifecycle.currentVersionId,'v2');
 assert.equal(t.lifecycle.findings[0].remediationVersionId,'v2');
 let other=act(thread,'finding/add',{id:'f',title:'Scope',stage:'preview',scope:'changed'});
 assert.throws(()=>act(other,'finding/fix',{id:'f'}));
});

test('new failing finding blocks successful verification',()=>{
 let t=act(approved(),'release/deployed');
 t=act(t,'finding/add',{id:'smoke',title:'Smoke failure',stage:'release'});
 assert.throws(()=>act(t,'release/verify',{passed:true}));
 assert.throws(()=>act(t,'review/remove',{actorId:'owner'}));
});
test('calculator scoped fix obtains preview receipts but needs fresh reviews',()=>{
 let t={...thread,id:'DEMO-CALCULATOR'};
 t=calculatorLifecycleScenario(t,'preview-failure');
 t=act(t,'finding/fix',{id:'calculator-fixture-decimal'}); t=advanceLocalLifecycle(t);
 assert.equal(t.lifecycle.versions.at(-1).preview.status,'ready');
 assert.equal(t.lifecycle.findings.find(item=>item.id==='calculator-fixture-decimal').status,'resolved');
 assert.equal(t.lifecycle.release.status,'awaiting-approval');
 assert.equal(validateLifecycle(t.lifecycle),true);
});
test('alternate local scenarios are valid and do not add approvals',()=>{
 const t={...thread,id:'DEMO-CALCULATOR'};
 for(const scenario of ['question','held','recovery']) {
  const next=calculatorLifecycleScenario(t,scenario);
  assert.equal(validateLifecycle(next.lifecycle),true);
  assert.equal(next.lifecycle.reviews.length,0);
 }
});

test('new versions inherit unresolved gates without rewriting original attribution',()=>{
 let t=act(thread,'question/add',{id:'q',text:'Scope decision?'});
 t=act(t,'finding/add',{id:'f',title:'Failure',stage:'preview'});
 t=act(t,'version/create',{description:'A revision'});
 t=act(t,'preview/update',{status:'ready',checks:[{id:'acceptance',label:'Acceptance',status:'passed'}]});
 for(const actorId of ['owner','sam']) t=act(t,'review/record',{actorId,decision:'approved'});
 assert.equal(t.lifecycle.release.status,'awaiting-approval');
 assert.equal(t.lifecycle.questions[0].versionId,'v1');
 assert.equal(t.lifecycle.findings[0].versionId,'v1');
 t=act(t,'finding/resolve',{id:'f',resolution:'Addressed'});
 assert.equal(t.lifecycle.release.status,'awaiting-approval');
 t=act(t,'question/answer',{id:'q',actorId:'owner',answer:'Approved scope'});
 assert.equal(t.lifecycle.release.status,'deploying');
});
test('arbitrary calculator revisions and findings do not fabricate implementation receipts',()=>{
 const t=act({...thread,id:'DEMO-CALCULATOR'},'version/create',{description:'Add scientific functions'});
 assert.deepEqual(advanceLocalLifecycle(t),t);
 let fix=act({...thread,id:'DEMO-CALCULATOR'},'finding/add',{id:'f',title:'Missing sine button',stage:'preview'});
 fix=act(fix,'finding/fix',{id:'f'});
 assert.deepEqual(advanceLocalLifecycle(fix),fix);
});

test('legacy non-calculator prototypes remain viewable without invented calculator checks',()=>{
 const l=lifecycleFor({...thread,phase:'prototype',previewKind:'notes'});
 assert.equal(l.versions[0].preview.status,'ready');
 assert.equal(l.versions[0].preview.checks[0].label,'Local preview available');
 assert.equal(l.versions[0].preview.checks[0].evidence.includes('Calculator'),false);
});

test('receipts require exact version and answer events retain original question version',()=>{
 let t=act(thread,'question/add',{id:'q',text:'Question?'});
 t=act(t,'version/create',{description:'Next'});
 t=act(t,'question/answer',{id:'q',actorId:'owner',answer:'Answer'});
 assert.equal(t.lifecycle.events.at(-1).versionId,'v1');
 const deploying=approved();
 assert.throws(()=>updateLifecycle(deploying,{type:'release/deployed'}));
 assert.throws(()=>updateLifecycle(deploying,{type:'release/deployed',versionId:'v999'}));
});

test('failed release can retry without colliding with prior receipt ids',()=>{
 let t={...approved(),id:'DEMO-CALCULATOR'};
 t=advanceLocalLifecycle(t);
 t=act(t,'finding/add',{id:'failure',title:'Smoke',stage:'release'});
 t=advanceLocalLifecycle(t); assert.equal(t.lifecycle.release.status,'recovery-required');
 t=act(t,'finding/resolve',{id:'failure',resolution:'Transient failure cleared'});
 t=act(t,'release/start');
 t=advanceLocalLifecycle(t); assert.equal(t.lifecycle.release.status,'verifying');
 t=advanceLocalLifecycle(t); assert.equal(t.lifecycle.release.status,'verified');
});
test('lifecycle workspace survives reload and malformed lifecycle cannot replace saved work', async () => {
 const {createThread,transition,encode,decode}=await import('./workflow.mjs');
 const t=updateLifecycle(createThread('Test lifecycle','roundtrip'),{type:'question/add',text:'Confirm outcome?'});
 const restored=decode(encode([t]));
 assert.deepEqual(restored[0].lifecycle,JSON.parse(JSON.stringify(t.lifecycle)));
 assert.equal(decode(JSON.stringify({version:3,threads:[{...t,lifecycle:{...t.lifecycle,currentVersionId:'missing'}}]})),null);
});
test('verified lifecycle observations stay attached across another revision', async () => {
 const {createThread,transition,encode,decode}=await import('./workflow.mjs');
 const {addReleaseSignal,validReleaseSignals}=await import('./release-signals.mjs');
 let t=transition(transition(createThread('Calculator','DEMO-CALCULATOR'),'build','owner'),'complete','owner');
 t=updateLifecycle(t,{type:'review/record',actorId:'owner',decision:'approved'});
 t=advanceLocalLifecycle(t); t=advanceLocalLifecycle(t);
 assert.equal(t.lifecycle.release.status,'verified');
 t=addReleaseSignal(t,'Keyboard input worked.');
 const original=t.records.signals[0];
 assert.equal(original.versionId,'v2');
 t=updateLifecycle(t,{type:'version/create',description:'A new request'});
 assert.equal(validReleaseSignals(t),true);
 assert.equal(decode(encode([t]))[0].records.signals[0].versionId,'v2');
});
