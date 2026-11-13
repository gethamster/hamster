import test from 'node:test';
import assert from 'node:assert/strict';
import { commandBody, createMessageOutbox, messageValue, outcome, pendingMessages, reservationName } from './message-outbox.mjs';

const scope = reservationName('thread', 'thread');
const file = { id: 'f1', name: 'brief.pdf', mediaType: 'application/pdf', size: 12, status: 'ready' };
const reservation = (operationId = 'op-1', text = '  Add export \n', files = [file]) =>
  ({ operationId, value: messageValue({ text, files, expectedVersion: 4 }) });
const message = ({ operationId, value }) => ({ operationId, text: value.payload.text, attachments: value.attachments });
const copy = (operationId, authorId = 'u1') => ({ id: `m-${operationId}`, authorId, author: 'Ada', text: 'Add export', operationId });

test('the reserved body is trimmed once, so a resend sends exactly what was reserved', () => {
  const reserved = reservation();
  assert.deepEqual(commandBody(reserved), {
    operationId: 'op-1', expectedVersion: 4, action: 'message', payload: { text: 'Add export', attachmentIds: ['f1'] },
  });
  assert.deepEqual(commandBody(JSON.parse(JSON.stringify(reserved))), commandBody(reserved), 'a reload sends the same body');
  assert.deepEqual(reserved.value.attachments, [{ id: 'f1', name: 'brief.pdf', mediaType: 'application/pdf', size: 12 }]);
  assert.deepEqual(messageValue({ text: 'Hi', resourceId: 'talk' }).payload, { text: 'Hi', resourceId: 'talk' });
});

test('only the server answer decides the outcome', () => {
  assert.equal(outcome(), 'accepted');
  assert.equal(outcome({ status: 409, stored: true }), 'stored', 'a stored message is never refused, whatever its status');
  assert.equal(outcome({ status: 503, stored: true }), 'stored');
  for (const status of [400, 401, 403, 404, 409, 413]) assert.equal(outcome({ status }), 'refused', String(status));
  for (const status of [500, 502, 503, 504]) assert.equal(outcome({ status }), 'unconfirmed', String(status));
  assert.equal(outcome(new TypeError('Failed to fetch')), 'unconfirmed', 'no answer');
});

test('accepted: the bubble stays until a read holds its copy by operation ID and author', () => {
  const outbox = createMessageOutbox();
  const reserved = reservation();
  outbox.begin(scope, 'op-1');
  assert.deepEqual(pendingMessages(reserved, outbox.snapshot(scope), [], 'u1').map(item => item.state), ['sending']);
  assert.equal(outbox.finish(scope, message(reserved)), 'accepted');
  const shown = pendingMessages(null, outbox.snapshot(scope), [copy('op-0')], 'u1');
  assert.deepEqual(shown.map(item => [item.operationId, item.state]), [['op-1', 'accepted']]);
  assert.deepEqual(pendingMessages(null, outbox.snapshot(scope), [copy('op-1', 'u2')], 'u1').length, 1, 'another author’s message is not its copy');
  assert.deepEqual(pendingMessages(null, outbox.snapshot(scope), [copy('op-1')], 'u1'), [], 'the copy takes over');
  assert.equal(pendingMessages(null, outbox.snapshot(scope), [], 'u1').length, 1, 'an older read without the copy shows the bubble again');
});

test('a poll read that holds the copy drops the accepted message; one without it keeps it', () => {
  const outbox = createMessageOutbox();
  outbox.begin(scope, 'op-1');
  outbox.finish(scope, message(reservation()));
  outbox.observePoll(scope, [copy('op-0')], 'u1');
  assert.equal(outbox.snapshot(scope).accepted.length, 1);
  outbox.observePoll(scope, [copy('op-1')], 'u1');
  assert.deepEqual(outbox.snapshot(scope).accepted, []);
});

test('stored: a 409 with stored is handed to the stored copy, not returned to the field', () => {
  const outbox = createMessageOutbox();
  const reserved = reservation();
  outbox.begin(scope, 'op-1');
  assert.equal(outbox.finish(scope, message(reserved), { status: 409, stored: true }), 'stored');
  assert.equal(outbox.takeReturned(scope), null);
  assert.deepEqual(pendingMessages(null, outbox.snapshot(scope), [], 'u1').map(item => item.state), ['accepted']);
  assert.deepEqual(pendingMessages(null, outbox.snapshot(scope), [{ ...copy('op-1'), undelivered: { operationId: 'op-1' } }], 'u1'), []);
});

test('refused: the bubble goes and the text and files come back exactly, once', () => {
  const outbox = createMessageOutbox();
  const reserved = reservation();
  outbox.begin(scope, 'op-1');
  assert.equal(outbox.finish(scope, message(reserved), { status: 409 }), 'refused');
  assert.deepEqual(pendingMessages(null, outbox.snapshot(scope), [], 'u1'), [], 'the caller released the reservation');
  assert.deepEqual(outbox.takeReturned(scope), {
    operationId: 'op-1', text: 'Add export', attachments: [{ id: 'f1', name: 'brief.pdf', mediaType: 'application/pdf', size: 12 }],
  });
  assert.equal(outbox.takeReturned(scope), null);
  assert.equal(outbox.snapshot(scope), createMessageOutbox().snapshot(scope), 'nothing is left');
});

test('an expired session returns nothing to the field: the sign-in path keeps the text', () => {
  const outbox = createMessageOutbox();
  outbox.begin(scope, 'op-1');
  assert.equal(outbox.finish(scope, message(reservation()), { status: 401 }), 'refused');
  assert.equal(outbox.takeReturned(scope), null);
});

test('unconfirmed: the kept reservation shows as unconfirmed, and as sending while it is resent', () => {
  const outbox = createMessageOutbox();
  const reserved = reservation();
  outbox.begin(scope, 'op-1');
  assert.equal(outbox.finish(scope, message(reserved), { status: 504 }), 'unconfirmed');
  assert.equal(outbox.takeReturned(scope), null);
  assert.deepEqual(pendingMessages(reserved, outbox.snapshot(scope), [], 'u1').map(item => item.state), ['unconfirmed']);
  assert.deepEqual(pendingMessages(reserved, createMessageOutbox().snapshot(scope), [], 'u1').map(item => item.state), ['unconfirmed'], 'after a reload');
  outbox.begin(scope, 'op-1');
  assert.deepEqual(pendingMessages(reserved, outbox.snapshot(scope), [], 'u1').map(item => item.state), ['sending']);
  assert.deepEqual(pendingMessages(reserved, outbox.snapshot(scope), [copy('op-1')], 'u1'), [], 'a read with its copy hides it');
});

test('subscribers of a scope hear its changes and snapshots stay stable between them', () => {
  const outbox = createMessageOutbox();
  let heard = 0;
  const unsubscribe = outbox.subscribe(scope, () => { heard += 1; });
  const empty = outbox.snapshot(scope);
  assert.equal(outbox.snapshot(scope), empty);
  outbox.begin(scope, 'op-1');
  const held = outbox.snapshot(scope);
  outbox.observePoll(scope, [], 'u1');
  assert.equal(outbox.snapshot(scope), held, 'a read that changes nothing keeps the snapshot');
  assert.equal(heard, 1);
  outbox.finish(scope, message(reservation()));
  assert.equal(heard, 2);
  unsubscribe();
  outbox.observePoll(scope, [copy('op-1')], 'u1');
  assert.equal(heard, 2);
});
