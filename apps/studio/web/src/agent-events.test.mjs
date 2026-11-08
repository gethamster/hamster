import test from "node:test";
import assert from "node:assert/strict";
import { agentMessages, appendAgentEvent, mergeAgentHistory, pendingMessage, receivedPendingMessage, agentResponsePending, agentResponseStage } from "./agent-events.ts";

const step=(modelId,stepIndex=0)=>({type:"step.started",data:{turnId:"turn_0",stepIndex,modelId}});
const reply=(text,stepIndex=0)=>({type:"message.completed",data:{turnId:"turn_0",stepIndex,message:text}});

test("replies show the actual outer provider and exact model for their step",()=>{
  const messages=agentMessages([
    step("openrouter/anthropic/claude-sonnet-5"),reply("First"),
    step("codex/gpt-6.1-sol",1),reply("Second",1),
  ]);
  assert.deepEqual(messages.map(message=>message.model),[
    {provider:"OpenRouter",modelId:"anthropic/claude-sonnet-5"},
    {provider:"Codex",modelId:"gpt-6.1-sol"},
  ]);
});

test("recovered sessions keep earlier replies and their original model",()=>{
  const messages=agentMessages([
    {type:"session.started",data:{sessionId:"first"}},step("google/gemini-4-argon"),reply("Earlier"),
    {type:"session.started",data:{sessionId:"second"}},step("openrouter/particle-ai/particle-1"),reply("Later"),
  ]);
  assert.deepEqual(messages.map(message=>[message.text,message.model.provider]),[["Earlier","Google"],["Later","OpenRouter"]]);
});

test("streaming and replay preserve model metadata without inventing missing provenance",()=>{
  const started={...step("tuara/example/model"),meta:{id:"step-id"}};
  const messages=agentMessages([started,started,
    {type:"message.appended",data:{turnId:"turn_0",messageDelta:"Hel"}},
    {type:"message.appended",data:{turnId:"turn_0",messageDelta:"lo"}},
    reply("Hello"),reply("Unknown",1),
  ]);
  assert.equal(messages[0].text,"Hello");
  assert.deepEqual(messages[0].model,{provider:"Tuara",modelId:"example/model"});
  assert.equal(messages[1].model,undefined);
  assert.equal(agentMessages([step("dynamic"),reply("No recorded model")])[0].model,undefined);
});

test("stale history cannot remove streamed text or change message order",()=>{
  const first={...reply("First"),meta:{id:"first"}};
  const user={type:"message.received",meta:{id:"user"},data:{message:"Next",turnId:"turn_1"}};
  const delta={type:"message.appended",meta:{id:"delta"},data:{turnId:"turn_1",messageDelta:"Partial"}};
  const current=[first,user,delta];
  assert.equal(mergeAgentHistory(current,[first]),current);
  assert.equal(appendAgentEvent(current,user),current);
  const complete={...reply("Final"),meta:{id:"complete"},data:{turnId:"turn_1",message:"Final"}};
  assert.deepEqual(agentMessages(mergeAgentHistory(appendAgentEvent(current,complete),[first,user])).map(message=>message.text),["First","Next","Final"]);
});

test("an accepted message waits for its own turn, while repeated text remains distinct",()=>{
  const oldUser={type:"message.received",meta:{id:"old-user"},data:{message:"Again",turnId:"turn_0"}};
  const oldEnd={type:"turn.completed",data:{turnId:"turn_0"}};
  const before=[oldUser,oldEnd];
  const waiting=pendingMessage(before,"Again");
  assert.equal(receivedPendingMessage(before,waiting),false);
  assert.equal(agentResponsePending(before,waiting),true);
  const active=[...before,{type:"turn.started",data:{turnId:"turn_1"}},{type:"message.received",meta:{id:"new-user"},data:{message:"Again",turnId:"turn_1"}}];
  assert.equal(receivedPendingMessage(active,waiting),true);
  assert.equal(agentResponsePending(active,waiting),true);
  assert.equal(agentResponsePending([...active,{type:"turn.completed",data:{turnId:"turn_1"}}],waiting),false);
  assert.equal(agentResponsePending([...active,{type:"session.failed",data:{}}]),false);
});

test("progress follows actual events and disappears when visible text starts",()=>{
  const waiting=pendingMessage([],"Hello");
  assert.equal(agentResponseStage([],waiting),"Working on it…");
  const received={type:"message.received",meta:{id:"user"},data:{turnId:"turn_1",message:"Hello"}};
  const started={type:"step.started",data:{turnId:"turn_1"}};
  const reasoning={type:"reasoning.appended",data:{turnId:"turn_1",reasoningDelta:"private provider reasoning"}};
  assert.equal(agentResponseStage([received,started],waiting),"Working on it…");
  assert.equal(agentResponseStage([received,started,reasoning],waiting),"Thinking…");
  assert.equal(agentMessages([received,started,reasoning]).length,1);
  const reply={type:"message.appended",data:{turnId:"turn_1",messageDelta:"Hi"}};
  assert.equal(agentResponseStage([received,started,reasoning,reply],waiting),"");
  assert.equal(agentResponseStage([received,started,reasoning,reply],pendingMessage([received,started,reasoning,reply],"Next")),"Working on it…");
});

test('stream cursors resume loaded history and reset for a replaced session', async () => {
  const { agentStreamStart } = await import('./agent-events.ts');
  assert.equal(agentStreamStart({ sessionId: 'current', nextIndex: 316 }, 'current'), 316);
  assert.equal(agentStreamStart({ sessionId: 'old', nextIndex: 316 }, 'new'), 0);
  assert.equal(agentStreamStart(null, 'new'), 0);
  assert.equal(agentStreamStart(null), 0);
});

// Runtime delivery identity disambiguates repeated text after a browser reload.
test("queued messages match only their own runtime delivery identity", () => {
  const pending={text:"Same words",seen:[],deliveryId:"actor:second"};
  const first={type:"message.received",meta:{id:"first",deliveryIds:["actor:first"]},data:{message:"Same words"}};
  const second={type:"message.received",meta:{id:"second",deliveryIds:["actor:second"]},data:{message:"Same words"}};
  assert.equal(receivedPendingMessage([first],pending),false);
  assert.equal(receivedPendingMessage([first,second],pending),true);
});
