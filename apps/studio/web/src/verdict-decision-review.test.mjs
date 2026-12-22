import test from 'node:test';
import assert from 'node:assert/strict';
import { decisionBody, decisionReview } from './verdict-decision-review.mjs';

const pin = {id:'example',revision:'snapshot',documentRevision:'edit',title:'Account selection'};
const content = 'Use the team account when the connection is an empty string. Keep using the personal account for a personal connection. Never choose an account without authorization.';
const document = {id:pin.id,revision:'edit',type:'Decision',standing:'accepted',status:'accepted',title:pin.title,content};
const view = {revision:'snapshot',head:'snapshot',document};
const row = {input:{connection:''},before:{account:'none'},after:{account:'team'}};

test('only the current accepted document at the exact project snapshot can supply the review', () => {
  const read = data => decisionBody('p',pin,data);
  assert.equal(read({...view,pending:{content:'Proposed edit.'}}),content);
  for (const changed of [{projectId:'elsewhere'}, {head:'newer'}, {revision:'another'}, {head:null}, {document:null}]) {
    assert.equal(read({...view,...changed}),null);
  }
  for (const changed of [{id:'another'}, {projectId:'elsewhere'}, {revision:'new'}, {standing:'proposed'}, {type:'Note'},
    {status:'retired'}, {title:'Another title'}, {content:''}, {content:'---\nsupabuild:\n  status: proposed\n---\nDraft.'}]) {
    assert.equal(read({...view,document:{...document,...changed}}),null);
  }
});

test('requirements quote the decision and a possible check needs a shared phrase even when only one check passed', () => {
  const check = {reportOnly:true,requirementId:'personal',state:'passed',displayName:'A personal connection uses the personal account.'};
  const review = decisionReview(content,[check],row,'after');
  assert.deepEqual(review.requirements.map(item=>item.kind),['require','preserve','invariant']);
  assert.equal(review.requirements.map(item=>item.claim).join(' '),content);
  assert.deepEqual(review.requirements.map(item=>item.possibleCheck?.requirementId),[undefined,'personal',undefined]);
  assert.ok(review.requirements.every(item=>item.failure && item.evidence));
  assert.deepEqual(review.example,{when:row.input,expect:row.after});
  assert.equal(review.partial,false);
  assert.doesNotMatch(JSON.stringify(review),/passed|covered/i);
});

test('a draft example must be a selected observation and cannot widen into an unconditional rule', () => {
  const sample = {input:{quantity:0,coupon:null,enabled:false},before:{discount:'0'},after:{discount:0}};
  const make = (input,from) => decisionReview('Display the discount.',[],{...sample,input},from);
  assert.deepEqual(make(sample.input,'before').example,{when:sample.input,expect:sample.before});
  assert.equal(make(sample.input,undefined).example,undefined);
  for (const input of [{},[],null,1,{nested:{x:1}},{list:[1]}]) assert.equal(make(input,'after').example,undefined);
  assert.deepEqual(make(sample.input,'after').requirements.map(item=>item.kind),['require']);
});

test('exclude background, quotations and code, keep conditions across wrapped lines and disclose omissions', () => {
  const body = '# Context\nNever display the old screen.\n## Decision\n- Show the discount\n  only for signed-in users.\n- Retain the order number.\n> Always return zero.\n~~~\nNever use this.\n~~~\n' + 'x'.repeat(350);
  const review = decisionReview(body,[],row);
  assert.deepEqual(review.requirements.map(item=>item.claim),['Show the discount only for signed-in users.','Retain the order number.']);
  assert.equal(review.partial,true);
  const long = Array.from({length:12},(_,i)=>'Handle case '+i+'. ').join('') + 'Keep sorting by date. Every request must include the currency.';
  const summary = decisionReview(long,[],row);
  assert.equal(summary.requirements.length,6);
  assert.deepEqual(summary.requirements.slice(-2).map(item=>item.kind),['preserve','invariant']);
  assert.equal(summary.partial,true);
});
