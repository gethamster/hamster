import test from 'node:test';
import assert from 'node:assert/strict';
import { answeredThrough, lastIssued, trackThreadRequest } from './thread-requests.mjs';

const held = () => {
  let settle;
  const promise = new Promise((resolve, reject) => { settle = { resolve, reject }; });
  return { promise, ...settle };
};

test('a thread is answered through a ticket once every request issued up to it has settled', async () => {
  const pin = held();
  const pinned = trackThreadRequest('a', pin.promise);
  const accepted = lastIssued();
  const poll = held();
  const polled = trackThreadRequest('a', poll.promise);
  const other = held();
  const elsewhere = trackThreadRequest('b', other.promise).catch(() => {});
  assert.equal(answeredThrough('a', accepted), false, 'the pin issued before is on its way');
  poll.resolve('copy');
  await polled;
  assert.equal(answeredThrough('a', accepted), false, 'a later request does not answer for an earlier one');
  other.reject(new Error('aborted'));
  await elsewhere;
  pin.resolve('stale');
  assert.equal(await pinned, 'stale');
  assert.equal(answeredThrough('a', accepted), true, 'the ticket is released before the answer is handled');
  assert.equal(answeredThrough('b', lastIssued()), true, 'a failed request settles too');
});
