import test from "node:test";
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { stripTypeScriptTypes } from "node:module";
import { agentMessages, projectAgentConversation, inlineCardView, movedInlineCards, earlyCardFits, earlyCardQuiet, chiefReplyCount, appendAgentEvent, mergeAgentHistory, pendingMessage, receivedPendingMessage, AGENT_WORKING_LABEL, CANCELLED_TURN_LABEL, EMPTY_TURN_LABEL, toolProgressLabel, observeChiefResponse, chiefResponsePresentation, chiefResponseRunning } from "./agent-events.ts";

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

test("an accepted message is received only by its own delivery, while repeated text remains distinct",()=>{
  const oldUser={type:"message.received",meta:{id:"old-user"},data:{message:"Again",turnId:"turn_0"}};
  const oldEnd={type:"turn.completed",data:{turnId:"turn_0"}};
  const before=[oldUser,oldEnd];
  const waiting=pendingMessage(before,"Again");
  assert.equal(receivedPendingMessage(before,waiting),false);
  const active=[...before,{type:"turn.started",data:{turnId:"turn_1"}},{type:"message.received",meta:{id:"new-user"},data:{message:"Again",turnId:"turn_1"}}];
  assert.equal(receivedPendingMessage(active,waiting),true);
});

test("reasoning stays out of the visible conversation",()=>{
  const received={type:"message.received",meta:{id:"user"},data:{turnId:"turn_1",message:"Hello"}};
  const started={type:"step.started",data:{turnId:"turn_1"}};
  const reasoning={type:"reasoning.appended",data:{turnId:"turn_1",reasoningDelta:"private provider reasoning"}};
  assert.equal(agentMessages([received,started,reasoning]).length,1);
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

// A teammate's message in a shared conversation reaches Chief as `Name: words`.
test("a teammate's sent message is received under their name", () => {
  const pending=pendingMessage([],"Summarize this so far.");
  const spoken={type:"message.received",meta:{id:"spoken"},data:{message:"Edwin Chow: Summarize this so far."}};
  const other={type:"message.received",meta:{id:"other"},data:{message:"Edwin Chow: Summarize this so far.\nAnd more."}};
  const quoted={type:"message.received",meta:{id:"quoted"},data:{message:"Line one\nEdwin Chow: Summarize this so far."}};
  assert.equal(receivedPendingMessage([other],pending),false);
  assert.equal(receivedPendingMessage([quoted],pending),false);
  assert.equal(receivedPendingMessage([spoken],pending),true);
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

test("reused turn ids are told apart by their session id, or by generation when the session has none",()=>{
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

const chiefSession={type:"session.started",data:{sessionId:"chief:session"}};
const chiefTurn={type:"turn.started",data:{turnId:"turn:opaque"}};
const chiefContact={down:false,receivedAt:1_000,accessStatus:null};
const chiefView=(events,contact=chiefContact,now=1_000)=>chiefResponsePresentation(observeChiefResponse(events),contact,now);

test("Chief work requires an identified runtime turn, not delivery or session allocation",()=>{
  for(const events of [[],[chiefSession],[{type:"message.received",data:{message:"hello"}}],[chiefTurn]]){
    assert.equal(chiefView(events).working,false);
  }
});

test("Chief can be stopped from the start of an ask until its turn has ended, also while its text streams",()=>{
  const running=(events,contact=chiefContact,options)=>chiefResponseRunning(observeChiefResponse(events),contact,options);
  const events=[chiefSession];
  assert.equal(running(events),false,"nothing was asked");
  assert.equal(running(events,chiefContact,{awaitingDelivery:true}),true,"a sent message Chief has not received yet");
  events.push(chiefTurn);
  assert.equal(running(events),true);
  events.push({type:"message.appended",data:{turnId:"turn:opaque",messageDelta:"A long answer"}});
  assert.equal(chiefView(events).working,false,"the working label hides behind the text");
  assert.equal(running(events),true,"but the turn still runs");
  events.push({type:"message.completed",data:{turnId:"turn:opaque",message:"A long answer"}});
  assert.equal(running(events),true,"text before a tool call does not end the turn");
  // A lost stream says nothing about the turn; a refused read, or a question that waits, does.
  assert.equal(running(events,{...chiefContact,down:true,receivedAt:null}),true);
  assert.equal(running(events,{...chiefContact,accessStatus:403},{awaitingDelivery:true}),false);
  assert.equal(running([...events,{type:"session.waiting",data:{}}]),false);
  assert.equal(running(events,chiefContact,{waitingForInput:true}),false);
  for(const type of ["turn.completed","turn.failed","turn.cancelled","session.completed","session.failed","session.cancelled"]){
    assert.equal(running([...events,{type,data:{turnId:"turn:opaque"}}]),false,type);
  }
});

test("Chief hides working while response text streams and resumes it for later tool or reasoning steps",()=>{
  const events=[chiefSession,chiefTurn];
  assert.equal(chiefView(events).label,AGENT_WORKING_LABEL);
  assert.equal(chiefView(events).working,true);
  events.push({type:"reasoning.appended",data:{turnId:"turn:opaque"}});
  assert.deepEqual(chiefView(events),{working:true,reconnecting:false,label:"Thinking…"});
  events.push({type:"message.appended",data:{turnId:"turn:opaque",messageDelta:" \n "}});
  assert.equal(chiefView(events).working,true,"whitespace-only delta does not hide indicator before visible text");
  events.push({type:"message.appended",data:{turnId:"turn:opaque",messageDelta:"Hello"}});
  assert.deepEqual(chiefView(events),{working:false,reconnecting:false,label:AGENT_WORKING_LABEL});
  events.push({type:"message.appended",data:{turnId:"turn:opaque",messageDelta:" "}});
  assert.equal(chiefView(events).working,false,"subsequent whitespace delta keeps indicator hidden");
  events.push({type:"message.completed",data:{turnId:"turn:opaque",message:"Hello "}});
  assert.equal(chiefView(events).working,false);
  // Active turn still tracks disconnect freshness and transitions to reconnecting if stream stalls mid-stream.
  const midStream=observeChiefResponse(events);
  assert.equal(midStream.sessions.get("chief:session").active.has("turn:opaque"),true);
  assert.deepEqual(chiefResponsePresentation(midStream,{...chiefContact,down:true},16_000),
    {working:false,reconnecting:true,label:AGENT_WORKING_LABEL});
  assert.equal(chiefResponsePresentation(midStream,chiefContact,1_000,{awaitingDelivery:true}).working,false);
  // Tool call or next step resumes the indicator until the next visible text delta arrives.
  events.push({type:"action.started",data:{turnId:"turn:opaque"}});
  assert.deepEqual(chiefView(events),{working:true,reconnecting:false,label:AGENT_WORKING_LABEL});
  events.push({type:"step.started",data:{turnId:"turn:opaque"}});
  assert.deepEqual(chiefView(events),{working:true,reconnecting:false,label:AGENT_WORKING_LABEL});
  events.push({type:"reasoning.appended",data:{turnId:"turn:opaque"}});
  assert.deepEqual(chiefView(events),{working:true,reconnecting:false,label:"Thinking…"});
  events.push({type:"message.appended",data:{turnId:"turn:opaque",messageDelta:"Follow-up"}});
  assert.equal(chiefView(events).working,false);
  // Non-streaming turn: empty message.completed keeps working; visible message.completed hides it.
  const nonStreaming=[chiefSession,{type:"turn.started",data:{turnId:"turn:direct"}},{type:"message.completed",data:{turnId:"turn:direct",message:""}}];
  assert.equal(chiefView(nonStreaming).working,true);
  nonStreaming.push({type:"message.completed",data:{turnId:"turn:direct",message:"Direct reply"}});
  assert.equal(chiefView(nonStreaming).working,false);
  // Lagging snapshot merged with retained streamed events preserves both streaming and post-text tool state.
  const snapReasoning=[
    {type:"session.started",meta:{id:"s1"},data:{sessionId:"chief:session"}},
    {type:"turn.started",meta:{id:"t1"},data:{turnId:"turn:lag"}},
    {type:"reasoning.appended",meta:{id:"r1"},data:{turnId:"turn:lag"}},
  ];
  const streamedDelta=[...snapReasoning,{type:"message.appended",meta:{id:"m1"},data:{turnId:"turn:lag",messageDelta:"Hello"}}];
  const obsStreaming=observeChiefResponse(streamedDelta);
  assert.equal(chiefResponsePresentation(observeChiefResponse(mergeAgentHistory(streamedDelta,snapReasoning),obsStreaming,"chief:session"),chiefContact,1_000).working,false);
  const streamedTool=[...streamedDelta,{type:"action.started",meta:{id:"a1"},data:{turnId:"turn:lag"}}];
  const obsTool=observeChiefResponse(streamedTool);
  assert.equal(chiefResponsePresentation(observeChiefResponse(mergeAgentHistory(streamedTool,streamedDelta),obsTool,"chief:session"),chiefContact,1_000).working,true);
});

test("all Chief turn and session terminal facts survive late same-identity starts",()=>{
  for(const kind of ["turn.completed","turn.failed","turn.cancelled","session.completed","session.failed","session.cancelled"]){
    const terminal={type:kind,data:{turnId:"turn:opaque"}};
    const ended=observeChiefResponse([chiefSession,chiefTurn,terminal]);
    const replayed=observeChiefResponse([chiefSession,chiefTurn],ended);
    assert.equal(chiefResponsePresentation(replayed,chiefContact,1_000).working,false,kind);
    assert.equal(chiefResponsePresentation(replayed,{...chiefContact,down:true},30_000).reconnecting,false,kind);
  }
});

test("Chief access refusals hide both working and stale reconnect status",()=>{
  const observation=observeChiefResponse([chiefSession,chiefTurn]);
  for(const accessStatus of [401,403,404]){
    assert.deepEqual(chiefResponsePresentation(observation,{down:true,receivedAt:1_000,accessStatus},30_000),
      {working:false,reconnecting:false,label:AGENT_WORKING_LABEL});
  }
  assert.equal(chiefResponsePresentation(observation,chiefContact,30_000).working,true);
});

test("Chief disconnect freshness expires at fifteen seconds, not during a healthy quiet stream",()=>{
  const observation=observeChiefResponse([chiefSession,chiefTurn]);
  for(const age of [14_999,15_000,15_001]){
    const status=chiefResponsePresentation(observation,{...chiefContact,down:true},1_000+age);
    assert.equal(status.working,age<15_000);
    assert.equal(status.reconnecting,age>=15_000);
    assert.equal(chiefResponsePresentation(observation,chiefContact,1_000+age).working,true);
  }
  assert.equal(chiefResponsePresentation(observation,{...chiefContact,down:true,receivedAt:20_000},20_001).working,true);
  assert.equal(chiefResponsePresentation(observation,{...chiefContact,down:true,receivedAt:null},20_001).reconnecting,true);
});

test("an authoritative terminal snapshot wins retained starts and local delivery pending",()=>{
  const streamed=observeChiefResponse([chiefSession,chiefTurn]);
  const snapshot=[chiefSession,{type:"turn.completed",data:{turnId:"turn:opaque"}}];
  const reconciled=observeChiefResponse(snapshot,streamed,"chief:session");
  const retained=mergeAgentHistory([chiefSession,chiefTurn],snapshot);
  const replayed=observeChiefResponse(retained,reconciled,"chief:session");
  assert.equal(chiefResponsePresentation(replayed,chiefContact,1_000).working,false);
});

test("a genuinely new Chief turn or session can work after terminal reconciliation",()=>{
  const ended=observeChiefResponse([chiefSession,chiefTurn,{type:"turn.failed",data:{turnId:"turn:opaque"}}]);
  const next=observeChiefResponse([{type:"turn.started",data:{turnId:"next:turn"}}],ended);
  assert.equal(chiefResponsePresentation(next,chiefContact,1_000).working,true);
  const sessionEnded=observeChiefResponse([{type:"session.cancelled"}],next);
  assert.equal(chiefResponsePresentation(observeChiefResponse([chiefTurn],sessionEnded),chiefContact,1_000).working,false);
  const resumed=observeChiefResponse([{type:"session.started",data:{sessionId:"new:session"}},chiefTurn],sessionEnded);
  assert.equal(chiefResponsePresentation(resumed,chiefContact,1_000).working,true);
  assert.equal(chiefResponsePresentation(observeChiefResponse([chiefSession,chiefTurn],resumed),chiefContact,1_000).working,false);
});

test("malformed Chief session and turn identities never manufacture work",()=>{
  for(const turnId of [undefined,null,""," ",0,{},[]]){
    assert.equal(chiefView([chiefSession,{type:"turn.started",data:{turnId}}]).working,false);
  }
  for(const sessionId of [undefined,null,""," ",0,{},[]]){
    assert.equal(chiefView([{type:"session.started",data:{sessionId}},chiefTurn]).working,false);
  }
  assert.equal(chiefView([chiefSession,{type:"turn.started",data:{sessionId:42,turnId:"turn"}}]).working,false);
});

const apiSource=await readFile(new URL("./api.ts",import.meta.url),"utf8");
const apiJavascript=stripTypeScriptTypes(apiSource
  .replaceAll('"./api-errors.mjs"',JSON.stringify(new URL("./api-errors.mjs",import.meta.url).href))
  .replaceAll('"./product-name.mjs"',JSON.stringify(new URL("./product-name.mjs",import.meta.url).href)),{mode:"transform"});
const {consumeNdjson}=await import(`data:text/javascript;base64,${Buffer.from(apiJavascript).toString("base64")}`);

test("NDJSON transport contact precedes blank, control, and duplicate event handling",async t=>{
  const encoder=new TextEncoder();
  const chunks=["\n",'{"$eve":"heartbeat"}\n','{"type":"turn.started","meta":{"id":"same"}}\n','{"type":"turn.started","meta":{"id":"same"}}\n'];
  t.mock.method(globalThis,"fetch",async()=>new Response(new ReadableStream({
    start(controller){for(const chunk of chunks)controller.enqueue(encoder.encode(chunk));controller.close();}
  }),{status:200}));
  const calls=[];
  await consumeNdjson("/chief-test",event=>calls.push(event.$eve||event.meta.id),new AbortController().signal,()=>calls.push("contact"));
  assert.deepEqual(calls,["contact","contact","contact","heartbeat","contact","same","contact","same"]);
});

test("NDJSON three-argument callers remain supported and refusals are not contacts",async t=>{
  t.mock.method(globalThis,"fetch",async()=>new Response('{"type":"turn.started"}\n',{status:200}));
  const events=[];
  await consumeNdjson("/chief-test",event=>events.push(event.type),new AbortController().signal);
  assert.deepEqual(events,["turn.started"]);
  globalThis.fetch=async()=>new Response('{"error":"Access refused"}',{status:403});
  let contacts=0;
  await assert.rejects(consumeNdjson("/chief-test",()=>{},new AbortController().signal,()=>contacts++),{status:403,message:"Access refused"});
  assert.equal(contacts,0);
});

test("a successful authorized snapshot refreshes down-state freshness without mutating prior terminal facts",()=>{
  const previous=observeChiefResponse([chiefSession,chiefTurn]);
  const refreshed=observeChiefResponse([chiefSession,chiefTurn],previous,"chief:session");
  assert.equal(chiefResponsePresentation(refreshed,{down:true,receivedAt:25_000,accessStatus:null},25_001).working,true);
  assert.equal(chiefResponsePresentation(previous,{down:true,receivedAt:1_000,accessStatus:403},25_001).working,false);
  const terminal=observeChiefResponse([{type:"turn.completed",data:{turnId:"turn:opaque"}}],refreshed);
  assert.equal(chiefResponsePresentation(terminal,chiefContact,1_000).working,false);
  assert.equal(chiefResponsePresentation(previous,chiefContact,1_000).working,true);
});

test("an authorized no-session snapshot cannot revive work after stream access loss",()=>{
  const history=[chiefSession,chiefTurn,{type:"turn.completed",data:{turnId:"turn:opaque"}},{type:"turn.started",data:{turnId:"new-turn"}}];
  const active=observeChiefResponse(history);
  assert.equal(chiefResponsePresentation(active,chiefContact,1_000).working,true);
  assert.equal(chiefResponsePresentation(active,{...chiefContact,accessStatus:404},1_000).working,false);
  const reconciled=observeChiefResponse(history,active,null);
  assert.equal(reconciled.sessionId,undefined);
  for(const down of [false,true]){
    assert.deepEqual(chiefResponsePresentation(reconciled,{...chiefContact,down,receivedAt:25_000},50_000),
      {working:false,reconnecting:false,label:AGENT_WORKING_LABEL});
  }
  assert.equal(reconciled.sessions.get("chief:session").completed.has("turn:opaque"),true);
  const restored=observeChiefResponse([chiefSession,chiefTurn],reconciled);
  assert.equal(restored.sessions.get("chief:session").active.has("turn:opaque"),false);
  assert.equal(observeChiefResponse([],active,undefined).sessionId,"chief:session");
});

test("unidentified history prefixes cannot terminate the current identified Chief session",()=>{
  const events=[{type:"session.completed"},chiefSession,chiefTurn];
  const current=observeChiefResponse(events,undefined,"chief:session");
  assert.equal(chiefResponsePresentation(current,chiefContact,1_000).working,true);
  assert.equal(current.sessions.get("chief:session").terminal,false);
  const prefixed=observeChiefResponse(events,current,"chief:session");
  assert.equal(chiefResponsePresentation(prefixed,chiefContact,1_000).working,true);
  const scoped=observeChiefResponse([{type:"session.failed",data:{sessionId:"older-session"}},...events],current,"chief:session");
  assert.equal(scoped.sessions.get("older-session").terminal,true);
  assert.equal(chiefResponsePresentation(scoped,chiefContact,1_000).working,true);
});

test("terminal-only bounded snapshots still latch their supplied Chief session scope",()=>{
  const current=observeChiefResponse([chiefSession,chiefTurn]);
  const terminal=observeChiefResponse([{type:"session.completed"}],current,"chief:session");
  assert.equal(terminal.sessions.get("chief:session").terminal,true);
  const replayed=observeChiefResponse([chiefSession,chiefTurn],terminal,"chief:session");
  assert.equal(chiefResponsePresentation(replayed,chiefContact,1_000).working,false);
});

test("Chief shows working immediately while awaiting message delivery, unless denied or reconnecting",()=>{
  const idle=observeChiefResponse([]);
  assert.deepEqual(chiefResponsePresentation(idle,{down:true,receivedAt:null,accessStatus:null},1_000,{awaitingDelivery:true}),
    {working:true,reconnecting:false,label:AGENT_WORKING_LABEL});
  for(const accessStatus of [401,403,404]){
    assert.deepEqual(chiefResponsePresentation(idle,{down:true,receivedAt:null,accessStatus},1_000,{awaitingDelivery:true}),
      {working:false,reconnecting:false,label:AGENT_WORKING_LABEL});
  }
  const active=observeChiefResponse([chiefSession,chiefTurn,{type:"reasoning.appended",data:{turnId:"turn:opaque"}}]);
  assert.deepEqual(chiefResponsePresentation(active,chiefContact,1_000,{awaitingDelivery:true}),
    {working:true,reconnecting:false,label:"Thinking…"});
  assert.deepEqual(chiefResponsePresentation(active,{down:true,receivedAt:1_000,accessStatus:null},20_000,{awaitingDelivery:true}),
    {working:false,reconnecting:true,label:"Thinking…"});
});

test("real Adam session.started and turn.started without data.sessionId preserve the active session",()=>{
  // Streamed incrementally after stream contact establishes sessionId.
  let obs=observeChiefResponse([],undefined,"wrun_1");
  obs=observeChiefResponse([{type:"session.started",data:{runtime:{name:"system-agent"}}}],obs,"wrun_1");
  assert.equal(obs.sessionId,"wrun_1");
  obs=observeChiefResponse([{type:"turn.started",data:{sequence:1,turnId:"turn_1"}}],obs,"wrun_1");
  assert.deepEqual(chiefResponsePresentation(obs,chiefContact,1_000),{working:true,reconnecting:false,label:AGENT_WORKING_LABEL});
  obs=observeChiefResponse([{type:"message.received",data:{sequence:1,turnId:"turn_1",message:"test"}}],obs,"wrun_1");
  assert.deepEqual(chiefResponsePresentation(obs,chiefContact,1_000),{working:true,reconnecting:false,label:AGENT_WORKING_LABEL});
  obs=observeChiefResponse([{type:"reasoning.appended",data:{sequence:1,stepIndex:0,turnId:"turn_1"}}],obs,"wrun_1");
  assert.deepEqual(chiefResponsePresentation(obs,chiefContact,1_000),{working:true,reconnecting:false,label:"Thinking…"});

  // Multi-generation snapshot with unnamed session.started boundaries: prior generation's
  // session.completed must not terminate the current sessionId.
  const multiGen=observeChiefResponse([
    {type:"session.started",data:{}},
    {type:"turn.started",data:{turnId:"turn_0"}},
    {type:"session.completed",data:{}},
    {type:"session.started",data:{}},
    {type:"turn.started",data:{turnId:"turn_1"}},
  ],undefined,"wrun_2");
  assert.equal(chiefResponsePresentation(multiGen,chiefContact,1_000).working,true);
  assert.equal(multiGen.sessions.get("wrun_2").terminal,false);

  // Mixed unnamed + named multi-generation snapshot: earlier unnamed session.completed must
  // not terminate the later named session.
  const mixedGen=observeChiefResponse([
    {type:"session.started",data:{}},
    {type:"session.completed",data:{}},
    {type:"session.started",data:{sessionId:"wrun_3"}},
    {type:"turn.started",data:{turnId:"turn_1"}},
  ],undefined,"wrun_3");
  assert.equal(chiefResponsePresentation(mixedGen,chiefContact,1_000).working,true);
  assert.equal(mixedGen.sessions.get("wrun_3").terminal,false);

  // Explicit null sessionId (no-session snapshot) must not fall back to previous.sessionId.
  const cleared=observeChiefResponse([
    {type:"session.started",data:{}},
    {type:"turn.started",data:{turnId:"turn_2"}},
  ],obs,null);
  assert.equal(cleared.sessionId,undefined);
  assert.equal(chiefResponsePresentation(cleared,chiefContact,1_000).working,false);
});

test("input.requested and session.waiting pause Chief working until input.resolved",()=>{
  let obs=observeChiefResponse([
    {type:"session.started",data:{}},
    {type:"turn.started",data:{turnId:"turn_1"}},
  ],undefined,"wrun_1");
  assert.equal(chiefResponsePresentation(obs,chiefContact,1_000).working,true);
  obs=observeChiefResponse([{type:"input.requested",data:{requests:[{requestId:"q1"}]}}],obs,"wrun_1");
  assert.equal(chiefResponsePresentation(obs,chiefContact,1_000).working,false);
  obs=observeChiefResponse([{type:"session.waiting",data:{}}],obs,"wrun_1");
  assert.equal(chiefResponsePresentation(obs,chiefContact,1_000).working,false);
  obs=observeChiefResponse([{type:"input.resolved",data:{resolutions:[{requestId:"q1"}]}}],obs,"wrun_1");
  assert.deepEqual(chiefResponsePresentation(obs,chiefContact,1_000),{working:true,reconnecting:false,label:AGENT_WORKING_LABEL});
  // Explicit waitingForInput option also suppresses working even before stream catches up.
  assert.equal(chiefResponsePresentation(obs,chiefContact,1_000,{waitingForInput:true}).working,false);
  obs=observeChiefResponse([{type:"turn.completed",data:{turnId:"turn_1"}}],obs,"wrun_1");
  assert.equal(chiefResponsePresentation(obs,chiefContact,1_000).working,false);
});

test("a history read again over the stream keeps a turn that started after Chief's question working",()=>{
  const question={type:"input.requested",data:{inputRequestId:"q"}};
  const started={type:"turn.started",data:{turnId:"after-question"}};
  const streamed=observeChiefResponse([started],observeChiefResponse([question],undefined,"s"),"s");
  assert.equal(chiefResponsePresentation(streamed,chiefContact,1_000).working,true);
  // The snapshot replays the whole history, the question included, over what the stream showed.
  const reread=observeChiefResponse([question,started],streamed,"s");
  assert.equal(chiefResponsePresentation(reread,chiefContact,1_000).working,true);
});

test("Chief's latest card result places the one inline card, in its reply or after the ask",()=>{
  const result=(toolName,output)=>({type:"action.result",data:{turnId:"turn_0",result:{toolName,output}}});
  // A result from before tools declared `card` still draws the GitHub card by its tool name.
  const readiness=result("source_readiness",{projectId:"proj-1",provider:"github",githubConnected:false,sourceReady:false,ourGitCreationAvailable:true});
  const beforeReply=projectAgentConversation([readiness]);
  assert.deepEqual(beforeReply.inlineCard,{kind:"github",projectId:"proj-1",provider:"github",sourceReady:false,ourGitCreationAvailable:true,assistantId:undefined,precedingId:null,revision:1});
  // When ourGitCreationAvailable rides on `card` instead of top-level output, the card still reads it.
  const cardScoped=result("source_readiness",{projectId:"proj-1",provider:"github",sourceReady:false,card:{kind:"github",projectId:"proj-1",ourGitCreationAvailable:true}});
  assert.equal(projectAgentConversation([cardScoped]).inlineCard?.ourGitCreationAvailable,true);
  const listed=result("source_repositories_list",{projectId:"proj-1",provider:"github",card:{kind:"github",projectId:"proj-2"}});
  const afterReply=projectAgentConversation([readiness,listed,reply("Use the GitHub card below.")]);
  assert.equal(afterReply.inlineCard?.assistantId,afterReply.messages[0].id);
  assert.equal(afterReply.inlineCard?.revision,2);
  // The declared card names its project.
  assert.equal(afterReply.inlineCard?.projectId,"proj-2");
  assert.equal(projectAgentConversation([result("team_status",{projectId:"proj-1"})]).inlineCard,null);
  // Any tool may declare a known card kind; an unknown kind draws nothing.
  assert.equal(projectAgentConversation([result("setup_status",{card:{kind:"github",projectId:"proj-3"}})]).inlineCard?.projectId,"proj-3");
  assert.equal(projectAgentConversation([result("setup_status",{card:{kind:"toString"}})]).inlineCard,null);
  assert.equal(projectAgentConversation([result("toString",{})]).inlineCard,null);
  // A new-repository ask rides on the card, with the name when the person gave one.
  const named=result("source_repositories_new",{projectId:"proj-1",card:{kind:"github",projectId:"proj-1",newRepository:{owner:"acme",name:"web"}}});
  assert.deepEqual(projectAgentConversation([named]).inlineCard?.newRepository,{owner:"acme",name:"web"});
  const unnamed=result("source_repositories_new",{card:{kind:"github",projectId:"proj-1",newRepository:{owner:"acme"}}});
  assert.deepEqual(projectAgentConversation([unnamed]).inlineCard?.newRepository,{owner:"acme"});
  assert.equal(projectAgentConversation([result("source_repositories_new",{card:{kind:"github",projectId:"proj-1"}})]).inlineCard?.newRepository,undefined);
  assert.deepEqual(inlineCardView({kind:"github",projectId:"proj-1",baseRevision:0},projectAgentConversation([named]).inlineCard).card.newRepository,{owner:"acme",name:"web"});
  // openPicker propagates from both declared tool cards and early cards, and a later authoritative tool result clears an early openPicker.
  const openList=result("source_repositories_list",{projectId:"proj-1",provider:"github",sourceReady:true,card:{kind:"github",projectId:"proj-1",openPicker:true}});
  assert.equal(projectAgentConversation([openList]).inlineCard?.openPicker,true);
  assert.equal(inlineCardView({kind:"github",projectId:"proj-1",openPicker:true,baseRevision:0,baseReplies:0},null).card.openPicker,true);
  assert.equal(inlineCardView({kind:"github",projectId:"proj-1",openPicker:true,baseRevision:0,baseReplies:0},projectAgentConversation([readiness]).inlineCard).card.openPicker,undefined);
  assert.equal(inlineCardView({kind:"github",projectId:"proj-1",openPicker:true,baseRevision:0,baseReplies:0},projectAgentConversation([openList]).inlineCard).card.openPicker,true);
});

test("an early card from the hint at Send is the one card, and Chief's own result keeps it in its slot",()=>{
  const placed=(revision,extra={})=>({kind:"github",projectId:"proj-1",precedingId:null,revision,...extra});
  const early=(baseRevision)=>({kind:"github",projectId:"proj-1",baseRevision});
  // No early card: the latest placed card shows at its own place, or nothing.
  assert.equal(inlineCardView(null,null),null);
  assert.deepEqual(inlineCardView(null,placed(2)),{slot:"placed",card:placed(2),revision:2});
  // The early card alone holds the early slot.
  assert.deepEqual(inlineCardView(early(0),null),{slot:"early",card:{kind:"github",projectId:"proj-1",ourGitCreationAvailable:undefined},revision:0});
  // The hint's Built-in Git offer shows on the early card before Chief's turn.
  assert.equal(inlineCardView({...early(0),ourGitCreationAvailable:true},null).card.ourGitCreationAvailable,true);
  // An older card from an earlier reply hides while the early card shows: one card.
  assert.equal(inlineCardView(early(2),placed(2,{assistantId:"a"})).slot,"early");
  // Chief's Source result for this turn updates the same slot's props instead of adding a card.
  const updated=inlineCardView(early(2),placed(3,{assistantId:"b",provider:"our_git",sourceReady:true,ourGitCreationAvailable:false}));
  assert.deepEqual(updated,{slot:"early",card:{kind:"github",projectId:"proj-1",provider:"our_git",sourceReady:true,ourGitCreationAvailable:false},revision:3});
  // The same slot and key across the turn: React keeps the card mounted.
  assert.equal(inlineCardView(early(2),null).slot,updated.slot);
  assert.equal(inlineCardView(early(2),null).card.kind,updated.card.kind);
  // A hint that answers after Chief's own card arrived is dropped.
  assert.equal(earlyCardFits(0,null),true);
  assert.equal(earlyCardFits(2,placed(2)),true);
  assert.equal(earlyCardFits(2,placed(3)),false);
  assert.equal(earlyCardFits(0,placed(1)),false);
});

test("an early card stands alone until Chief replies, with no progress or workspace line under it",()=>{
  const said=(role,text)=>({id:`${role}-${text}`,role,text});
  const before=[said("user","hi"),said("assistant","Hello."),said("user","connect my github repo")];
  assert.equal(chiefReplyCount(before),1);
  const early={kind:"github",projectId:"proj-1",baseRevision:0,baseReplies:chiefReplyCount(before)};
  assert.equal(earlyCardQuiet(null,before),false);
  assert.equal(earlyCardQuiet(early,before),true);
  // An empty reply still streaming is not a reply yet.
  assert.equal(earlyCardQuiet(early,[...before,said("assistant","  ")]),true);
  // Chief's text reply lands: the usual lines come back.
  assert.equal(earlyCardQuiet(early,[...before,said("assistant","Use the GitHub card below.")]),false);
});

test("tool events surface readable per-tool progress labels matching MCP phrases",()=>{
  assert.equal(toolProgressLabel("research_search"),"Searching your project’s code…");
  assert.equal(toolProgressLabel("system_research_read"),"Reading your project’s code…");
  assert.equal(toolProgressLabel("orient"),"Reading your project to get oriented…");
  assert.equal(toolProgressLabel("source_readiness"),"Checking your project’s repositories…");
  assert.equal(toolProgressLabel("unknown_internal_tool"),null);
  const events=[
    chiefSession,
    chiefTurn,
    {type:"action.input.appended",data:{turnId:"turn:opaque",toolName:"research_search"}},
  ];
  assert.equal(chiefView(events).label,"Searching your project’s code…");
  events.push({type:"action.started",data:{turnId:"turn:opaque",name:"decisions_list"}});
  assert.equal(chiefView(events).label,"Checking your team’s existing decisions…");
  events.push({type:"action.result",data:{turnId:"turn:opaque",result:{toolName:"decisions_list"}}});
  assert.equal(chiefView(events).label,AGENT_WORKING_LABEL);
  // Adam emits `actions.requested` for zero-arg tools and non-streaming tool calls.
  events.push({type:"actions.requested",data:{turnId:"turn:opaque",actions:[{kind:"tool-call",toolName:"orient",input:{}}]}});
  assert.equal(chiefView(events).label,"Reading your project to get oriented…");
  events.push({type:"actions.requested",data:{turnId:"turn:opaque",actions:[{kind:"tool-call",toolName:"context",input:{kind:"threads"}}]}});
  assert.equal(chiefView(events).label,"Reading open threads…");
  events.push({type:"actions.requested",data:{turnId:"turn:opaque",actions:[{kind:"load-skill",input:{name:"triage"}}]}});
  assert.equal(chiefView(events).label,"Reading its guide for this kind of work…");
  assert.equal(toolProgressLabel("knowledge_context"),"Searching project knowledge…");
  assert.equal(toolProgressLabel("search_web"),"Searching the web…");
  assert.equal(toolProgressLabel("media_files"),"Inspecting attached media…");
});

test("terminal message.completed unlocks the turn immediately while tool-calls keeps it active",()=>{
  const toolCallStep=observeChiefResponse([
    chiefSession,
    chiefTurn,
    {type:"message.completed",data:{turnId:"turn:opaque",message:"Let me check.",finishReason:"tool-calls"}},
  ]);
  assert.equal(toolCallStep.sessions.get("chief:session").active.has("turn:opaque"),true);
  for(const finishReason of ["stop","length","content-filter"]){
    const settled=observeChiefResponse([
      chiefSession,
      chiefTurn,
      {type:"message.completed",data:{turnId:"turn:opaque",message:"All set.",finishReason}},
    ]);
    assert.equal(settled.sessions.get("chief:session").active.has("turn:opaque"),false,finishReason);
    assert.equal(settled.sessions.get("chief:session").completed.has("turn:opaque"),true,finishReason);
    assert.equal(chiefResponsePresentation(settled,chiefContact,1_000).working,false,finishReason);
    // Late turn.completed / session.waiting after terminal message.completed stays cleanly settled.
    const afterLate=observeChiefResponse([
      {type:"turn.completed",data:{turnId:"turn:opaque"}},
      {type:"session.waiting",data:{wait:"next-user-message"}},
    ],settled);
    assert.equal(afterLate.sessions.get("chief:session").active.size,0,finishReason);
  }
});

test("a card that comes before Chief's reply text moves into the reply as the turn streams, with one key throughout",()=>{
  const at=(id,type,data)=>({type,meta:{id},data:{turnId:"turn",...data}});
  const source=(id,toolName)=>at(id,"action.result",{result:{toolName,output:{projectId:"proj-1",card:{kind:"github",projectId:"proj-1"}}}});
  const turn=[
    at("asked","message.received",{message:"create a github repo"}),
    source("source","source_repositories_new"),
    at("reply","message.appended",{messageDelta:"Use the GitHub card below."}),
    source("again","source_repositories_list"),
  ];
  // Replay the turn event by event, as the stream delivers it.
  const views=turn.map((_,index)=>inlineCardView(null,projectAgentConversation(turn.slice(0,index+1)).inlineCard)).slice(1);
  // The card's anchor moves: after the person's message, then into Chief's reply once its text lands.
  assert.equal(views[0].card.assistantId,undefined);
  assert.equal(views[0].card.precedingId,"asked:user");
  assert.equal(views[1].card.assistantId,":turn:assistant:0");
  // A later Source result bumps `revision`, which reads again in place.
  assert.deepEqual(views.map(view=>view.revision),[1,1,2]);
  // Only the kind stays: `SystemConversation` keys the card by it at one fixed place, so neither the
  // moving anchor nor a new revision remounts it (`tests/chief-inline-card-stays.browser.mjs` checks that).
  assert.deepEqual(new Set(views.map(view=>view.card.kind)),new Set(["github"]));
});

test("earlier turns that hosted an inline card get a static receipt once the live card moves below",()=>{
  const at=(turnId,id,type,data)=>({type,meta:{id},data:{turnId,...data}});
  const source=(turnId,id,toolName)=>at(turnId,id,"action.result",{result:{toolName,output:{projectId:"proj-1",card:{kind:"github",projectId:"proj-1"}}}});
  const turn1=[
    at("turn_1","u1","message.received",{message:"create a github repo"}),
    source("turn_1","s1a","source_repositories_new"),
    at("turn_1","m1","message.completed",{message:"Use the GitHub card below."}),
    source("turn_1","s1b","source_repositories_list"),
  ];
  // Multiple Source results in the same turn never create a receipt for that turn.
  const afterTurn1=projectAgentConversation(turn1);
  assert.deepEqual(afterTurn1.previousInlineCards,[]);
  assert.deepEqual(movedInlineCards(null,afterTurn1.inlineCard,afterTurn1.previousInlineCards),[]);
  // Before Turn 2's Source result lands, an early card at Send moves the live card below, so Turn 1 gets a receipt right away.
  const earlyTurn2={kind:"github",projectId:"proj-1",baseRevision:afterTurn1.inlineCard.revision,baseReplies:1};
  assert.deepEqual(movedInlineCards(earlyTurn2,afterTurn1.inlineCard,afterTurn1.previousInlineCards),[
    {kind:"github",assistantId:":turn_1:assistant:0",precedingId:"u1:user"},
  ]);
  // Turn 2's Source result lands: Turn 1 stays a receipt and Turn 2 owns the live card.
  const turn2=[
    ...turn1,
    at("turn_2","u2","message.received",{message:"add another repo"}),
    source("turn_2","s2","source_repositories_list"),
    at("turn_2","m2","message.completed",{message:"Use the GitHub card below to add another repo."}),
  ];
  const afterTurn2=projectAgentConversation(turn2);
  assert.equal(afterTurn2.inlineCard?.assistantId,":turn_2:assistant:0");
  assert.deepEqual(afterTurn2.previousInlineCards,[
    {kind:"github",assistantId:":turn_1:assistant:0",precedingId:"u1:user"},
  ]);
  // Even while earlyTurn2 is still set, Turn 2 itself is NOT duplicated as a moved receipt.
  assert.deepEqual(movedInlineCards(earlyTurn2,afterTurn2.inlineCard,afterTurn2.previousInlineCards),[
    {kind:"github",assistantId:":turn_1:assistant:0",precedingId:"u1:user"},
  ]);
  // A third turn adds Turn 2 to the receipts while Turn 3 hosts the live card.
  const afterTurn3=projectAgentConversation([
    ...turn2,
    at("turn_3","u3","message.received",{message:"check github"}),
    source("turn_3","s3","source_readiness"),
    at("turn_3","m3","message.completed",{message:"Still connected."}),
  ]);
  assert.equal(afterTurn3.inlineCard?.assistantId,":turn_3:assistant:0");
  assert.deepEqual(afterTurn3.previousInlineCards,[
    {kind:"github",assistantId:":turn_1:assistant:0",precedingId:"u1:user"},
    {kind:"github",assistantId:":turn_2:assistant:0",precedingId:"u2:user"},
  ]);
});

test("card receipts deduplicate same-anchor orphan or replyless turns and preserve provider",()=>{
  const result=(id,turnId,provider)=>({
    type:"action.result",
    meta:{id},
    data:{...(turnId?{turnId}:{}),result:{toolName:"source_readiness",output:{projectId:"proj-1",...(provider?{provider}:{}),card:{kind:"github",projectId:"proj-1"}}}},
  });
  // Two orphan card results (no turnId) after the same user message produce no receipt while live, and one receipt once moved.
  const twoOrphans=[
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"connect repo"}},
    result("o1",undefined,"github"),
    result("o2",undefined,"our_git"),
  ];
  const orphansLive=projectAgentConversation(twoOrphans);
  assert.deepEqual(orphansLive.previousInlineCards,[]);
  const early={kind:"github",projectId:"proj-1",baseRevision:orphansLive.inlineCard.revision,baseReplies:0};
  assert.deepEqual(movedInlineCards(early,orphansLive.inlineCard,orphansLive.previousInlineCards),[
    {kind:"github",provider:"our_git",assistantId:undefined,precedingId:"u1:user"},
  ]);
  // Two replyless turns sharing precedingId collapse to a single receipt when a later turn takes the live card.
  const replylessMoved=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"connect repo"}},
    result("r1","turn_1","github"),
    result("r2","turn_2","our_git"),
    {type:"message.received",meta:{id:"u3"},data:{turnId:"turn_3",message:"check again"}},
    result("r3","turn_3","github"),
    {type:"message.completed",meta:{id:"m3"},data:{turnId:"turn_3",message:"Updated."}},
  ]);
  assert.equal(replylessMoved.inlineCard?.assistantId,":turn_3:assistant:0");
  assert.deepEqual(replylessMoved.previousInlineCards,[
    {kind:"github",provider:"our_git",assistantId:undefined,precedingId:"u1:user"},
  ]);
});

test("a turn stopped while its text streams keeps the text and says it was stopped",()=>{
  const stopped=[
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"Explain it"}},
    {type:"message.appended",meta:{id:"a1"},data:{turnId:"turn_1",messageDelta:"The first "}},
    {type:"message.appended",meta:{id:"a2"},data:{turnId:"turn_1",messageDelta:"part"}},
    {type:"turn.cancelled",meta:{id:"c1"},data:{turnId:"turn_1"}},
  ];
  const shown=[["user","Explain it"],["assistant","The first part"],["status",CANCELLED_TURN_LABEL]];
  assert.deepEqual(projectAgentConversation(stopped).messages.map(message=>[message.role,message.text]),shown);
  // The stored conversation keeps the same events, so a reload shows the same.
  assert.deepEqual(projectAgentConversation(mergeAgentHistory([],stopped)).messages.map(message=>[message.role,message.text]),shown);
});

test("cancelled and empty completed turns surface explicit status lines without counting as replies",()=>{
  const cancelled=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"Audit logs"}},
    {type:"turn.cancelled",meta:{id:"c1"},data:{turnId:"turn_1"}},
    {type:"message.received",meta:{id:"u2"},data:{turnId:"turn_2",message:"Try again"}},
    {type:"message.completed",meta:{id:"m2"},data:{turnId:"turn_2",message:"   "}},
    {type:"turn.completed",meta:{id:"t2"},data:{turnId:"turn_2"}},
  ]);
  assert.deepEqual(cancelled.messages.map(message=>[message.role,message.text]),[
    ["user","Audit logs"],
    ["status",CANCELLED_TURN_LABEL],
    ["user","Try again"],
    ["status",EMPTY_TURN_LABEL],
  ]);
  assert.equal(chiefReplyCount(cancelled.messages),0);
  // Turns with a visible reply, inline card, created thread, or turn failure do not add an empty-turn line.
  const withReply=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"Hello"}},
    {type:"message.completed",meta:{id:"m1"},data:{turnId:"turn_1",message:"Hi!"}},
    {type:"turn.completed",meta:{id:"t1"},data:{turnId:"turn_1"}},
  ]);
  assert.deepEqual(withReply.messages.map(message=>[message.role,message.text]),[["user","Hello"],["assistant","Hi!"]]);
  const withCard=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"Connect repo"}},
    {type:"action.result",meta:{id:"a1"},data:{turnId:"turn_1",result:{toolName:"source_readiness",output:{projectId:"p1",card:{kind:"github",projectId:"p1"}}}}},
    {type:"turn.completed",meta:{id:"t1"},data:{turnId:"turn_1"}},
  ]);
  assert.deepEqual(withCard.messages.map(message=>[message.role,message.text]),[["user","Connect repo"]]);
  const withFailed=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"Fail"}},
    {type:"turn.failed",meta:{id:"f1"},data:{turnId:"turn_1"}},
    {type:"turn.completed",meta:{id:"t1"},data:{turnId:"turn_1"}},
  ]);
  assert.deepEqual(withFailed.messages.map(message=>[message.role,message.text]),[["user","Fail"]]);
  // A turn that requested input or authorization, or was already cancelled, never adds an empty-turn line on turn.completed.
  const withInput=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"Deploy?"}},
    {type:"input.requested",meta:{id:"q1"},data:{turnId:"turn_1",requests:[{requestId:"req-1"}]}},
    {type:"turn.completed",meta:{id:"t1"},data:{turnId:"turn_1"}},
  ]);
  assert.deepEqual(withInput.messages.map(message=>[message.role,message.text]),[["user","Deploy?"]]);
  const withAuth=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"Connect"}},
    {type:"authorization.required",meta:{id:"a1"},data:{turnId:"turn_1"}},
    {type:"turn.completed",meta:{id:"t1"},data:{turnId:"turn_1"}},
  ]);
  assert.deepEqual(withAuth.messages.map(message=>[message.role,message.text]),[["user","Connect"]]);
  const cancelledThenCompleted=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"Stop me"}},
    {type:"turn.cancelled",meta:{id:"c1"},data:{turnId:"turn_1"}},
    {type:"turn.completed",meta:{id:"t1"},data:{turnId:"turn_1"}},
  ]);
  assert.deepEqual(cancelledThenCompleted.messages.map(message=>[message.role,message.text]),[
    ["user","Stop me"],
    ["status",CANCELLED_TURN_LABEL],
  ]);
});

test("same-turn follow-up source card preserves named newRepository, while a later turn does not inherit it",()=>{
  const projected=projectAgentConversation([
    {type:"action.result",meta:{id:"a1"},data:{turnId:"turn_1",result:{toolName:"source_repositories_new",output:{projectId:"p1",provider:"github",card:{kind:"github",projectId:"p1",newRepository:{name:"chief-qa-demo"}}}}}},
    {type:"action.result",meta:{id:"a2"},data:{turnId:"turn_1",result:{toolName:"source_repositories_list",output:{projectId:"p1",provider:"github",card:{kind:"github",projectId:"p1",openPicker:true}}}}},
  ]);
  assert.deepEqual(projected.inlineCard?.newRepository,{name:"chief-qa-demo"});
  assert.equal(projected.inlineCard?.openPicker,true);
  const nextTurn=projectAgentConversation([
    {type:"action.result",meta:{id:"a1"},data:{turnId:"turn_1",result:{toolName:"source_repositories_new",output:{projectId:"p1",provider:"github",card:{kind:"github",projectId:"p1",newRepository:{name:"chief-qa-demo"}}}}}},
    {type:"action.result",meta:{id:"a2"},data:{turnId:"turn_2",result:{toolName:"source_repositories_list",output:{projectId:"p1",provider:"github",card:{kind:"github",projectId:"p1",openPicker:true}}}}},
  ]);
  assert.equal(nextTurn.inlineCard?.newRepository,undefined);
  assert.equal(nextTurn.inlineCard?.openPicker,true);
});

test("create_prototype results project onto mediaAnchors and orphanMediaAnchors with strict UUID and URL checks",()=>{
  const idA="11111111-1111-4111-8111-111111111111";
  const idB="22222222-2222-4222-8222-222222222222";
  const proto=(output,extra={})=>({
    type:"action.result",
    data:{turnId:extra.turnId??"turn_0",stepIndex:0,result:{toolName:"create_prototype",isError:extra.isError??false,output}},
  });
  const projected=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_0",message:"Make a mockup"}},
    proto({mediaId:idA,kind:"html",caption:"Pricing calculator",url:`http://localhost:3000/api/v1/media/${idA}`,previewUrl:`http://localhost:3000/api/v1/media/${idA}/preview`}),
    // Invalid UUID, wrong path, and error results are ignored.
    proto({mediaId:"not-a-uuid",kind:"html",caption:"Bad",url:"/api/v1/media/not-a-uuid"}),
    proto({mediaId:idB,kind:"html",caption:"Wrong path",url:`https://evil.example/other/${idB}`}),
    proto({mediaId:idB,kind:"html",caption:"Errored",url:`/api/v1/media/${idB}`},{isError:true}),
    reply("Here is the interactive Pricing calculator."),
    // A second turn with a prototype and no text lands in orphanMediaAnchors and does not emit EMPTY_TURN_LABEL.
    {type:"message.received",meta:{id:"u2"},data:{turnId:"turn_1",message:"Another"}},
    proto({mediaId:idB,kind:"html",caption:"Timeline widget",url:`/api/v1/media/${idB}`},{turnId:"turn_1"}),
    {type:"turn.completed",meta:{id:"t2"},data:{turnId:"turn_1"}},
  ]);
  const assistant=projected.messages.find(m=>m.role==="assistant");
  assert.ok(assistant);
  assert.deepEqual(projected.mediaAnchors.get(assistant.id),[
    {mediaId:idA,kind:"html",caption:"Pricing calculator",url:`/api/v1/media/${idA}`,previewUrl:`/api/v1/media/${idA}/preview`},
  ]);
  const secondUser=projected.messages.find(m=>m.role==="user"&&m.text==="Another");
  assert.ok(secondUser);
  assert.deepEqual(projected.orphanMediaAnchors.get(secondUser.id),[
    {mediaId:idB,kind:"html",caption:"Timeline widget",url:`/api/v1/media/${idB}`},
  ]);
  assert.equal(projected.messages.some(m=>m.text===EMPTY_TURN_LABEL),false);
  assert.equal(toolProgressLabel("create_prototype"),"Building an interactive prototype…");
});

test("transient threads list card is cleared by follow-up tools or input requests while explicit lists stay",()=>{
  const threadsResult=(id,turnId="turn_1",toolName="context")=>({
    type:"action.result",
    meta:{id},
    data:{
      turnId,
      result:{
        toolName,
        output:{
          threads:[{id:"t1",title:"Existing thread"}],
          card:{
            kind:"threads",
            title:"Threads",
            status:{label:"1 thread",tone:"neutral"},
            draw:"open",
            summary:"1 thread(s) in this project.",
            link:{url:"https://foundry.tryhamster.com/#threads",label:"Open in Hamster"},
            data:{items:[{id:"t1",title:"Existing thread",state:"in_progress"}],total:1,truncated:false},
          },
        },
      },
    },
  });
  // 1. Explicit list request (only context(kind: "threads") + optional housekeeping clock) keeps the card.
  const explicit=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"show me open threads"}},
    threadsResult("a1"),
    {type:"action.result",meta:{id:"a2"},data:{turnId:"turn_1",result:{toolName:"clock",output:{now:"2026-12-12T00:00:00Z"}}}},
    {type:"message.completed",meta:{id:"m1"},data:{turnId:"turn_1",message:"Here are the open threads."}},
  ]);
  assert.equal(explicit.inlineCard?.kind,"threads");

  // 2. Pre-flight threads lookup followed by an empty q-search or research tool clears the transient Threads card.
  const preflight=projectAgentConversation([
    {type:"message.received",meta:{id:"u2"},data:{turnId:"turn_1",message:"deliver this"}},
    threadsResult("a1"),
    {type:"action.result",meta:{id:"a2"},data:{turnId:"turn_1",result:{toolName:"context",output:[]}}},
    {type:"message.completed",meta:{id:"m2"},data:{turnId:"turn_1",message:"No conflicts found. Starting delivery."}},
  ]);
  assert.equal(preflight.inlineCard,null);

  // 3. Pre-flight threads lookup followed by input.requested (ask_question) clears the transient Threads card.
  const withQuestion=projectAgentConversation([
    {type:"message.received",meta:{id:"u3"},data:{turnId:"turn_1",message:"deliver this"}},
    threadsResult("a1"),
    {type:"input.requested",meta:{id:"q1"},data:{turnId:"turn_1",requests:[{requestId:"req-1"}]}},
    {type:"message.completed",meta:{id:"m3"},data:{turnId:"turn_1",message:"Which repository should I target?"}},
  ]);
  assert.equal(withQuestion.inlineCard,null);

  // 4. Silent pre-flight threads lookup (server omitted card) never emits a Threads card even with no follow-up tool.
  const silent=projectAgentConversation([
    {type:"message.received",meta:{id:"u4"},data:{turnId:"turn_1",message:"deliver this"}},
    {type:"action.result",meta:{id:"a1"},data:{turnId:"turn_1",result:{toolName:"context",output:[{id:"t1",title:"Existing thread"}]}}},
    {type:"message.completed",meta:{id:"m4"},data:{turnId:"turn_1",message:"Existing thread already covers this."}},
  ]);
  assert.equal(silent.inlineCard,null);

  // 5. Dropping Turn 2's transient threads card preserves Turn 1's original revision so an early card is not overwritten.
  const turn1Card={
    type:"action.result",
    meta:{id:"s1"},
    data:{turnId:"turn_1",result:{toolName:"source_readiness",output:{projectId:"p1",provider:"github",card:{kind:"github",projectId:"p1"}}}},
  };
  const afterTurn1=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"connect github"}},
    turn1Card,
    {type:"message.completed",meta:{id:"m1"},data:{turnId:"turn_1",message:"Connect below."}},
  ]);
  const turn1Revision=afterTurn1.inlineCard?.revision;
  assert.equal(turn1Revision,1);
  const afterTurn2Transient=projectAgentConversation([
    {type:"message.received",meta:{id:"u1"},data:{turnId:"turn_1",message:"connect github"}},
    turn1Card,
    {type:"message.completed",meta:{id:"m1"},data:{turnId:"turn_1",message:"Connect below."}},
    {type:"message.received",meta:{id:"u2"},data:{turnId:"turn_2",message:"deliver this"}},
    threadsResult("t2","turn_2"),
    {type:"action.result",meta:{id:"t2b"},data:{turnId:"turn_2",result:{toolName:"context",output:[]}}},
    {type:"message.completed",meta:{id:"m2"},data:{turnId:"turn_2",message:"Checking repos."}},
  ]);
  assert.equal(afterTurn2Transient.inlineCard?.kind,"github");
  assert.equal(afterTurn2Transient.inlineCard?.revision,turn1Revision);
});
