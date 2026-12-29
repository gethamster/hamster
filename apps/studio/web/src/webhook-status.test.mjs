import test from 'node:test';
import assert from 'node:assert/strict';
import { deliveryStatus } from './webhook-status.mjs';

const time = () => '8:24 PM';

const at = '2026-11-04T09:24:00Z';
const failed = 'Not delivered. The webhook answered with a client error status.';
const lost = "This webhook's secret could not be restored. Set the webhook up again.";

test('a webhook with no delivery and no error shows nothing', () => {
  assert.equal(deliveryStatus({ host: 'api2.cursor.sh' }, time), null);
  assert.equal(deliveryStatus({ lastDeliveryAt: null, lastDeliveryError: null }, time), null);
  assert.equal(deliveryStatus(null, time), null);
});

test('an accepted delivery says when', () => {
  assert.deepEqual(deliveryStatus({ lastDeliveryAt: at, lastDeliveryError: null }, time), { ok: true, text: 'Last delivered 8:24 PM.' });
});

test('an error shows as it is stored, with no claim about a delivery or its time', () => {
  for (const [name, webhook] of Object.entries({
    'a failed delivery': { lastDeliveryAt: at, lastDeliveryError: failed },
    'a lost secret before any delivery': { lastDeliveryAt: null, lastDeliveryError: lost },
    'a lost secret after a delivery that arrived': { lastDeliveryAt: at, lastDeliveryError: lost },
  })) assert.deepEqual(deliveryStatus(webhook, time), { ok: false, text: webhook.lastDeliveryError }, name);
});
