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
      const isModelFailure = ["MODEL_CALL_FAILED", "MODEL_SELECTION_FAILED"].includes(event.data?.code);
      if (isModelFailure &&
          event.data?.details?.personFacingReason === "hosted_model_not_enrolled") {
        return "The hosted model is not enrolled for this instance. Ask your instance operator to enroll it.";
      }
      return isModelFailure
        ? "Chief couldn’t get a response from the selected model. Try again."
        : "Chief couldn’t complete this reply. Try again.";
    }
  }
  return "";
}
