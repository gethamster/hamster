// The member’s notification destinations (Settings > Agents).
import { PRODUCT_NAME } from './product-name.mjs';

/** One destination in plain words. */
function place(destination) {
  if (destination.kind === 'webhook') return `a webhook at ${destination.host}`;
  if (destination.kind === 'slack') {
    if (destination.pending === 'link') return 'Slack direct messages, once you link your Slack account';
    return 'Slack direct messages';
  }
  return 'your connected agent';
}

/** Where notifications go. A destination whose profile is none is skipped. */
export function updatesWhere(state) {
  const destinations = state?.destinations ?? [];
  if (!destinations.length) return state?.declined ? 'Notifications are off' : 'Notifications aren’t set up';
  const live = destinations.filter(destination => destination.profile !== 'none');
  if (!live.length) return 'Nowhere. Notifications are off.';
  const names = [...new Set(live.map(place))];
  return `Notifications go to ${names.join(', ')}`;
}

/** A complete notification status, without joining sentence fragments. */
export function updatesSummary(state) {
  return updatesWhere(state);
}

/** When the last update arrived, or that none has yet. */
export function updatesLast(state, formatTime = at => new Date(at).toLocaleString()) {
  if (!state?.destinations?.length) return '';
  if (!testable(state) && state.destinations.some(destination => destination.kind === 'slack' && destination.pending === 'link')) return `In Slack, send /hamster updates to the ${PRODUCT_NAME} app to link your account.`;
  if (!testable(state) && state.destinations.some(destination => destination.kind === 'slack' && destination.pending === 'starting')) return 'Slack direct messages are starting. Refresh to check their status.';
  if (state.destinations.some(destination => destination.failing)) return testable(state)
    ? 'The last delivery failed. Send a test to check.'
    : 'Notifications could not reach your connected agent. Check its connection.';
  return state.lastDeliveredAt ? `Last delivered ${formatTime(state.lastDeliveredAt)}.` : 'Nothing delivered yet.';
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

/** Whether any destination can take a test now: a Slack choice waiting for its link cannot. */
export function testable(state) {
  return (state?.destinations ?? []).some(destination => (destination.kind === 'webhook' || destination.kind === 'slack') && !destination.pending);
}
