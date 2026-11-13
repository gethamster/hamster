// The attribute is required: this module also runs under `node:test`, where Node imports JSON
// only with `type: "json"`; the bundler accepts it as well.
import refusals from "./model-refusals.json" with { type: "json" };

/** Studio's sentence for each model refusal a person can act on, by its code. Studio's tests
 * check that it matches Studio's own refusals and the agent's allow-list. */
export const MODEL_REFUSALS = Object.freeze({ ...refusals.sentences });

/** Every sentence of Studio's own, today's and an earlier Studio's. An agent from before
 * agent-harness level 2 sends Studio's sentence as a failed turn's `message` without a code,
 * so a `message` that is exactly one of these is shown; no other `message` ever is. */
const STUDIO_SENTENCES = new Set([...Object.values(MODEL_REFUSALS), ...refusals.earlierSentences]);

const MODEL_FAILURES = ["MODEL_CALL_FAILED", "MODEL_SELECTION_FAILED"];

/** The sentence for a failed model call: its coded reason's, or (from an earlier agent) its
 * `message` when that is exactly one of Studio's sentences; otherwise `undefined`. The agent
 * writes the event, so any other text it carries, a provider's included, is never read. */
export function agentFailureReason(event) {
  const data = event?.data;
  if (!MODEL_FAILURES.includes(data?.code)) return undefined;
  const reason = data?.details?.personFacingReason;
  if (typeof reason === "string" && Object.hasOwn(MODEL_REFUSALS, reason)) return MODEL_REFUSALS[reason];
  return STUDIO_SENTENCES.has(data?.message) ? data.message : undefined;
}

/** Surface only this viewer's rejected delivery, using a safe owner reason. */
export function agentDeliveryError(events, actorId) {
  if (!actorId) return "";
  for (const event of [...events].reverse()) {
    if (event.type === "message.received" &&
        Array.isArray(event.meta?.deliveryIds) &&
        event.meta.deliveryIds.some(id => typeof id === "string" && id.startsWith(`${actorId}:`))) return "";
    if (event.type !== "delivery.rejected") continue;
    const data = event.data || {};
    if (data.reason === "actor_scope_conflict" &&
        Array.isArray(data.deliveryIds) &&
        data.deliveryIds.some(id => typeof id === "string" && id.startsWith(`${actorId}:`))) {
      return "Your message was not admitted while another actor’s turn was active. Wait for it to finish, then send again.";
    }
  }
  return "";
}

/** Chief's authorized transcript reports terminal failures without exposing upstream details. */
export function agentResponseError(events) {
  for (let index = events.length - 1; index >= 0; index--) {
    const event = events[index];
    if (["turn.started", "turn.completed", "turn.cancelled", "session.completed"].includes(event.type)) return "";
    if (["turn.failed", "session.failed"].includes(event.type)) {
      const isModelFailure = MODEL_FAILURES.includes(event.data?.code);
      return agentFailureReason(event) ?? (isModelFailure
        ? "Chief couldn’t get a response from the selected model. Try again."
        : "Chief couldn’t complete this reply. Try again.");
    }
  }
  return "";
}
