// What a member sees about whether their webhook receiver is accepting events.
import { dateAndSeconds } from './reader-dates.mjs';

/** What is wrong with the webhook, else its last delivery, or null when neither is known. The stored error stands
 * alone: a restore can record one with no delivery, beside the time of an older one that arrived. */
export function deliveryStatus(webhook, formatTime = dateAndSeconds) {
  if (webhook?.lastDeliveryError) return { ok: false, text: webhook.lastDeliveryError };
  if (!webhook?.lastDeliveryAt) return null;
  return { ok: true, text: `Last delivered ${formatTime(webhook.lastDeliveryAt)}.` };
}
