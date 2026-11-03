import test from "node:test";
import assert from "node:assert/strict";
import { agentDeliveryError, agentResponseError } from "./agent-delivery.mjs";

test("durable admission rejection tells its sender to retry after the active turn", () => {
  const event = {type:"delivery.rejected",data:{deliveryIds:["alice:operation-1"],reason:"actor_scope_conflict",turnId:"active-turn"}};
  assert.match(agentDeliveryError([event], "alice"), /not admitted.*Wait/);
  assert.equal(agentDeliveryError([event], "bob"), "");
  assert.equal(agentDeliveryError([event], "ali"), "");
  const admitted = {type:"message.received",meta:{deliveryIds:["alice:operation-2"]},data:{message:"legitimate follow-up"}};
  assert.equal(agentDeliveryError([event, admitted], "alice"), "");
});

test("history never renders unrecognized reasons or untrusted rejection text", () => {
  const event = {type:"delivery.rejected",data:{deliveryIds:["alice:operation-1"],reason:"secret foreign text",message:"secret"}};
  assert.equal(agentDeliveryError([event], "alice"), "");
  assert.equal(agentDeliveryError([{type:"message.received",data:{deliveryIds:["alice:operation-1"]}}], "alice"), "");
});

test("Chief shows a safe terminal model failure and clears it when the next turn starts", () => {
  const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message: "private upstream detail" } };
  assert.match(agentResponseError([failure, { type: "session.waiting" }]), /selected model/);
  assert.doesNotMatch(agentResponseError([failure]), /private upstream detail/);
  assert.equal(agentResponseError([failure, { type: "turn.started" }]), "");
  assert.equal(agentResponseError([failure, { type: "turn.completed" }]), "");
  assert.match(agentResponseError([{ type: "session.failed", data: { code: "MODEL_SELECTION_FAILED" } }]), /selected model/);
  assert.match(agentResponseError([{ type: "session.failed" }]), /couldn’t complete/);
});
