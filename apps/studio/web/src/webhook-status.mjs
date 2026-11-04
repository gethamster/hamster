// What a member sees about whether their webhook receiver is accepting events.

/** The latest delivery's outcome, or null before any delivery was recorded. */
export function deliveryStatus(webhook, formatTime = at => new Date(at).toLocaleString()) {
  if (!webhook?.lastDeliveryAt) return null;
  const at = formatTime(webhook.lastDeliveryAt);
  return webhook.lastDeliveryError
    ? { ok: false, text: `Last delivery failed ${at}: ${webhook.lastDeliveryError}` }
    : { ok: true, text: `Last delivered ${at}.` };
}

/** Shown right after Test and save succeeds. */
export function testAccepted(webhook) {
  return `Test event accepted by ${webhook.host}. Studio will send events here.`;
}
