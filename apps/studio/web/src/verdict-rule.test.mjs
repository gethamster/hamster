import test from 'node:test';
import assert from 'node:assert/strict';
import {groupsFor, inputList, explain, explanationInput} from './verdict-rule.mjs';
import {complete} from './verdict-language.mjs';

const diff = (input, after = "invalid") => ({input, before:{result:"pass"}, after:{result:after}});
const row = i => diff({process:"Failed (exit " + i + ")"});
const group = [...Array.from({length:255},(_,i)=>row(i+1)),diff({process:"Missing exit code"})];

test("a repeated result is reviewed once and every example is still available", () => {
  const report={differences:group,proposals:group.map((_,example_index)=>({example_index}))};
  const [g]=groupsFor(report);
  assert.deepEqual(g.indices, Array.from({length:256},(_,i)=>i));
  assert.equal(g.canReview,true);
  assert.deepEqual(inputList(group),[{process:"Failed (exit 1–255)"},{process:"Missing exit code"}]);
  assert.deepEqual(inputList([row(1),row(2),row(5)]),[row(1).input,row(2).input,row(5).input]);
  assert.equal(groupsFor({...report,proposals:report.proposals.slice(0,3)}).length,2);
});

test("matching output alone cannot combine unrelated inputs, types or results", () => {
  const differences=[diff({a:1}),diff({a:"1"}),diff({b:1}),diff({b:2},"retry"),diff({b:null}),diff({a:2,b:3}),diff({a:2,b:4})];
  const groups=groupsFor({differences,review_groups:[{example_indices:[0,1,2,3,4,5,6]}]});
  assert.equal(groups.length,7);
  assert.ok(groups.every(g=>!g.canReview));
});

test("only bounded, supported explanations are shown and a missing model needs no download", async () => {
  const input=explanationInput("Save a report",group);
  const signal=new AbortController().signal;
  assert.equal(await explain(input,complete,signal),null);
  const check=(text,review) => explain(input,async (_,s)=>s===input?text:review,signal);
  const good="The new version rejects a report when the code is missing or the test failed.";
  assert.equal(await check(good,"YES"),good);
  assert.equal(await check(good,"NO"),null);
  assert.equal(await check("The new version accepts when tests pass.","YES"),null);
  assert.equal(await check("The new version asks you to click or approve when ready.","YES"),null);
  assert.equal(await explain(input,async()=>{throw new Error("unavailable")},signal),null);
  assert.equal(explanationInput("x",[diff({code:'x'.repeat(2000)})]),null);
  assert.equal(await explain(input,async()=>good,AbortSignal.abort()),null);
});
