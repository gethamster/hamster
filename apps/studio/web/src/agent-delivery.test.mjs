import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { agentDeliveryError, agentFailureReason, agentResponseError, askAdministrator, failureParts, latestTurnFailure, namedConnection, namedModel, onFailedThread, turnFailure } from "./agent-delivery.mjs";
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

// Studio did not admit an outside agent's message, or has no model for the thread: the turn fails
// with the sentence as its message.
test("a refusal before the model choice reads why and whether to try again", () => {
  for (const [code, retryable] of [["outside_agent_not_allowed", false], ["outside_agent_check_failed", true], ["thread_has_no_model", false]]) {
    const message = refusals.sentences[code];
    const failure = { type: "turn.failed", data: { code: "MODEL_SELECTION_FAILED", message,
      failure: { success: false, code: "model_choice_failed", reason: "The model could not be chosen.", effect: "none", retryable: true, next: "Send a message to continue." } } };
    assert.equal(agentFailureReason(failure), message);
    assert.equal(turnFailure(failure).code, code);
    assert.equal(turnFailure(failure).retryable, retryable);
  }
});

// The model choice and the agent's own files come before every model call, so the turn may
// already have done work: the reader continues and does not send the message again.
test("a step that could not be prepared says what failed and that the work before it stands", () => {
  for (const [code, reason] of [
    ["model_choice_failed", "Hamster could not choose the model for this conversation."],
    ["sandbox_files_not_written", "Hamster could not write its working files to its sandbox."],
  ]) {
    const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message: UPSTREAM,
      failure: { success: false, code, reason: "The agent's sentence.", effect: "none", retryable: true, next: "The agent's next step." } } };
    assert.equal(agentFailureReason(failure), `${reason} The work before it stands. Send a message to continue.`);
    assert.equal(turnFailure(failure).retryable, true);
  }
});

// The model refused nothing: the conversation, or what Hamster sends with every message, does not
// fit its context. The reader learns whether a new conversation helps, or only another model does.
test("a conversation that does not fit says what helps", () => {
  for (const [code, sentence] of [
    ["conversation_too_long", "This conversation does not fit in the model's context. Start a new conversation with a short message, or choose a model with a larger context in Settings."],
    ["model_context_too_small", "This model's context is too small for Hamster. Choose a model with a larger context in Settings."],
    ["model_request_refused", "The model refused this request. Start a new conversation, or select another model."],
  ]) {
    const failure = { type: "turn.failed", data: { code: "COMPACTION_FAILED", message: UPSTREAM,
      failure: { success: false, code, reason: "The agent's sentence.", effect: "none", retryable: false, next: "The agent's next step." } } };
    assert.equal(agentFailureReason(failure), sentence);
    assert.equal(turnFailure(failure).retryable, false);
  }
});

test("a conversation that does not fit links to the model choice, or names an administrator", () => {
  for (const [code, link, asks] of [
    ["conversation_too_long", "choose a model with a larger context in Settings",
      "This conversation does not fit in the model's context. Start a new conversation with a short message, or ask an administrator to choose a model with a larger context."],
    ["model_context_too_small", "Choose a model with a larger context in Settings",
      "This model's context is too small for Hamster. Ask an administrator to choose a model with a larger context."],
  ]) {
    const sentence = line(turnFailures.failures[code]);
    const parts = failureParts(sentence, "#settings/instance-inference?tab=models");
    assert.deepEqual(parts.filter(part => part.href), [{ text: link, href: "#settings/instance-inference?tab=models" }]);
    assert.equal(parts.map(part => part.text).join(""), sentence);
    assert.equal(askAdministrator(sentence), asks);
    assert.deepEqual(failureParts(asks), [{ text: asks }]);
  }
  // A rate limit's own choice always serves the person, so its sentence never changes.
  const limited = refusals.sentences.model_provider_rate_limited;
  assert.equal(askAdministrator(limited), limited);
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
    "The model provider is rate limiting the selected model, so the model was not asked. Try again in a few minutes, or choose another model in Settings. (Error 20384375-17d9-4942-819e-a9d0dd8b9db8)");
  assert.doesNotMatch(agentFailureReason(failure), /people who run|could not start/);
  // With the turn's events, the sentence names the model the turn asked, as a reply shows it.
  const step = (turnId, modelId) => ({ type: "step.started", data: { turnId, stepIndex: 0, modelId } });
  const inTurn = { ...failure, data: { ...failure.data, turnId: "turn_1" } };
  assert.equal(agentResponseError([{ type: "turn.started", data: { turnId: "turn_1" } }, step("turn_1", "openrouter/particle-ai/particle-1"), inTurn]),
    "The model provider is rate limiting particle-ai/particle-1, so the model was not asked. Try again in a few minutes, or choose another model in Settings. (Error 20384375-17d9-4942-819e-a9d0dd8b9db8)");
  for (const events of [[step("turn_0", "openrouter/other/model"), inTurn], [step("turn_1", "openrouter/<b>x</b>"), inTurn], [step("turn_1", "dynamic"), inTurn]])
    assert.match(agentResponseError(events), /rate limiting the selected model,/);
});

// Rolling deploy: a Studio before agent-harness level 7 does not know the agent's reason, and
// reads the harness's own refusal code: a refused call and to send again, never an empty line.
test("a reason this Studio does not know yet reads as the harness refusal", () => {
  const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message: UPSTREAM,
    details: { personFacingReason: "a_reason_this_studio_does_not_know", retryable: false },
    failure: { success: false, code: "model_access_refused", reason: "The model call was refused.", effect: "none", retryable: false, next: "Send a message to continue." } } };
  assert.equal(agentFailureReason(failure), line(turnFailures.failures.model_access_refused));
  assert.doesNotMatch(agentFailureReason(failure), /people who run/);
});

test("a rate limit names the model by the display name Settings shows, without the provider's part", () => {
  const events = [
    { type: "step.started", data: { turnId: "turn_1", stepIndex: 0, modelId: "bedrock/us.anthropic.claude-sonnet-4-6" } },
    { type: "turn.failed", data: { turnId: "turn_1", code: "MODEL_CALL_FAILED", details: { personFacingReason: "model_provider_rate_limited" } } },
  ];
  const failure = latestTurnFailure(events);
  assert.equal(failure.model, "bedrock/us.anthropic.claude-sonnet-4-6");
  assert.match(failure.reason, /rate limiting us\.anthropic\.claude-sonnet-4-6,/);
  assert.equal(namedModel(failure.reason, failure.model, "Anthropic: Claude Sonnet 4.6"),
    "The model provider is rate limiting Claude Sonnet 4.6, so the model was not asked. Try again in a few minutes, or choose another model in Settings.");
  for (const odd of [null, "", "Anthropic: ", "<b>x</b>", "x".repeat(81)])
    assert.equal(namedModel(failure.reason, failure.model, odd), failure.reason, String(odd));
  // An administrator's link opens the instance's model choice.
  assert.deepEqual(failureParts(failure.reason, "#settings/instance-inference?tab=models")[1],
    { text: "choose another model in Settings", href: "#settings/instance-inference?tab=models" });
});

// Studio reads the server's answer and decides (`failed_event::key_refused`).
test("a refused key is told from other refusals, by Studio's decision", () => {
  const [settings, rejected] = ["model_configuration_invalid", "model_call_rejected"];
  const read = (code, details, upstreamStatus, modelId = "openai/stand-in-1") => latestTurnFailure([
    { type: "step.started", data: { turnId: "t", stepIndex: 0, modelId } },
    { type: "turn.failed", meta: { id: "e1", at: "2026-12-30T10:00:00.000Z" }, data: { turnId: "t", code: "MODEL_CALL_FAILED", message: UPSTREAM, details,
      failure: { success: false, code, effect: "none", retryable: false, upstreamStatus } } },
  ]);
  for (const [code, details, upstreamStatus] of [
    [settings, { statusCode: 401, upstreamType: "authentication_error", keyRefused: true }],
    [rejected, { keyRefused: true }, 401],
    [rejected, { statusCode: 403, keyRefused: true }, 403],
  ]) {
    const failure = read(code, details, upstreamStatus);
    assert.deepEqual(failure.refusedKey, { provider: "openai", at: "2026-12-30T10:00:00.000Z" }, JSON.stringify([code, details]));
    assert.equal(failureParts(failure.reason)[0].text, turnFailures.failures[code].reason, "the sentence is the code's until Studio names the connection");
  }
  for (const [code, details, modelId] of [
    [rejected, { statusCode: 403, upstreamType: "permission_error" }],
    [rejected, { statusCode: 403, keyRefused: "true" }],
    [settings, { statusCode: 400 }],
    [settings, {}],
    ["model_access_refused", { statusCode: 401, keyRefused: true }],
    [settings, { statusCode: 401, keyRefused: true }, "dynamic"],
  ]) assert.equal(read(code, details, undefined, modelId).refusedKey, undefined, JSON.stringify([code, details]));
});

test("a refused key reads with Studio's words for its connection, links the page and keeps the error id", () => {
  const words = turnFailures.refusedKey;
  const reason = words.named.replace("{name}", "Lab server");
  for (const code of ["model_configuration_invalid", "model_call_rejected"]) {
    const own = `${line(turnFailures.failures[code])} (Error e1)`;
    for (const [next, page, href] of [
      [words.replace, "Settings → Instance → Inference → Connections", "#settings/instance-inference?tab=connections"],
      [words.ask, "Settings → Instance → Inference → Connections", "#settings/instance-inference?tab=connections"],
      [words.own, "Settings → Personal → Inference → Connections", "#settings/personal-inference?tab=connections"],
    ]) {
      const shown = namedConnection(own, { reason, next });
      assert.equal(shown, `${reason} ${next} (Error e1)`);
      assert.deepEqual(failureParts(shown).filter(part => part.href), [{ text: page, href }]);
    }
    // The installation's own key, or no answer: the sentence stays.
    for (const none of [null, undefined, {}, { reason }]) assert.equal(namedConnection(own, none), own);
  }
  assert.equal(namedConnection(MODEL_FAILED, { reason, next: words.ask }), MODEL_FAILED);
});

test("a team share that is full says the team is making too many calls, with no Settings step", () => {
  const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message: UPSTREAM,
    details: { personFacingReason: "team_model_calls_full", retryable: false } } };
  assert.equal(agentFailureReason(failure),
    "I can't run this right now: too many questions are running at once in your team. Try again in a few minutes.");
  assert.equal(turnFailure(failure).retryable, true);
  assert.deepEqual(failureParts(agentFailureReason(failure)), [{ text: agentFailureReason(failure) }]);
});

test("a rate limit's Settings step is a link to the model choice; other sentences have none", () => {
  const sentence = `${refusals.sentences.model_provider_rate_limited} (Error e1)`;
  const parts = failureParts(sentence);
  assert.deepEqual(parts.map(part => part.href), [undefined, "#settings/personal-inference?tab=models", undefined]);
  assert.equal(parts.map(part => part.text).join(""), sentence);
  assert.equal(parts[1].text, "choose another model in Settings");
  for (const other of Object.entries(refusals.sentences).filter(([code]) => !["model_provider_rate_limited", "thread_has_no_model"].includes(code)))
    assert.equal(failureParts(other[1]).length, 1, other[0]);
});

test("a thread without a model links both Settings pages and sends a member to an admin", () => {
  const failure = { type: "turn.failed", data: { code: "MODEL_CALL_FAILED", message: refusals.sentences.thread_has_no_model } };
  const sentence = agentFailureReason(failure);
  assert.equal(sentence, refusals.sentences.thread_has_no_model);
  assert.deepEqual(failureParts(sentence), [
    { text: "This thread has no AI model to use. Check your keys in " },
    { text: "Settings → Personal → Inference → Connections", href: "#settings/personal-inference?tab=connections" },
    { text: ", or ask an admin to change the Default model in " },
    { text: "Settings → Instance → Inference → Models", href: "#settings/instance-inference?tab=models" },
    { text: "." },
  ]);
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

test("a failed thread takes no message, so its line names the retry", () => {
  const { replace, ask, own, memberNext } = turnFailures.refusedKey;
  const steps = [...Object.values(turnFailures.failures), turnFailures.unknown].map(({ next }) => next);
  for (const next of [...steps, replace, ask, own, memberNext]) {
    const said = onFailedThread(`It failed. ${next} (Error e1)`);
    const step = /\bsend\b|new conversation/i;
    assert.doesNotMatch(said, step, next);
    assert.equal(/ask Chief to/i.test(said), step.test(next), next);
    assert.ok(said.startsWith("It failed. ") && said.endsWith(" (Error e1)"), said);
  }
  assert.equal(onFailedThread(`${MODEL_FAILED} (Error e1)`),
    "A model call failed. The work before it stands. Ask Chief to retry this thread. (Error e1)");
  assert.equal(onFailedThread(line(turnFailures.failures.model_request_refused)),
    "The model refused this request. Ask Chief to start a new thread with a changed request.");
  assert.equal(onFailedThread(line(turnFailures.failures.conversation_too_long)),
    "This thread does not fit in the model's context. Ask Chief to start a new thread with a smaller request, or choose a model with a larger context in Settings.");
  assert.equal(onFailedThread("The agent stopped before it finished. Send your message again."),
    "The agent stopped before it finished. Ask Chief to retry this thread.");
});
