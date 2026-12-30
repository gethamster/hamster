import test from 'node:test';
import assert from 'node:assert/strict';
import { PRODUCT_NAME } from './product-name.mjs';
import { testable, testOutcome, updatesLast, updatesSummary, updatesWhere } from './updates-status.mjs';

const time = () => '8:24 PM';

test('no destination says what to do, or that the member declined', () => {
  assert.equal(updatesSummary({ destinations: [], declined: false }), 'Notifications aren’t set up');
  assert.equal(updatesSummary({ destinations: [], declined: true }), 'Notifications are off');
  assert.equal(updatesLast({ destinations: [] }, time), '');
  assert.equal(updatesSummary(null), 'Notifications aren’t set up');
});

test('destinations are named once each, a webhook by its host only', () => {
  const state = { destinations: [{ kind: 'webhook', host: 'api.anthropic.com' }, { kind: 'slack' }, { kind: 'webhook', host: 'api.anthropic.com' }], lastDeliveredAt: '2026-11-26T09:24:00Z' };
  assert.equal(updatesSummary(state), 'Notifications go to a webhook at api.anthropic.com, Slack direct messages');
  assert.equal(updatesLast(state, time), 'Last delivered 8:24 PM.');
  assert.equal(updatesSummary({ destinations: [{ kind: 'slack', pending: 'link' }] }), 'Notifications go to Slack direct messages, once you link your Slack account');
});

test('a client subscription is named as the connected agent, not a paid subscription', () => {
  const state = { destinations: [{ kind: 'agent' }] };
  assert.equal(updatesSummary(state), 'Notifications go to your connected agent');
  assert.equal(testable(state), false, 'The client feed has no Send test endpoint');
  assert.equal(updatesLast(state, time), 'Nothing delivered yet.');
  assert.equal(updatesLast({ ...state, destinations: [{ kind: 'agent', failing: true }] }, time), 'Notifications could not reach your connected agent. Check its connection.');
});

test('a failing destination asks for a test, unless only webhooks fail: their rows say why', () => {
  const webhook = { kind: 'webhook', host: 'h', failing: true, lastDeliveryAt: '2026-11-26T09:24:00Z' };
  const slack = { kind: 'slack', lastDeliveryAt: '2026-11-26T09:24:00Z' };
  const agent = { kind: 'agent', lastDeliveryAt: null };
  assert.equal(updatesLast({ destinations: [webhook] }, time), '');
  assert.equal(updatesLast({ destinations: [webhook, slack, agent] }, time), '');
  for (const destinations of [[{ ...slack, failing: true }], [webhook, { ...slack, failing: true }], [webhook, { ...agent, failing: true }]])
    assert.equal(updatesLast({ destinations }, time), 'The last delivery failed. Send a test to check.');
  assert.equal(updatesLast({ destinations: [{ kind: 'slack' }], lastDeliveredAt: null }, time), 'Nothing delivered yet.');
});

test('send test reports each destination', () => {
  assert.deepEqual(testOutcome({ tests: [{ kind: 'webhook', host: 'h', delivered: true }, { kind: 'slack', delivered: false }] }),
    { ok: true, text: 'Sent a test to the webhook at h. Check that it arrived. Slack did not take the test.' });
  assert.deepEqual(testOutcome({ tests: [] }), { ok: false, text: 'Nothing to test: no webhook or Slack direct messages are set up.' });
});

test('a Slack choice waiting for its link says how to link and takes no test', () => {
  const state = { destinations: [{ kind: 'slack', pending: 'link' }], lastDeliveredAt: null };
  assert.equal(testable(state), false);
  assert.equal(updatesLast(state, time), `In Slack, send /hamster updates to the ${PRODUCT_NAME} app to link your account.`);
  assert.equal(testable({ destinations: [{ kind: 'webhook', host: 'h' }, { kind: 'slack', pending: 'link' }] }), true);
});

test('every destination profile none says notifications are off', () => {
  assert.equal(updatesWhere({ destinations: [{ kind: 'slack', profile: 'none' }, { kind: 'webhook', host: 'h', profile: 'none' }, { kind: 'agent', profile: 'none' }] }), 'Notifications are off');
  assert.equal(updatesWhere({ destinations: [{ kind: 'slack', profile: 'none' }, { kind: 'webhook', host: 'h', profile: 'balanced' }] }), 'Notifications go to a webhook at h');
  assert.equal(updatesSummary({ destinations: [], declined: false }), 'Notifications aren’t set up');
});

test('a linked Slack destination that is starting does not ask to link again', () => {
  const state = { destinations: [{ kind: 'slack', pending: 'starting' }] };
  assert.equal(testable(state), false);
  assert.equal(updatesLast(state, time), 'Slack direct messages are starting. Refresh to check their status.');
});


test('disabled destinations add no stale failure or pending guidance', () => {
  const off = { destinations: [
    { kind: 'slack', profile: 'none', failing: true, pending: 'link' },
    { kind: 'webhook', profile: 'none', failing: true },
    { kind: 'agent', profile: 'none', failing: true },
  ], lastDeliveredAt: '2026-11-26T09:24:00Z' };
  assert.equal(updatesSummary(off), 'Notifications are off');
  assert.equal(updatesLast(off, time), '');
  assert.equal(testable(off), true, 'Explicit manual webhook tests bypass None on the server');
  const mixed = { ...off, destinations: [...off.destinations, { kind: 'agent', profile: 'balanced', lastDeliveryAt: null }] };
  assert.equal(updatesLast(mixed, time), 'Nothing delivered yet.');
  assert.equal(updatesLast({ destinations: [{ kind: 'slack', profile: 'none', pending: 'starting' }] }), '');
});

test('last delivery describes an enabled destination when per-destination times are present', () => {
  const state = { destinations: [
    { kind: 'webhook', profile: 'none', lastDeliveryAt: '2026-11-26T10:00:00Z' },
    { kind: 'slack', profile: 'balanced', lastDeliveryAt: '2026-11-26T09:24:00Z' },
  ], lastDeliveredAt: '2026-11-26T10:00:00Z' };
  assert.equal(updatesLast(state, at => at), 'Last delivered 2026-11-26T09:24:00Z.');
});

test('distinct webhooks sharing the same host are never collapsed when connectionId differs', () => {
  const state = {
    destinations: [
      { kind: 'webhook', connectionId: 'conn-1', label: 'Claude Code', host: 'api.anthropic.com', profile: 'all' },
      { kind: 'webhook', connectionId: 'conn-2', label: 'Orca', host: 'api.anthropic.com', profile: 'all' },
    ],
  };
  assert.equal(updatesSummary(state), 'Notifications go to Claude Code (api.anthropic.com), Orca (api.anthropic.com)');
});
