// The member’s notification destinations (Settings > Agents).
import { PRODUCT_NAME } from './product-name.mjs';
import { dateAndSeconds } from './reader-dates.mjs';

/** One destination in plain words. */
function place(destination) {
  if (destination.kind === 'webhook') {
    if (destination.label) return `${destination.label} (${destination.host})`;
    return `a webhook at ${destination.host}`;
  }
  if (destination.kind === 'slack') {
    if (destination.pending === 'link') return 'Slack direct messages, once you link your Slack account';
    return 'Slack direct messages';
  }
  return 'your connected agent';
}

/** Deduplicates destinations by connectionId for webhooks/agents (never collapsing distinct
 * webhooks that share a host) and by kind for Slack. Legacy entries without connectionId fall
 * back to their label/host text. */
export function dedupeDestinations(destinations) {
  const seen = new Set();
  const out = [];
  for (const destination of destinations ?? []) {
    const key = destination.kind === 'slack'
      ? 'slack'
      : destination.connectionId
        ? `${destination.kind}:${destination.connectionId}`
        : `${destination.kind}:${place(destination)}`;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(destination);
  }
  return out;
}

/** Where notifications go. A destination whose profile is none is skipped. */
export function updatesWhere(state) {
  const destinations = dedupeDestinations(state?.destinations);
  if (!destinations.length) return state?.declined ? 'Notifications are off' : 'Notifications aren’t set up';
  const live = destinations.filter(destination => destination.profile !== 'none');
  if (!live.length) return 'Notifications are off';
  const names = live.map(place);
  return `Notifications go to ${names.join(', ')}`;
}

/** A complete notification status, without joining sentence fragments. */
export function updatesSummary(state) {
  return updatesWhere(state);
}

/** When the last update arrived, or that none has yet. A webhook's own row says what is wrong with it, so nothing is
 * added here when only webhooks fail. */
export function updatesLast(state, formatTime = dateAndSeconds) {
  const destinations = (state?.destinations ?? []).filter(destination => destination.profile !== 'none');
  if (!destinations.length) return '';
  const enabled = { ...state, destinations };
  if (!testable(enabled) && destinations.some(destination => destination.kind === 'slack' && destination.pending === 'link')) return `In Slack, send /hamster updates to the ${PRODUCT_NAME} app to link your account.`;
  if (!testable(enabled) && destinations.some(destination => destination.kind === 'slack' && destination.pending === 'starting')) return 'Slack direct messages are starting. Refresh to check their status.';
  const failing = destinations.filter(destination => destination.failing);
  if (failing.length && failing.every(destination => destination.kind === 'webhook')) return '';
  if (failing.length) return testable(enabled)
    ? 'The last delivery failed. Send a test to check.'
    : 'Notifications could not reach your connected agent. Check its connection.';
  const last = destinations.every(destination => destination.lastDeliveryAt !== undefined)
    ? destinations.map(destination => destination.lastDeliveryAt).filter(Boolean).sort().at(-1)
    : state.lastDeliveredAt;
  return last ? `Last delivered ${formatTime(last)}.` : 'Nothing delivered yet.';
}

/** The outcome of Send test, one sentence per destination. */
export function testOutcome(result) {
  const tests = result?.tests ?? [];
  if (!tests.length) return { ok: false, text: 'Nothing to test: no webhook or Slack direct messages are set up.' };
  const lines = tests.map(test => {
    const where = test.kind === 'slack' ? 'Slack' : `the webhook at ${test.host}`;
    return test.delivered ? `Sent a test to ${where}. Check that it arrived.` : `${where[0].toUpperCase()}${where.slice(1)} did not take the test.`;
  });
  return { ok: tests.some(test => test.delivered), text: lines.join(' ') };
}

/** Manual tests deliberately bypass notification profiles; a Slack choice awaiting its link cannot take one. */
export function testable(state) {
  return (state?.destinations ?? []).some(destination => (destination.kind === 'webhook' || destination.kind === 'slack') && !destination.pending);
}
