import test from 'node:test';
import assert from 'node:assert/strict';
import { createMessageOutbox, matches, outboxScope, sending, visible } from './message-outbox.mjs';

const scope = outboxScope('u1', 'thread');
const file = { id: 'f1', name: 'brief.pdf', mediaType: 'application/pdf', size: 12, status: 'ready' };
const send = (outbox, operationId = 'op-1', text = '  Add export  ', attachments = []) =>
  outbox.begin(scope, { operationId, authorId: 'u1', text, attachments });
const copy = (operationId = 'op-1', extra = {}) => ({ id: `m-${operationId}`, authorId: 'u1', author: 'Ada', text: 'Add export', operationId, ...extra });

test('a scope holds one message waiting for its response', () => {
  const outbox = createMessageOutbox();
  const first = send(outbox);
  assert.equal(first.state, 'sending');
  assert.equal(first.text, 'Add export', 'the server trims the text it stores');
  assert.equal(send(outbox, 'op-2'), null);
  assert.ok(outbox.begin(outboxScope('u1', 'other'), { operationId: 'op-3', authorId: 'u1', text: 'Elsewhere' }), 'another conversation sends on its own');
  outbox.settle(scope, first.key);
  assert.equal(sending(outbox.snapshot(scope)), false);
  assert.ok(send(outbox, 'op-2'), 'the next message sends once the first one answered');
});

test('a message is the copy of an entry only by the same author and operation ID', () => {
  const entry = send(createMessageOutbox());
  assert.equal(matches(entry, copy()), true);
  assert.equal(matches(entry, copy('op-2')), false, 'identical text under another operation is another message');
  assert.equal(matches(entry, copy('op-1', { authorId: 'u2' })), false);
  assert.equal(matches(entry, { ...copy(), operationId: undefined }), false);
});

test('the entry shows until a read holds its copy, and a stale read that lacks it shows it again', () => {
  const outbox = createMessageOutbox();
  const entry = send(outbox);
  const older = [copy('op-0', { text: 'Add export' })];
  assert.deepEqual(visible(outbox.snapshot(scope), older), [entry]);
  outbox.settle(scope, entry.key);
  assert.deepEqual(visible(outbox.snapshot(scope), [...older, copy()]), [], 'the response holds the copy: one row');
  assert.deepEqual(visible(outbox.snapshot(scope), older).map(item => item.key), [entry.key], 'a stale poll lacks it: the message stays');
});

test('a sent entry is dropped only by a poll read that holds its copy', () => {
  const outbox = createMessageOutbox();
  const entry = send(outbox);
  outbox.observePoll(scope, [copy()], outbox.readMark());
  assert.equal(outbox.snapshot(scope)[0].state, 'sending', 'a poll while the command waits drops nothing');
  outbox.settle(scope, entry.key);
  outbox.observePoll(scope, [], outbox.readMark());
  assert.equal(outbox.snapshot(scope).length, 1, 'a poll without the copy keeps the entry');
  outbox.observePoll(scope, [copy()], outbox.readMark());
  assert.deepEqual(outbox.snapshot(scope), []);
});

test('a failed entry with a stored copy hands over to it', () => {
  const outbox = createMessageOutbox();
  const entry = send(outbox, 'op-1', 'Add export', [file]);
  outbox.fail(scope, entry.key);
  assert.equal(sending(outbox.snapshot(scope)), false, 'a failure frees the composer');
  assert.equal(visible(outbox.snapshot(scope), []).length, 1, 'undecided, the message stays in the list');
  outbox.decide(scope, entry.key, [copy('op-1', { undelivered: { operationId: 'op-1' } })]);
  assert.deepEqual(outbox.snapshot(scope), []);
  assert.equal(outbox.takeReturned(scope), null, 'nothing goes back to the field');
});

test('a failed entry the server did not store returns its text and files exactly once', () => {
  const outbox = createMessageOutbox();
  const entry = send(outbox, 'op-1', 'Add export', [file]);
  outbox.fail(scope, entry.key);
  outbox.decide(scope, entry.key, [copy('op-0')]);
  assert.deepEqual(visible(outbox.snapshot(scope), []), [], 'the bubble leaves the list');
  assert.deepEqual(outbox.takeReturned(scope), {
    text: 'Add export',
    attachments: [{ id: 'f1', name: 'brief.pdf', mediaType: 'application/pdf', size: 12 }],
  });
  assert.equal(outbox.takeReturned(scope), null);
  assert.deepEqual(outbox.snapshot(scope), []);
});

test('a poll decides a failed entry only when it was issued after the failure', () => {
  const outbox = createMessageOutbox();
  const entry = send(outbox);
  const inFlight = outbox.readMark();
  outbox.fail(scope, entry.key);
  outbox.observePoll(scope, [], inFlight);
  assert.equal(outbox.snapshot(scope)[0].state, 'failed', 'a read issued before the failure may predate the commit');
  outbox.observePoll(scope, [], outbox.readMark());
  assert.deepEqual(outbox.takeReturned(scope), { text: 'Add export', attachments: [] });

  const stored = send(outbox, 'op-2');
  outbox.fail(scope, stored.key);
  outbox.observePoll(scope, [copy('op-2')], outbox.readMark());
  assert.deepEqual(outbox.snapshot(scope), []);
});

test('returned messages come back together in the order they were sent', () => {
  const outbox = createMessageOutbox();
  const first = send(outbox, 'op-1', 'First');
  outbox.fail(scope, first.key);
  const second = send(outbox, 'op-2', '', [file]);
  outbox.fail(scope, second.key);
  outbox.observePoll(scope, [], outbox.readMark());
  assert.deepEqual(outbox.takeReturned(scope), {
    text: 'First',
    attachments: [{ id: 'f1', name: 'brief.pdf', mediaType: 'application/pdf', size: 12 }],
  });
});

test('subscribers of a scope hear its changes and snapshots stay stable between them', () => {
  const outbox = createMessageOutbox();
  let heard = 0;
  const unsubscribe = outbox.subscribe(scope, () => { heard += 1; });
  const empty = outbox.snapshot(scope);
  assert.equal(outbox.snapshot(scope), empty);
  const entry = send(outbox);
  assert.equal(heard, 1);
  const held = outbox.snapshot(scope);
  outbox.settle(scope, 'unknown');
  outbox.observePoll(scope, [], outbox.readMark());
  assert.equal(outbox.snapshot(scope), held, 'a change that changes nothing keeps the snapshot');
  assert.equal(heard, 1);
  outbox.settle(scope, entry.key);
  assert.equal(heard, 2);
  unsubscribe();
  outbox.observePoll(scope, [copy()], outbox.readMark());
  assert.equal(heard, 2);
});
