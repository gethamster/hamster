import test from 'node:test';
import assert from 'node:assert/strict';
import { NetworkError } from './api-errors.mjs';
import { commandBody, createMessageOutbox, messageValue, outcome, pendingBubbles, reservationName, reservedMessage } from './message-outbox.mjs';

const scope = reservationName('thread', 'thread');
const file = { id: 'f1', name: 'brief.pdf', mediaType: 'application/pdf', size: 12 };
const value = (text = '  Add export \n', files = [file]) => messageValue({ text, files, expectedVersion: 4 });
const copy = (operationId, authorId = 'u1') => ({ id: `m-${operationId}`, authorId, author: 'Ada', text: 'Add export', operationId });
/** An outbox over an in-memory reservation store, as `reserveOperation` keeps it in a tab. */
function outboxOver(store = new Map()) {
  let next = 0;
  const outbox = createMessageOutbox({
    get: name => store.get(name) ?? null,
    reserve: (name, reserved) => { const reservation = { operationId: `op-${++next}`, value: reserved }; store.set(name, reservation); return reservation; },
    clear: name => store.delete(name),
  });
  return { outbox, store };
}
const states = (outbox, messages = []) => pendingBubbles(outbox.snapshot(scope), messages, 'u1').map(bubble => bubble.state);

test('the reserved body is trimmed once, so a resend sends exactly what was reserved', () => {
  const reserved = { operationId: 'op-1', value: value() };
  assert.deepEqual(commandBody(reserved), {
    operationId: 'op-1', expectedVersion: 4, action: 'message', payload: { text: 'Add export', attachmentIds: ['f1'] },
  });
  assert.deepEqual(commandBody(JSON.parse(JSON.stringify(reserved))), commandBody(reserved), 'a reload sends the same body');
  assert.deepEqual(messageValue({ text: 'Hi', resourceId: 'talk' }).payload, { text: 'Hi', resourceId: 'talk' });
});

test('only the server answer decides the outcome', () => {
  assert.equal(outcome(), 'accepted');
  assert.equal(outcome({ status: 409, stored: true }), 'accepted', 'a stored message is never refused, whatever its status');
  assert.equal(outcome({ status: 503, stored: true }), 'accepted');
  for (const status of [400, 401, 403, 404, 409, 413]) assert.equal(outcome({ status }), 'refused', String(status));
  for (const status of [500, 502, 503, 504]) assert.equal(outcome({ status }), 'unconfirmed', String(status));
  assert.equal(outcome(new NetworkError()), 'unconfirmed', 'no answer');
});

test('one message per conversation: a second reserve waits until the first is released', () => {
  const { outbox, store } = outboxOver();
  const first = outbox.reserve(scope, value());
  assert.equal(outbox.reserve(scope, value('Second')), null);
  outbox.begin(scope);
  outbox.finish(scope);
  assert.equal(store.size, 0, 'an accepted message releases its reservation');
  assert.notEqual(outbox.reserve(scope, value('Second')).operationId, first.operationId);
});

test('accepted: the bubble stays until a read holds its copy by operation ID and author', () => {
  const { outbox } = outboxOver();
  outbox.reserve(scope, value());
  outbox.begin(scope);
  assert.deepEqual(states(outbox), ['sending']);
  outbox.finish(scope);
  assert.deepEqual(states(outbox, [copy('op-0')]), ['accepted']);
  assert.deepEqual(states(outbox, [copy('op-1', 'u2')]), ['accepted'], 'another author’s message is not its copy');
  assert.deepEqual(states(outbox, [copy('op-1')]), [], 'the copy takes over');
  assert.deepEqual(states(outbox), ['accepted'], 'an older read without the copy shows the bubble again');
});

test('only a poll read stops keeping an accepted message, and only when it holds its copy', () => {
  const { outbox } = outboxOver();
  outbox.reserve(scope, value());
  outbox.begin(scope);
  outbox.finish(scope);
  outbox.settleFromRead(scope, [copy('op-1')], 'u1');
  assert.equal(outbox.snapshot(scope).accepted.length, 1, 'a command response keeps it');
  outbox.forgetShown(scope, [copy('op-0')], 'u1');
  assert.equal(outbox.snapshot(scope).accepted.length, 1);
  outbox.forgetShown(scope, [copy('op-1')], 'u1');
  assert.deepEqual(outbox.snapshot(scope).accepted, []);
});

test('stored: a 409 with stored is handed to the stored copy, not returned to the field', () => {
  const { outbox, store } = outboxOver();
  outbox.reserve(scope, value());
  outbox.begin(scope);
  outbox.finish(scope, { status: 409, stored: true });
  assert.equal(store.size, 0);
  assert.equal(outbox.takeReturned(scope), null);
  assert.deepEqual(states(outbox), ['accepted']);
  assert.deepEqual(states(outbox, [{ ...copy('op-1'), undelivered: { operationId: 'op-1' } }]), []);
});

test('refused: the reservation is released and the text and files come back exactly, once', () => {
  const { outbox, store } = outboxOver();
  const reserved = outbox.reserve(scope, value());
  outbox.begin(scope);
  outbox.finish(scope, { status: 409 });
  assert.equal(store.size, 0);
  assert.deepEqual(states(outbox), [], 'the bubble goes');
  assert.deepEqual(outbox.takeReturned(scope), reservedMessage(reserved));
  assert.equal(outbox.takeReturned(scope), null);
  assert.equal(outbox.snapshot(scope), createMessageOutbox({ get: () => null }).snapshot(scope), 'nothing is left');
});

test('an expired session returns nothing to the field: the sign-in path keeps the text', () => {
  const { outbox } = outboxOver();
  outbox.reserve(scope, value());
  outbox.begin(scope);
  outbox.finish(scope, { status: 401 });
  assert.equal(outbox.takeReturned(scope), null);
});

test('unconfirmed: the reservation stays, shows after a reload, and settles when any read holds its copy', () => {
  const { outbox, store } = outboxOver();
  outbox.reserve(scope, value());
  outbox.begin(scope);
  outbox.finish(scope, { status: 504 });
  assert.equal(store.size, 1, 'the reservation is kept for Retry');
  assert.deepEqual(states(outbox), ['unconfirmed']);
  const reloaded = outboxOver(store).outbox;
  assert.deepEqual(states(reloaded), ['unconfirmed'], 'a reload in the same tab shows it again');
  reloaded.begin(scope);
  assert.deepEqual(states(reloaded), ['sending'], 'Retry sends it again');
  reloaded.finish(scope, {});
  reloaded.settleFromRead(scope, [copy('op-1')], 'u1');
  assert.equal(store.size, 0, 'a read with the copy releases the reservation');
  assert.equal(reloaded.snapshot(scope).reserved, null);
  assert.deepEqual(states(reloaded), ['accepted'], 'it is kept as accepted until a poll read holds it');
});

test('every change to a scope notifies its subscribers, a release included; snapshots stay stable between them', () => {
  const { outbox } = outboxOver();
  let heard = 0;
  const unsubscribe = outbox.subscribe(scope, () => { heard += 1; });
  const empty = outbox.snapshot(scope);
  assert.equal(outbox.snapshot(scope), empty);
  outbox.reserve(scope, value());
  outbox.begin(scope);
  outbox.finish(scope, { status: 500 });
  assert.equal(heard, 3);
  const held = outbox.snapshot(scope);
  outbox.forgetShown(scope, [], 'u1');
  outbox.settleFromRead(scope, [], 'u1');
  assert.equal(outbox.snapshot(scope), held, 'a read that changes nothing keeps the snapshot');
  assert.equal(heard, 3);
  outbox.settleFromRead(scope, [copy('op-1')], 'u1');
  assert.equal(heard, 4, 'settling from a read notifies');
  unsubscribe();
  outbox.forgetShown(scope, [copy('op-1')], 'u1');
  assert.equal(heard, 4);
});
