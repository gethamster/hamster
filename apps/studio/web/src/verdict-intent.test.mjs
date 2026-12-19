import test from 'node:test';
import assert from 'node:assert/strict';
import { firstCheck, handoff, wording, describe } from './verdict-intent.mjs';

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
