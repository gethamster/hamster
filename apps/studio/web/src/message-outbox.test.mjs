import test from 'node:test';
import assert from 'node:assert/strict';
import { NetworkError } from './api-errors.mjs';
import { commandBody, createMessageOutbox, messageValue, outcome, pendingBubbles, reservationName, reservedMessage } from './message-outbox.mjs';

const scope = reservationName('thread', 'thread');
const file = { id: 'f1', name: 'brief.pdf', mediaType: 'application/pdf', size: 12 };
const value = (text = '  Add export \n', files = [file]) => messageValue({ text, files, expectedVersion: 4 });
const copy = (operationId, authorId = 'u1') => ({ id: `m-${operationId}`, authorId, author: 'Ada', text: 'Add export', operationId });
/** An outbox over an in-memory reservation store, as `reserveOperation` keeps it in a tab, with
 * `issued` standing for the tickets of the thread's requests issued so far. */
function outboxOver(store = new Map()) {
  let next = 0;
  const issued = { last: 0 };
  const outbox = createMessageOutbox({
    get: name => store.get(name) ?? null,
    reserve: (name, reserved) => { const reservation = { operationId: `op-${++next}`, value: reserved }; store.set(name, reservation); return reservation; },
    clear: name => store.delete(name),
  }, () => issued.last);
  return { outbox, store, issued };
}
const answered = () => true;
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

test('an accepted message is kept until a read holds its copy and every request issued before its acceptance is answered', () => {
  const { outbox, issued } = outboxOver();
  issued.last = 7; // a pin, issued before the message was stored, is still on its way
  outbox.reserve(scope, value());
  outbox.begin(scope);
  outbox.finish(scope, { status: 503, stored: true });
  const open = new Set([7]);
  const answeredThrough = ticket => ![...open].some(held => held <= ticket);
  outbox.forgetShown(scope, [copy('op-0')], 'u1', answeredThrough);
  assert.equal(outbox.snapshot(scope).accepted.length, 1, 'a read without the copy keeps it');
  outbox.forgetShown(scope, [copy('op-1')], 'u1', answeredThrough);
  assert.equal(outbox.snapshot(scope).accepted.length, 1, 'a read with the copy keeps it while the pin can still answer without it');
  assert.deepEqual(states(outbox), ['accepted'], 'so the pin’s answer, at the same version and without the copy, shows the bubble');
  open.delete(7);
  outbox.forgetShown(scope, [copy('op-1')], 'u1', answeredThrough);
  assert.deepEqual(outbox.snapshot(scope).accepted, [], 'once the pin answered, a read with the copy ends it');
});

test('a copy shown while the message is on its way settles it whatever answer follows, in either order', () => {
  for (const answer of [{}, { status: 504 }]) {
    const { outbox, store } = outboxOver();
    outbox.reserve(scope, value());
    outbox.begin(scope);
    outbox.settleFromRead(scope, [copy('op-1')], 'u1');
    assert.equal(store.size, 1, 'the reservation waits for its answer');
    outbox.finish(scope, answer);
    assert.equal(store.size, 0, 'an unconfirmed answer after the copy releases the reservation');
    assert.equal(outbox.snapshot(scope).reserved, null);
    assert.deepEqual(states(outbox), ['accepted']);
    assert.equal(outbox.snapshot(scope).shown, false, 'the next message starts unshown');
  }
  const { outbox, store } = outboxOver();
  outbox.reserve(scope, value());
  outbox.begin(scope);
  outbox.finish(scope, {});
  outbox.settleFromRead(scope, [copy('op-1')], 'u1');
  assert.equal(store.size, 0, 'the copy after an unconfirmed answer releases it too');
});

/** A failed answer as `api.ts` throws it: the server's sentence, its status and `stored`. */
const failure = (sentence, status, stored = false) => Object.assign(new Error(sentence), { status, stored });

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

test('stored but not delivered: the accepted message keeps the server’s sentence as its notice', () => {
  const { outbox } = outboxOver();
  outbox.reserve(scope, value());
  outbox.begin(scope);
  outbox.finish(scope, failure('Chief’s workspace is starting. This can take a few minutes.', 503, true));
  const [bubble] = pendingBubbles(outbox.snapshot(scope), [], 'u1');
  assert.equal(bubble.notice, 'Chief’s workspace is starting. This can take a few minutes.');
  assert.equal(bubble.state, 'accepted');
  const plain = outboxOver().outbox;
  plain.reserve(scope, value());
  plain.begin(scope);
  plain.finish(scope);
  assert.equal(pendingBubbles(plain.snapshot(scope), [], 'u1')[0].notice, undefined, 'an accepted answer has no notice');
});

test('refused: the reservation is released, the text and files come back exactly, once, and the reason stays until the next message', () => {
  const { outbox, store } = outboxOver();
  const reason = 'The message is longer than this thread accepts. Shorten it.';
  const reserved = outbox.reserve(scope, value());
  outbox.begin(scope);
  outbox.finish(scope, failure(reason, 400));
  assert.equal(store.size, 0);
  assert.deepEqual(states(outbox), [], 'the bubble goes');
  assert.deepEqual(outbox.takeReturned(scope), { ...reservedMessage(reserved), reason });
  assert.equal(outbox.takeReturned(scope), null);
  assert.equal(outbox.snapshot(scope).refusal, reason, 'the reason stays for later visits');
  outbox.reserve(scope, value());
  assert.equal(outbox.snapshot(scope).refusal, null, 'the next message ends it');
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
  assert.deepEqual(states(reloaded), ['accepted'], 'it is kept as accepted until it can be forgotten');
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
  outbox.forgetShown(scope, [], 'u1', answered);
  outbox.settleFromRead(scope, [], 'u1');
  assert.equal(outbox.snapshot(scope), held, 'a read that changes nothing keeps the snapshot');
  assert.equal(heard, 3);
  outbox.settleFromRead(scope, [copy('op-1')], 'u1');
  assert.equal(heard, 4, 'settling from a read notifies');
  unsubscribe();
  outbox.forgetShown(scope, [copy('op-1')], 'u1', answered);
  assert.equal(heard, 4);
});

test('reset forgets every message the outbox holds, so the next person in the tab starts with none of the last one’s', () => {
  const { outbox, store } = outboxOver();
  const other = reservationName('thread', 'discussion');
  // One conversation holds an unconfirmed message; another a refusal and the refused message.
  outbox.reserve(scope, value());
  outbox.begin(scope);
  outbox.finish(scope, { status: 504 });
  outbox.reserve(other, value('Too long'));
  outbox.begin(other);
  outbox.finish(other, failure('The message is longer than this thread accepts. Shorten it.', 400));
  assert.deepEqual(states(outbox), ['unconfirmed']);
  let heard = 0;
  outbox.subscribe(scope, () => { heard += 1; });
  // The reservation store is keyed by user (`reserveOperation`), so the next person reads none of theirs.
  store.clear();
  outbox.reset();
  assert.equal(heard, 1, 'a view of the conversation hears it');
  assert.deepEqual(states(outbox), []);
  assert.equal(outbox.snapshot(scope).reserved, null);
  assert.equal(outbox.takeReturned(other), null);
  assert.equal(outbox.snapshot(other).refusal, null);
  assert.deepEqual(outbox.snapshot(other).accepted, []);
  // The next message reserves as on a fresh tab.
  assert.ok(outbox.reserve(scope, value('Mine')));
});

test('a message sends media items as mediaIds and other files as attachmentIds', () => {
  const value = messageValue({ text: ' look ', files: [
    { id: 'f', name: 'notes.md', mediaType: 'text/markdown', size: 3 },
    { id: 'm', name: 'shot.png', mediaType: 'image/png', size: 9, media: true },
  ] });
  assert.deepEqual(value.payload, { text: 'look', attachmentIds: ['f'], mediaIds: ['m'] });
  assert.deepEqual(value.attachments.map(file => file.media ?? false), [false, true]);
  assert.deepEqual(messageValue({ text: 'x', files: [{ id: 'm', name: 's', mediaType: 'video/mp4', size: 1, media: true }] }).payload,
    { text: 'x', mediaIds: ['m'] });
});
