import test from "node:test";
import assert from "node:assert/strict";
import { agentMessages, projectAgentConversation, appendAgentEvent, mergeAgentHistory, pendingMessage, receivedPendingMessage, agentResponsePending, agentResponseStage } from "./agent-events.ts";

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

const created=(threadId,turnId="turn_0",stepIndex=0)=>({
  type:"action.result",data:{turnId,stepIndex,result:{toolName:"create_thread",output:{threadId}}},
});

test("structured references attach to the last rendered assistant step without changing messages",()=>{
  const events=[
    step("openrouter/anthropic/claude-sonnet-5"),reply("Starting"),
    created("child-a"),step("codex/gpt-6.1-sol",1),reply("Created the thread",1),
    reply("Updated earlier step",0),
  ];
  const projected=projectAgentConversation(events);
  assert.deepEqual(projected.messages,[
    {id:":turn_0:assistant:0",role:"assistant",text:"Updated earlier step",model:{provider:"OpenRouter",modelId:"anthropic/claude-sonnet-5"},at:undefined},
    {id:":turn_0:assistant:1",role:"assistant",text:"Created the thread",model:{provider:"Codex",modelId:"gpt-6.1-sol"},at:undefined},
  ]);
  assert.deepEqual(agentMessages(events),projected.messages);
  assert.deepEqual([...projected.threadAnchors],[[projected.messages[1].id,["child-a"]]]);
  assert.equal(projected.orphanThreadAnchors.size,0);
});

test("deltas and completion move references to the last rendered step, not the largest step index",()=>{
  const events=[reply("Earlier",7),created("child-a"),{
    type:"message.appended",data:{turnId:"turn_0",stepIndex:2,messageDelta:"Cre"},
  },{
    type:"message.appended",data:{turnId:"turn_0",stepIndex:2,messageDelta:"ated"},
  },reply("Created",2),reply("Earlier updated",7)];
  const projected=projectAgentConversation(events);
  assert.deepEqual(projected.messages.map(message=>message.text),["Earlier updated","Created"]);
  assert.deepEqual([...projected.threadAnchors],[[projected.messages[1].id,["child-a"]]]);
});

test("adjacent turns never borrow each other's assistant or child references",()=>{
  const events=[reply("First"),created("first-child"),{
    type:"message.received",meta:{id:"next-user"},data:{turnId:"turn_1",message:"Next"},
  },created("second-child","turn_1"),{
    type:"message.completed",data:{turnId:"turn_1",message:"Second"},
  },created("first-child-late")];
  const projected=projectAgentConversation(events);
  assert.deepEqual([...projected.threadAnchors],[
    [projected.messages[0].id,["first-child","first-child-late"]],
    [projected.messages[2].id,["second-child"]],
  ]);
  assert.equal(projected.orphanThreadAnchors.size,0);
});

test("reused turns share the existing session identity and generation fallback",()=>{
  const events=[
    {type:"session.started",meta:{id:"s1"},data:{}},reply("First"),created("one"),
    {type:"session.started",meta:{id:"s2"},data:{}},created("two"),reply("Second"),
    {type:"session.started",data:{sessionId:"named:session"}},reply("Third"),created("three"),
  ];
  const projected=projectAgentConversation(events);
  assert.deepEqual(projected.messages.map(message=>message.id),[
    "generation:1:turn_0:assistant:0","generation:2:turn_0:assistant:0","named:session:turn_0:assistant:0",
  ]);
  assert.deepEqual([...projected.threadAnchors],projected.messages.map((message,index)=>[message.id,[["one","two","three"][index]]]));
  assert.deepEqual(agentMessages(events),projected.messages);
});

test("opaque session and turn IDs are not split to infer reference identity",()=>{
  const projected=projectAgentConversation([
    {type:"session.started",data:{sessionId:"a:b"}},
    {type:"message.completed",data:{turnId:"c",message:"First"}},created("one","c"),
    {type:"session.started",data:{sessionId:"a"}},created("two","b:c"),
  ]);
  assert.deepEqual([...projected.threadAnchors],[[projected.messages[0].id,["one"]]]);
  assert.deepEqual([...projected.orphanThreadAnchors],[[projected.messages[0].id,["two"]]]);
});

test("replayed results and multiple children deduplicate within their turn",()=>{
  const creation={...created("child-a"),meta:{id:"creation"}};
  const projected=projectAgentConversation([
    reply("Created"),creation,creation,created("child-a"),created("child-b"),created("child-b"),
    {type:"message.completed",data:{turnId:"turn_1",message:"Another turn"}},created("child-a","turn_1"),
  ]);
  assert.deepEqual([...projected.threadAnchors],[
    [projected.messages[0].id,["child-a","child-b"]],
    [projected.messages[1].id,["child-a"]],
  ]);
});

test("a failed Chief turn retains its successfully created child reference",()=>{
  const projected=projectAgentConversation([
    reply("Created"),created("child-a"),
    {type:"turn.failed",data:{turnId:"turn_0"}},{type:"session.failed",data:{}},
  ]);
  assert.deepEqual([...projected.threadAnchors],[[projected.messages[0].id,["child-a"]]]);
});

test("only top-level create_thread results with nonempty string output IDs create references",()=>{
  const projected=projectAgentConversation([
    reply("A prose thread reference: child-prose"),
    {type:"action.result",data:{turnId:"turn_0",result:{toolName:"other",output:{threadId:"other"}}}},
    {type:"action.started",data:created("started").data},
    {type:"action.result",data:{turnId:"turn_0",result:{toolName:"create_thread",output:{nested:{threadId:"nested"}}}}},
    {type:"action.result",data:{turnId:"turn_0",result:{toolName:"create_thread",output:'{"threadId":"json"}'}}},
    {type:"action.result",data:{turnId:"turn_0",result:{toolName:"create_thread",threadId:"wrong-level"}}},
    {type:"action.result",data:{turnId:"turn_0",nested:{result:created("nested-result").data.result}}},
    {...created("legacy"),$eve:true},created(""),created("  "),created(123),created(null),
    {type:"action.result",data:{}},
  ]);
  assert.equal(projected.threadAnchors.size,0);
  assert.equal(projected.orphanThreadAnchors.size,0);
  assert.deepEqual(projected.messages,agentMessages([reply("A prose thread reference: child-prose")]));
});

test("orphans retain the preceding rendered message at their first creation",()=>{
  const projected=projectAgentConversation([
    reply("Previous turn"),created("orphan-a","turn_1"),
    {type:"message.received",meta:{id:"next-user"},data:{turnId:"turn_2",message:"Next"}},
    created("orphan-b","turn_1"),{type:"turn.failed",data:{turnId:"turn_1"}},
  ]);
  assert.equal(projected.threadAnchors.size,0);
  assert.deepEqual([...projected.orphanThreadAnchors],[[projected.messages[0].id,["orphan-a","orphan-b"]]]);
});

test("references before any message migrate from standalone lines when their assistant appears",()=>{
  const events=[created("child-a"),created("child-b")];
  const before=projectAgentConversation(events);
  assert.deepEqual(before.messages,[]);
  assert.deepEqual([...before.orphanThreadAnchors],[[null,["child-a","child-b"]]]);
  const after=projectAgentConversation([...events,reply("Created")]);
  assert.equal(after.orphanThreadAnchors.size,0);
  assert.deepEqual([...after.threadAnchors],[[after.messages[0].id,["child-a","child-b"]]]);
});

test("results without known turns stay standalone and never migrate to another turn",()=>{
  const before=created("before");
  delete before.data.turnId;
  const projected=projectAgentConversation([
    before,reply("Assistant"),
    created("missing",null),created("missing",null),created("empty",""),created("whitespace"," "),
    reply("Later step",1),
  ]);
  assert.equal(projected.threadAnchors.size,0);
  assert.deepEqual([...projected.orphanThreadAnchors],[
    [null,["before"]],
    [projected.messages[0].id,["missing","empty","whitespace"]],
  ]);
});

test("bounded history without creation events invents no reference from prose",()=>{
  const projected=projectAgentConversation([
    {type:"session.started",data:{sessionId:"recovered"}},
    reply("Created thread child-outside-page; open /threads/child-outside-page."),
    {type:"turn.completed",data:{turnId:"turn_0"}},
  ]);
  assert.equal(projected.threadAnchors.size,0);
  assert.equal(projected.orphanThreadAnchors.size,0);
});
