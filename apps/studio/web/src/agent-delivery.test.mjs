import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { agentDeliveryError, agentFailureReason, agentResponseError, turnFailure } from "./agent-delivery.mjs";
import refusals from "./model-refusals.json" with { type: "json" };
import turnFailures from "./turn-failures.json" with { type: "json" };

const { upstream: UPSTREAM } = JSON.parse(readFileSync(new URL("../tests/fixtures/failed-turns.json", import.meta.url), "utf8"));
const line = ({ reason, next }) => `${reason} ${next}`;
const MODEL_FAILED = line(turnFailures.failures.model_call_failed);
const OTHER_FAILED = line(turnFailures.unknown);

test("a stopped workflow offers the saved conversation without exposing the usage handoff", () => {
  const event = { type: "session.failed", data: { code: "WORKFLOW_EXECUTION_FAILED",
    message: "The prior Session usage handoff could not be verified.",
    details: { errorId: "9de8bf72-f777-4167-803b-000aaf8cf7ff" } } };
  const shown = agentFailureReason(event);
  console.log(`restart failure replay: ${shown}`);
  assert.equal(shown, "Hamster's conversation stopped unexpectedly. Send a message to continue from the saved conversation. (Error 9de8bf72-f777-4167-803b-000aaf8cf7ff)");
  assert.equal(turnFailure(event).retryable, true);
});

test("every coded refusal reads as its own sentence in Chief and in a thread, whatever the message says", () => {
  for (const [code, sentence] of Object.entries(refusals.sentences)) {
    for (const type of ["turn.failed", "session.failed"]) {
      for (const failureCode of ["MODEL_CALL_FAILED", "MODEL_SELECTION_FAILED"]) {
        for (const retryability of [{ retryable: false }, {}, { retryable: true }]) {
          const failure = { type, data: { code: failureCode, message: UPSTREAM, details: { personFacingReason: code, ...retryability } } };
          assert.equal(agentFailureReason(failure), sentence, code);
          assert.equal(agentResponseError([failure]), sentence, code);
          assert.equal(turnFailure(failure).retryable, refusals.retryable[code], code);
        }
      }
    }
  }
});

// Foundry, 25 November 2026: Studio's database pool refused model admission, and every client
// read the failure as the model's. The harness's typed failure says the call never started.
test("a model call that did not start says Studio failed, that sending again will not help, and its error id", () => {
  const failure = { type: "turn.failed", meta: { id: "01JDXV7Q" }, data: { code: "MODEL_CALL_FAILED", message: "Hosted model broker is unavailable.",
    details: { errorId: "err_7c1" },
    failure: { success: false, code: "model_call_not_started", reason: "The model call did not start.", effect: "none", retryable: false, next: "Send a message." } } };
  const read = turnFailure(failure);
  assert.deepEqual(read, { code: "model_call_not_started", ...turnFailures.failures.model_call_not_started, retryable: false, errorId: "err_7c1" });
  assert.equal(agentResponseError([failure, { type: "session.waiting" }]), `${line(turnFailures.failures.model_call_not_started)} (Error err_7c1)`);
  assert.doesNotMatch(agentFailureReason(failure), /broker|selected model/);
});

// Foundry, 17 December 2026 (error 20384375-…): OpenRouter rate limited particle-1 until the
// agent's wait was used up. The agent now names the reason, so the reader learns the provider is
// rate limiting and that sending again later can help, not that Hamster failed.
test("a rate-limited call says the provider is rate limiting and can be retried", () => {
  const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message: UPSTREAM,
    details: { errorId: "20384375-17d9-4942-819e-a9d0dd8b9db8", personFacingReason: "model_provider_rate_limited", retryable: false },
    failure: { success: false, code: "model_access_refused", reason: "The model call was refused.", effect: "none", retryable: false, next: "Send a message." } } };
  const read = turnFailure(failure);
  assert.equal(read.code, "model_provider_rate_limited");
  assert.equal(read.retryable, true);
  assert.equal(agentFailureReason(failure),
    "The model provider is rate limiting calls, so the model was not asked. Try again in a few minutes. (Error 20384375-17d9-4942-819e-a9d0dd8b9db8)");
  assert.doesNotMatch(agentFailureReason(failure), /people who run|could not start/);
});

test("a code Studio does not know yet reads with the envelope's own fixed sentences", () => {
  const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message: UPSTREAM,
    failure: { code: "model_route_closed", reason: "The model route is closed.", next: "Select another model.", retryable: true } } };
  assert.equal(agentFailureReason(failure), "The model route is closed. Select another model.");
  const odd = { ...failure, data: { ...failure.data, failure: { code: "model_route_closed", reason: "<b>upstream</b>", retryable: true } } };
  assert.equal(agentFailureReason(odd), OTHER_FAILED);
});

test("an earlier agent's message reads only when it is exactly one of Studio's sentences", () => {
  // An agent from before agent-harness level 2 passes Studio's sentence on as the message.
  for (const sentence of [...Object.values(refusals.sentences), ...refusals.earlierSentences]) {
    const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message: sentence } };
    assert.equal(agentFailureReason(failure), sentence);
    assert.equal(agentResponseError([failure]), sentence);
  }
  for (const message of [UPSTREAM, "Sign in to continue.", `${refusals.sentences.conversation_model_budget_used} `, "hosted_model_not_enrolled"]) {
    const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message } };
    assert.equal(agentFailureReason(failure), MODEL_FAILED, message);
    assert.equal(agentResponseError([failure]), MODEL_FAILED, message);
  }
});

test("an unknown reason, a reason out of place, or a message alone never reads as the event's text", () => {
  const coded = refusals.sentences.hosted_model_not_enrolled;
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
      const shown = code === "MODEL_CALL_FAILED" ? MODEL_FAILED : OTHER_FAILED;
      assert.equal(agentFailureReason(failure), shown, JSON.stringify(detail));
      assert.equal(agentResponseError([failure]), shown, JSON.stringify(detail));
    }
  }
  for (const type of ["turn.failed", "session.failed"]) {
    for (const code of ["TOOL_CALL_FAILED", "unknown_code", undefined]) {
      const failure = { type, data: { code, message: coded, details: { personFacingReason: "hosted_model_not_enrolled", retryable: false } } };
      assert.equal(agentFailureReason(failure), OTHER_FAILED);
      assert.equal(agentResponseError([failure]), OTHER_FAILED);
    }
  }
  const tool = { type: "turn.failed", data: { code: "TOOL_EXECUTION_FAILED", message: UPSTREAM } };
  assert.equal(agentFailureReason(tool), line(turnFailures.failures.tool_execution_failed));
});

test("Chief shows a failed turn only while it is the latest terminal event", () => {
  const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", details: { personFacingReason: "hosted_model_not_enrolled", retryable: false } } };
  assert.equal(agentResponseError([failure, { type: "session.waiting" }]), refusals.sentences.hosted_model_not_enrolled);
  for (const type of ["turn.started", "turn.completed", "turn.cancelled", "session.completed"]) {
    assert.equal(agentResponseError([failure, { type }]), "");
  }
  for (const type of ["model.call.failed", "model.selection.failed", "tool.failed", "session.waiting", "message.received"]) {
    assert.equal(agentResponseError([{ ...failure, type }]), "");
  }
  // A session that failed after its turn: the turn's event says why.
  const empty = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", failure: { code: "model_reply_empty", retryable: true } } };
  assert.equal(agentResponseError([empty, { type: "session.failed", data: { code: "SESSION_FAILED" } }]), line(turnFailures.failures.model_reply_empty));
  assert.equal(agentResponseError([{ type: "session.failed", data: { code: "MODEL_SELECTION_FAILED" } }]), OTHER_FAILED);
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

test("an unconfirmed operation requires reconciliation instead of another Slack answer", () => {
  for (const data of [
    { code: "SESSION_EFFECT_OUTCOME_UNKNOWN" },
    { code: "session_effect_outcome_unknown" },
    { code: "SESSION_FAILED", failure: { code: "session_effect_outcome_unknown", retryable: true } },
  ]) {
    const event = { type: "session.failed", data: { ...data, message: UPSTREAM, details: { errorId: "interrupted-operation" } } };
    assert.equal(turnFailure(event).retryable, false);
    assert.equal(agentResponseError([{ type: "turn.failed", data: { code: "MODEL_CALL_FAILED" } }, event]), agentFailureReason(event));
    assert.equal(agentFailureReason(event), `${line(turnFailures.failures.session_effect_outcome_unknown)} (Error interrupted-operation)`);
    assert.doesNotMatch(agentFailureReason(event), /Send a message|usage handoff|UPSTREAM/);
  }
});
