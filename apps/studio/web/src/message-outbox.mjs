// A thread message on its way is its reservation: the operation ID and command body kept by
// a reservation store (`reserveOperation`: in memory and in the tab's sessionStorage) until the
// server answers. The outbox owns that reservation for each conversation: its snapshot holds
// it, whether its request is in flight, accepted messages whose copy the list has not shown
// yet, and the one refused message that goes back to the field. Every change notifies.
import { isSessionExpired } from './session-expiry.mjs';

/** The reservation name of a conversation's message; one message per conversation at a time. */
export const reservationName = (threadId, conversationId) => `thread-message:${threadId}:${conversationId}`;

/** The reserved value of a message: its command fields, with the text trimmed once so a
 * resend carries exactly the same body, and its files for its bubble. */
export function messageValue({ text, files = [], resourceId, expectedVersion }) {
  return {
    expectedVersion: expectedVersion ?? null,
    payload: {
      text: text.trim(),
      ...(resourceId ? { resourceId } : {}),
      ...(files.length ? { attachmentIds: files.map(file => file.id) } : {}),
    },
    attachments: files.map(({ id, name, mediaType, size }) => ({ id, name, mediaType, size })),
  };
}

/** The thread command that sends a reservation; a resend sends the same body. */
export const commandBody = ({ operationId, value }) =>
  ({ operationId, expectedVersion: value.expectedVersion, action: 'message', payload: value.payload });

/** The message a reservation shows. */
export const reservedMessage = ({ operationId, value }) =>
  ({ operationId, text: value.payload.text, attachments: value.attachments });

/** What the server's answer to a send decides. `accepted`: no error, or `stored` (the message is
 * in the thread; its delivery may have failed). `refused`: below 500 without `stored`, so nothing
 * was stored. `unconfirmed`: 500 or more without `stored`, or no answer. A thread send does not
 * use `durableAction`: with `stored` in the answer, a 409 without it is a definite refusal. */
export function outcome(answer) {
  if (!answer || answer.stored === true) return 'accepted';
  return typeof answer.status === 'number' && answer.status < 500 ? 'refused' : 'unconfirmed';
}

/** True when the read holds the stored copy of the message. */
export const copied = (message, messages, authorId) =>
  messages.some(item => item.authorId === authorId && item.operationId === message.operationId);

/** The bubbles a conversation shows after its messages: accepted messages, then its reserved
 * message (`sending` while its request is in flight, else `unconfirmed`), each until the read
 * being rendered holds its copy. */
export function pendingBubbles(snapshot, messages, authorId) {
  const reserved = snapshot.reserved
    ? [{ ...reservedMessage(snapshot.reserved), state: snapshot.sending ? 'sending' : 'unconfirmed' }]
    : [];
  return [...snapshot.accepted.map(message => ({ ...message, state: 'accepted' })), ...reserved]
    .filter(message => !copied(message, messages, authorId));
}

const EMPTY = Object.freeze({ reserved: null, sending: false, accepted: Object.freeze([]), returned: null });

/** @param {{ get: (name: string) => any, reserve: (name: string, value: any) => any, clear: (name: string) => void }} reservations */
export function createMessageOutbox(reservations) {
  const scopes = new Map();
  const listeners = new Map();
  const snapshot = scope => {
    if (!scopes.has(scope)) {
      // A reservation kept across a reload shows again, as unconfirmed.
      const reserved = reservations.get(scope);
      if (reserved) scopes.set(scope, { ...EMPTY, reserved });
    }
    return scopes.get(scope) ?? EMPTY;
  };
  const write = (scope, change) => {
    const next = { ...snapshot(scope), ...change };
    if (!next.reserved && !next.sending && !next.accepted.length && !next.returned) scopes.delete(scope);
    else scopes.set(scope, next);
    listeners.get(scope)?.forEach(listener => listener());
  };
  /** Releases the reservation; `settled` lists what the release changes besides. */
  const release = (scope, settled) => {
    reservations.clear(scope);
    write(scope, { reserved: null, sending: false, ...settled });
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
    /** Reserves the conversation's message; null while it already has one. */
    reserve(scope, value) {
      if (snapshot(scope).reserved) return null;
      const reserved = reservations.reserve(scope, value);
      write(scope, { reserved });
      return reserved;
    },
    /** The reserved message's request is in flight. */
    begin(scope) {
      write(scope, { sending: true });
    },
    /** Records the server's answer to the request (none for a success). An unconfirmed message
     * keeps its reservation for Retry; any other answer releases it. A refusal for an expired
     * session returns nothing to the field: the sign-in path keeps the text. */
    finish(scope, answer) {
      const result = outcome(answer);
      if (result === 'unconfirmed') {
        write(scope, { sending: false });
        return;
      }
      const message = reservedMessage(snapshot(scope).reserved);
      release(scope, result === 'accepted'
        ? { accepted: [...snapshot(scope).accepted, message] }
        : isSessionExpired(answer) ? {} : { returned: message });
    },
    /** Any read of the conversation that holds the unconfirmed message's stored copy proves it
     * was stored: the reservation is released and the message is accepted. */
    settleFromRead(scope, messages, authorId) {
      const { reserved, sending, accepted } = snapshot(scope);
      if (reserved && !sending && copied(reserved, messages, authorId)) {
        release(scope, { accepted: [...accepted, reservedMessage(reserved)] });
      }
    },
    /** A poll read holds these messages: accepted messages whose copy it holds are no longer
     * kept. A command response does not forget them, because a poll issued before the commit
     * can answer after it, and its detail would then lack the copy. */
    forgetShown(scope, messages, authorId) {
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
