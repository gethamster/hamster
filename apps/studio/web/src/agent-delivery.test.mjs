import test from "node:test";
import assert from "node:assert/strict";
import { MODEL_REFUSALS, agentDeliveryError, agentFailureReason, agentResponseError } from "./agent-delivery.mjs";

const UPSTREAM = "Upstream 429 from api.provider.example: org-7f3a quota exceeded";

test("every coded refusal reads as its own sentence in Chief and in a thread", () => {
  assert.equal(Object.keys(MODEL_REFUSALS).length, 10);
  assert.equal(MODEL_REFUSALS.conversation_model_budget_used, "This conversation has used its model allowance for now. Try again later.");
  for (const [code, sentence] of Object.entries(MODEL_REFUSALS)) {
    for (const type of ["turn.failed", "session.failed"]) {
      const failure = { type, data: { code: "MODEL_CALL_FAILED", message: UPSTREAM, details: { personFacingReason: code, retryable: false } } };
      assert.equal(agentFailureReason(failure), sentence, code);
      assert.equal(agentResponseError([failure]), sentence, code);
    }
  }
});

test("an unknown reason or a message alone never reads as the event's text", () => {
  for (const data of [
    { code: "MODEL_CALL_FAILED", message: UPSTREAM },
    { code: "MODEL_CALL_FAILED", message: UPSTREAM, details: { personFacingReason: "unknown_reason" } },
    { code: "MODEL_CALL_FAILED", message: UPSTREAM, details: { personFacingReason: "toString" } },
    { code: "TOOL_CALL_FAILED", message: UPSTREAM, details: { personFacingReason: "conversation_model_budget_used" } },
  ]) {
    const failure = { type: "turn.failed", data };
    // The thread view shows its fixed line when there is no reason (`useAgentConversation`).
    assert.equal(agentFailureReason(failure), undefined, JSON.stringify(data));
    assert.doesNotMatch(agentResponseError([failure]), /Upstream|api\.provider|org-7f3a/);
  }
  assert.equal(agentResponseError([{ type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message: UPSTREAM } }]), "Chief couldn’t get a response from the selected model. Try again.");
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

test("Chief shows a safe terminal model failure and clears it when the next turn starts", () => {
  const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message: "private upstream detail" } };
  assert.match(agentResponseError([failure, { type: "session.waiting" }]), /selected model/);
  assert.doesNotMatch(agentResponseError([failure]), /private upstream detail/);
  assert.equal(agentResponseError([failure, { type: "turn.started" }]), "");
  assert.equal(agentResponseError([failure, { type: "turn.completed" }]), "");
  assert.match(agentResponseError([{ type: "session.failed", data: { code: "MODEL_SELECTION_FAILED" } }]), /selected model/);
  assert.match(agentResponseError([{ type: "session.failed" }]), /couldn’t complete/);
});

test("Chief shows the exact enrollment refusal for terminal model failures using only the known reason", () => {
  for (const type of ["turn.failed", "session.failed"]) {
    for (const code of ["MODEL_CALL_FAILED", "MODEL_SELECTION_FAILED"]) {
      for (const retryability of [{ retryable: false }, {}, { retryable: true }]) {
        const failure = { type, data: { code, message: "private upstream detail", details: { personFacingReason: "hosted_model_not_enrolled", ...retryability } } };
        assert.equal(agentResponseError([failure]), "The hosted model is not enrolled for this instance. Ask your instance operator to enroll it.");
      }
    }
  }
});

test("Chief keeps unknown and historical model failures generic without trusting prose", () => {
  for (const code of ["MODEL_CALL_FAILED", "MODEL_SELECTION_FAILED"]) {
    for (const detail of [
      {},
      { details: { personFacingReason: "unknown_reason", retryable: false } },
      { message: "The hosted model is not enrolled for this instance. Ask your instance operator to enroll it." },
      { message: "hosted_model_not_enrolled", details: { retryable: false } },
      { message: "hosted_model_not_enrolled", details: { personFacingReason: "unknown_reason", retryable: false } },
      { details: { message: "The hosted model is not enrolled for this instance. Ask your instance operator to enroll it.", retryable: false } },
    ]) {
      const failure = { type: "turn.failed", data: { code, ...detail } };
      assert.equal(agentResponseError([failure]), "Chief couldn’t get a response from the selected model. Try again.");
    }
  }
});

test("Chief does not apply the enrollment reason to other terminal failures", () => {
  for (const type of ["turn.failed", "session.failed"]) {
    for (const code of ["TOOL_CALL_FAILED", "unknown_code", undefined]) {
      const failure = { type, data: { code, details: { personFacingReason: "hosted_model_not_enrolled", retryable: false } } };
      assert.equal(agentResponseError([failure]), "Chief couldn’t complete this reply. Try again.");
    }
  }
});

test("Chief does not show enrollment reasons from nonterminal events", () => {
  for (const type of ["model.call.failed", "model.selection.failed", "tool.failed", "session.waiting", "message.received"]) {
    const event = { type, data: { code: "MODEL_CALL_FAILED", details: { personFacingReason: "hosted_model_not_enrolled", retryable: false } } };
    assert.equal(agentResponseError([event]), "");
  }
});

test("Chief clears the enrollment refusal at the next turn or completed session", () => {
  const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", details: { personFacingReason: "hosted_model_not_enrolled", retryable: false } } };
  for (const type of ["turn.started", "turn.completed", "turn.cancelled", "session.completed"]) {
    assert.equal(agentResponseError([failure, { type }]), "");
  }
});

test("Chief does not trust a top-level enrollment reason without the typed detail", () => {
  for (const type of ["turn.failed", "session.failed"]) {
    for (const code of ["MODEL_CALL_FAILED", "MODEL_SELECTION_FAILED"]) {
      const failure = { type, data: { code, reason: "hosted_model_not_enrolled", retryable: false } };
      assert.equal(agentResponseError([failure]), "Chief couldn’t get a response from the selected model. Try again.");
    }
  }
});
