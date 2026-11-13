import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { MODEL_REFUSALS, agentDeliveryError, agentFailureReason, agentResponseError } from "./agent-delivery.mjs";
import refusals from "./model-refusals.json" with { type: "json" };

const { upstream: UPSTREAM } = JSON.parse(readFileSync(new URL("../tests/fixtures/failed-turns.json", import.meta.url), "utf8"));
const MODEL_FAILED = "Chief couldn’t get a response from the selected model. Try again.";
const OTHER_FAILED = "Chief couldn’t complete this reply. Try again.";

test("every coded refusal reads as its own sentence in Chief and in a thread, whatever the message says", () => {
  assert.deepEqual(MODEL_REFUSALS, refusals.sentences);
  for (const [code, sentence] of Object.entries(MODEL_REFUSALS)) {
    for (const type of ["turn.failed", "session.failed"]) {
      for (const failureCode of ["MODEL_CALL_FAILED", "MODEL_SELECTION_FAILED"]) {
        for (const retryability of [{ retryable: false }, {}, { retryable: true }]) {
          const failure = { type, data: { code: failureCode, message: UPSTREAM, details: { personFacingReason: code, ...retryability } } };
          assert.equal(agentFailureReason(failure), sentence, code);
          assert.equal(agentResponseError([failure]), sentence, code);
        }
      }
    }
  }
});

test("an earlier agent's message reads only when it is exactly one of Studio's sentences", () => {
  // An agent from before agent-harness level 2 passes Studio's sentence on as the message.
  for (const sentence of [...Object.values(MODEL_REFUSALS), ...refusals.earlierSentences]) {
    const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message: sentence } };
    assert.equal(agentFailureReason(failure), sentence);
    assert.equal(agentResponseError([failure]), sentence);
  }
  for (const message of [UPSTREAM, "Sign in to continue.", `${MODEL_REFUSALS.conversation_model_budget_used} `, "hosted_model_not_enrolled"]) {
    const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message } };
    assert.equal(agentFailureReason(failure), undefined, message);
    assert.equal(agentResponseError([failure]), MODEL_FAILED, message);
  }
});

test("an unknown reason, a reason out of place, or a message alone never reads as the event's text", () => {
  const coded = MODEL_REFUSALS.hosted_model_not_enrolled;
  for (const code of ["MODEL_CALL_FAILED", "MODEL_SELECTION_FAILED"]) {
    for (const detail of [
      {},
      { message: UPSTREAM },
      { message: UPSTREAM, details: { personFacingReason: "unknown_reason", retryable: false } },
      { message: UPSTREAM, details: { personFacingReason: "toString" } },
      { reason: "hosted_model_not_enrolled", retryable: false },
      { details: { message: coded, retryable: false } },
    ]) {
      const failure = { type: "turn.failed", data: { code, ...detail } };
      // The thread view shows its fixed line when there is no reason (`useAgentConversation`).
      assert.equal(agentFailureReason(failure), undefined, JSON.stringify(detail));
      assert.equal(agentResponseError([failure]), MODEL_FAILED, JSON.stringify(detail));
    }
  }
  for (const type of ["turn.failed", "session.failed"]) {
    for (const code of ["TOOL_CALL_FAILED", "unknown_code", undefined]) {
      const failure = { type, data: { code, message: coded, details: { personFacingReason: "hosted_model_not_enrolled", retryable: false } } };
      assert.equal(agentFailureReason(failure), undefined);
      assert.equal(agentResponseError([failure]), OTHER_FAILED);
    }
  }
});

test("Chief shows a failed turn only while it is the latest terminal event", () => {
  const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", details: { personFacingReason: "hosted_model_not_enrolled", retryable: false } } };
  assert.equal(agentResponseError([failure, { type: "session.waiting" }]), MODEL_REFUSALS.hosted_model_not_enrolled);
  for (const type of ["turn.started", "turn.completed", "turn.cancelled", "session.completed"]) {
    assert.equal(agentResponseError([failure, { type }]), "");
  }
  for (const type of ["model.call.failed", "model.selection.failed", "tool.failed", "session.waiting", "message.received"]) {
    assert.equal(agentResponseError([{ ...failure, type }]), "");
  }
  assert.equal(agentResponseError([{ type: "session.failed", data: { code: "MODEL_SELECTION_FAILED" } }]), MODEL_FAILED);
  assert.equal(agentResponseError([{ type: "session.failed" }]), OTHER_FAILED);
});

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
