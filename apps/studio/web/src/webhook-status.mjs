// What a member sees about whether their webhook receiver is accepting events.
import { dateAndSeconds } from './reader-dates.mjs';

/** The latest delivery's outcome, or null before any delivery was recorded. */
export function deliveryStatus(webhook, formatTime = dateAndSeconds) {
  if (!webhook?.lastDeliveryAt) return null;
  const at = formatTime(webhook.lastDeliveryAt);
  return webhook.lastDeliveryError
    ? { ok: false, text: `Last delivery failed ${at}: ${webhook.lastDeliveryError}` }
    : { ok: true, text: `Last delivered ${at}.` };
}
