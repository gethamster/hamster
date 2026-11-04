import test from 'node:test';
import assert from 'node:assert/strict';
import { deliveryStatus, testAccepted } from './webhook-status.mjs';

const time = () => '8:24 PM';

test('no delivery recorded yet shows nothing', () => {
  assert.equal(deliveryStatus({ host: 'api2.cursor.sh' }, time), null);
  assert.equal(deliveryStatus(null, time), null);
});

test('an accepted delivery says when', () => {
  assert.deepEqual(deliveryStatus({ lastDeliveryAt: '2026-11-04T09:24:00Z', lastDeliveryError: null }, time), { ok: true, text: 'Last delivered 8:24 PM.' });
});

test('a failed delivery says when and why', () => {
  assert.deepEqual(
    deliveryStatus({ lastDeliveryAt: '2026-11-04T09:24:00Z', lastDeliveryError: 'Not delivered after retries: callback answered 401.' }, time),
    { ok: false, text: 'Last delivery failed 8:24 PM: Not delivered after retries: callback answered 401.' },
  );
});

test('a saved webhook confirms the receiver accepted the test event', () => {
  assert.equal(testAccepted({ host: 'api2.cursor.sh' }), 'Test event accepted by api2.cursor.sh. Studio will send events here.');
});
