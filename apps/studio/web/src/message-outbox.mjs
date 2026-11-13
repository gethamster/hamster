// A thread message on its way is its reservation: the operation ID and command body that
// `reserveOperation` keeps (in memory and in the tab's sessionStorage) until the server
// answers. This module holds only what the reservation does not: which reservation has a
// request in flight, accepted messages whose copy the list has not shown yet, and the one
// refused message that goes back to the field.
import { isSessionExpired } from './session-expiry.mjs';

/** The reservation name of a conversation's message; one message per conversation at a time. */
export const reservationName = (threadId, conversationId) => `thread-message:${threadId}:${conversationId}`;

/** The reserved value of a message: its command fields, with the text trimmed once so a
 * resend carries exactly the same body, and its files' details for its bubble. */
export function messageValue({ text, files = [], resourceId, expectedVersion }) {
  const attachments = files.map(({ id, name, mediaType, size }) => ({ id, name, mediaType, size }));
  return {
    expectedVersion: expectedVersion ?? null,
    payload: {
      text: text.trim(),
      ...(resourceId ? { resourceId } : {}),
      ...(attachments.length ? { attachmentIds: attachments.map(file => file.id) } : {}),
    },
    attachments,
  };
}

/** The thread command that sends a reservation; a resend sends the same body. */
export const commandBody = ({ operationId, value }) =>
  ({ operationId, expectedVersion: value.expectedVersion, action: 'message', payload: value.payload });

/** The message a reservation shows. */
export const reservedMessage = ({ operationId, value }) =>
  ({ operationId, text: value.payload.text, attachments: value.attachments });

/** What the server's answer decides: `accepted`; `stored` (in the thread, its delivery
 * failed); `refused` (below 500 without `stored`: nothing was stored); `unconfirmed`
 * (500 and above without `stored`, or no answer). */
export function outcome(error) {
  if (!error) return 'accepted';
  if (error.stored === true) return 'stored';
  return typeof error.status === 'number' && error.status < 500 ? 'refused' : 'unconfirmed';
}

/** True when the read holds the stored copy of the message. */
export const copied = (message, messages, authorId) =>
  messages.some(item => item.authorId === authorId && item.operationId === message.operationId);

/** The bubbles a conversation shows after its messages: accepted messages, then its reserved
 * message (`sending` while its request is in flight, else `unconfirmed`), each until the read
 * being rendered holds its copy. */
export function pendingMessages(reservation, snapshot, messages, authorId) {
  const reserved = reservation
    ? [{ ...reservedMessage(reservation), state: snapshot.sending === reservation.operationId ? 'sending' : 'unconfirmed' }]
    : [];
  return [...snapshot.accepted.map(message => ({ ...message, state: 'accepted' })), ...reserved]
    .filter(message => !copied(message, messages, authorId));
}

const EMPTY = Object.freeze({ sending: null, accepted: Object.freeze([]), returned: null });

export function createMessageOutbox() {
  const scopes = new Map();
  const listeners = new Map();
  const snapshot = scope => scopes.get(scope) ?? EMPTY;
  const write = (scope, change) => {
    const next = { ...snapshot(scope), ...change };
    if (next.sending === null && !next.accepted.length && next.returned === null) scopes.delete(scope);
    else scopes.set(scope, next);
    listeners.get(scope)?.forEach(listener => listener());
  };
  return {
    snapshot,
    subscribe(scope, listener) {
      const set = listeners.get(scope) ?? new Set();
      set.add(listener);
      listeners.set(scope, set);
      return () => {
        set.delete(listener);
        if (!set.size) listeners.delete(scope);
      };
    },
    /** The reserved message's request is in flight. */
    begin(scope, operationId) {
      write(scope, { sending: operationId });
    },
    /** Records the answer to the message's request and returns its outcome. The caller
     * releases the reservation unless the outcome is `unconfirmed`. A refusal for an
     * expired session returns nothing to the field: the sign-in path keeps the text. */
    finish(scope, message, error) {
      const result = outcome(error);
      const accepted = result === 'accepted' || result === 'stored';
      const returned = result === 'refused' && !isSessionExpired(error);
      write(scope, {
        sending: null,
        ...(accepted ? { accepted: [...snapshot(scope).accepted, message] } : {}),
        ...(returned ? { returned: message } : {}),
      });
      return result;
    },
    /** A poll read of the conversation: accepted messages whose copy it holds are dropped.
     * A later read that lacks the copy (an older command response) then hides the message
     * until the next poll, as it does for any sent message. */
    observePoll(scope, messages, authorId) {
      const { accepted } = snapshot(scope);
      const kept = accepted.filter(message => !copied(message, messages, authorId));
      if (kept.length !== accepted.length) write(scope, { accepted: kept });
    },
    /** The refused message's text and files, once. */
    takeReturned(scope) {
      const { returned } = snapshot(scope);
      if (returned) write(scope, { returned: null });
      return returned;
    },
  };
}
