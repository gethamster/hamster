import test from 'node:test';
import assert from 'node:assert/strict';
import { checkGuidance, firstCheck, handoff, wording, describe } from './verdict-intent.mjs';

const empty = {input:{connection:''},before:{account:'none'},after:{account:'team'}};
const failed = {input:{process:'No exit code'},before:{status:'Passed'},after:{status:'Invalid report'}};

test('check order helps a reader find a claim without asserting coverage or changing the evidence',()=>{
  const checks = [{name:'Only registered accounts'}, {name:'A recorded exit code must equal zero.'}];
  const reports=[{differences:[failed]}];
  const original=structuredClone({reports,checks});
  assert.equal(firstCheck(checks,reports),checks[1]);
  assert.equal(firstCheck(checks,[{differences:[empty]}]),undefined);
  assert.deepEqual({reports,checks},original);
});

test('an empty connection is not absent, null, zero, false or the string null',()=>{
  const form = wording([empty]);
  assert.match(form.summary,/team account when the connection is empty/);
  assert.equal(form.option(form.prior),'No account');
  assert.equal(form.option(form.current),'Team account');
  assert.equal(form.request('other'),'');
  for(const input of [{},{connection:null},{connection:false},{connection:0},{connection:'null'}]){
    assert.doesNotMatch(wording([{...empty,input}]).summary,/is empty/);
  }
  assert.equal(new Set(['',null,'null',0,'0',false,'false'].map(describe)).size,7);
});

test('selection is scoped to the reviewed revisions and an edited response overrides the selected result',()=>{
  const change={id:'change',baseSha:'before',headSha:'after',repository:'project',
    verdict:{behavior:[{differences:[failed,empty]}]}};
  const draft={text:'Ask first',scope:'team',future:true,pin:{id:'old',revision:'old'}};
  const message=handoff(change,0,[1],draft);
  assert.match(message,/propose a team decision for approval/i);
  assert.match(message,/separate verification/i);
  const data=JSON.parse(message.split('\n').at(-1));
  assert.deepEqual(data,{projectChange:'change',repository:'project',base:'before',revision:'after',comparison:0,exampleIndices:[1],
    input:empty.input,before:empty.before,after:empty.after,intent:'Ask first'});
  const selected=handoff(change,0,[0],{...draft,scope:'decision',from:'after',text:'Return Invalid report.'});
  const cited=JSON.parse(selected.split('\n').at(-1));
  assert.deepEqual(cited.decision,draft.pin);
  assert.deepEqual(cited.requestedResult,failed.after);
  assert.doesNotMatch(selected,/connection/);
  const oneOff=handoff(change,0,[0],{...draft,scope:'change',future:false});
  assert.doesNotMatch(oneOff,/standing guarantee|"decision":/);
});


test('only current, complete checks warrant a no-rerun message, regardless of the app response',()=>{
  const change={threadId:'t',state:'pending',baseSha:'a',headSha:'b'};
  const complete={subjects:['a','b'],compared:1,changed:1,unchanged:0,differences:[failed],unresolved:[]};
  const passed={verdict:'passed',obligations:[{status:'passed'}],run:{commit:'b',current_commit:'b'},behavior:[complete]};
  const advice=(v,canRetry=false)=>checkGuidance({...change,verdict:{...passed,...v}},canRetry);
  assert.equal(advice({}),'No rerun needed.');
  assert.equal(advice({behavior:[{...complete,differences:[empty]}]}),'No rerun needed.');
  for(const v of [
    {verdict:'failed'}, {run:{commit:'a',current_commit:'b'}}, {contract:{historical:true}},
    {actions:['try_again']}, {merge:{allowed:false}}, {obligations:[]},
    {obligations:[{status:'passed'},{status:'failed',mandatory:false}]},
    ...[{limit_reached:true},{subjects:['c','b']},{unresolved:[{}]},{compared:0}].map(part=>({behavior:[{...complete,...part}]}))
  ]) assert.equal(advice(v),'');
  assert.match(advice({verdict:'error'}),/investigate/);
  assert.match(advice({verdict:'error'},true),/fresh evidence/);
  assert.equal(advice({verdict:'needs_evidence'}),'');
  assert.match(advice({verdict:'needs_evidence'},true),/fresh evidence/);
});

test('a shared review resolves restricted clauses privately and refers to large observations by position',()=>{
  const data={input:{connection:''},before:{account:'none'},after:{account:'界'.repeat(7000)}};
  const change={id:'change',baseSha:'a',headSha:'b',repository:'project',verdict:{behavior:[{differences:[data]}]}};
  const draft={text:'Use the requested outcome',scope:'decision',from:'after',
    pin:{id:'d',revision:'r',documentRevision:'edit'},decisionReview:{requirements:[{claim:'Private clause'}]}};
  const message=handoff(change,0,[0],draft);
  assert.ok(Buffer.byteLength(message)<32000);
  assert.doesNotMatch(message,/Private clause|界/);
  const sent=JSON.parse(message.split('\n').at(-1));
  assert.deepEqual(sent.decisionReview,{documentRevision:'edit'});
  assert.deepEqual(sent.exampleIndices,[0]);
  assert.equal(sent.requestedSide,'after');
  assert.throws(()=>handoff(change,0,[0],{...draft,text:'A'.repeat(32001)}),/Shorten the request/);
});
