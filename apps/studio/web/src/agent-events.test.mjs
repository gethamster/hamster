import test from "node:test";
import assert from "node:assert/strict";
import { agentMessages } from "./agent-events.ts";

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
