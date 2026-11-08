import test from 'node:test';
import assert from 'node:assert/strict';
import { singleFlight } from './single-flight.mjs';

test('a poll while the previous request is pending is skipped, and the next one after it runs', async () => {
  const finishes = [];
  const poll = singleFlight(() => new Promise(resolve => finishes.push(resolve)));
  const first = poll();
  await poll();
  await poll();
  assert.equal(finishes.length, 1, 'only one request is in flight');
  finishes[0]();
  await first;
  const next = poll();
  assert.equal(finishes.length, 2);
  finishes[1]();
  await next;
});

test('a failed request does not stop later polls', async () => {
  let calls = 0;
  const poll = singleFlight(async () => { calls++; throw new Error('Studio is unavailable'); });
  await assert.rejects(poll());
  await assert.rejects(poll());
  assert.equal(calls, 2);
});
