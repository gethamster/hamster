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
