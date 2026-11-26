import test from 'node:test';
import assert from 'node:assert/strict';
import { PRODUCT_NAME } from './product-name.mjs';
import { testable, testOutcome, updatesLast, updatesWhere } from './updates-status.mjs';

const time = () => '8:24 PM';

test('no destination says what to do, or that the member declined', () => {
  assert.equal(updatesWhere({ destinations: [], declined: false }), 'Nowhere yet. Ask your agent to set up updates.');
  assert.equal(updatesWhere({ destinations: [], declined: true }), 'Nowhere. You said no to updates.');
  assert.equal(updatesLast({ destinations: [] }, time), '');
});

test('destinations are named once each, a webhook by its host only', () => {
  const state = { destinations: [{ kind: 'webhook', host: 'api.anthropic.com' }, { kind: 'slack' }, { kind: 'webhook', host: 'api.anthropic.com' }], lastDeliveredAt: '2026-11-26T09:24:00Z' };
  assert.equal(updatesWhere(state), 'a webhook at api.anthropic.com, Slack direct messages');
  assert.equal(updatesLast(state, time), 'Last delivered 8:24 PM.');
  assert.equal(updatesWhere({ destinations: [{ kind: 'slack', pending: 'link' }] }), 'Slack direct messages, once you link your Slack account');
});

test('a failing destination asks for a test', () => {
  assert.equal(updatesLast({ destinations: [{ kind: 'webhook', host: 'h', failing: true }] }, time), 'The last delivery failed. Send a test to check.');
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
