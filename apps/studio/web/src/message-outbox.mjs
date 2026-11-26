// A thread message on its way is its reservation: the operation ID and command body kept by
// a reservation store (`reserveOperation`: in memory and in the tab's sessionStorage) until the
// server answers. The outbox owns that reservation for each conversation: its snapshot holds
// it, whether its request is in flight, whether a read already showed its copy, accepted messages
// that an answer still on its way may lack, and the one refused message that goes back to the
// field with the server's reason. Every change notifies.
import { userMessage } from './api-errors.mjs';
import { isSessionExpired } from './session-expiry.mjs';

/** The reservation name of a conversation's message; one message per conversation at a time. */
export const reservationName = (threadId, conversationId) => `thread-message:${threadId}:${conversationId}`;

/** The reserved value of a message: its command fields, with the text trimmed once so a
 * resend carries exactly the same body, and its files for its bubble. Files marked `media` are
 * media items (`mediaIds`); the rest are message files (`attachmentIds`). */
export function messageValue({ text, files = [], resourceId, expectedVersion }) {
  return {
    expectedVersion: expectedVersion ?? null,
    payload: {
      text: text.trim(),
      ...(resourceId ? { resourceId } : {}),
      ...(files.some(file => !file.media) ? { attachmentIds: files.filter(file => !file.media).map(file => file.id) } : {}),
      ...(files.some(file => file.media) ? { mediaIds: files.filter(file => file.media).map(file => file.id) } : {}),
    },
    attachments: files.map(({ id, name, mediaType, size, media }) => ({ id, name, mediaType, size, ...(media ? { media: true } : {}) })),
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

const EMPTY = Object.freeze({ reserved: null, sending: false, shown: false, accepted: Object.freeze([]), returned: null, refusal: null });

/**
 * @param {{ get: (name: string) => any, reserve: (name: string, value: any) => any, clear: (name: string) => void }} reservations
 * @param {() => number} lastIssued The ticket of the latest thread request issued (`thread-requests.mjs`).
 */
export function createMessageOutbox(reservations, lastIssued) {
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
    if (!next.reserved && !next.sending && !next.accepted.length && !next.returned && !next.refusal) scopes.delete(scope);
    else scopes.set(scope, next);
    listeners.get(scope)?.forEach(listener => listener());
  };
  /** Releases the reservation; `settled` lists what the release changes besides. */
  const release = (scope, settled) => {
    reservations.clear(scope);
    write(scope, { reserved: null, sending: false, shown: false, ...settled });
  };
  /** The reserved message, now known to be stored, kept with the latest request issued: any
   * request issued up to then may have been read before the message was stored. `notice` is the
   * server's sentence when it stored the message but could not deliver it. */
  const accept = (scope, notice) => {
    const { reserved, accepted } = snapshot(scope);
    const message = { ...reservedMessage(reserved), issuedBefore: lastIssued() };
    release(scope, { accepted: [...accepted, notice ? { ...message, notice } : message] });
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
    /** Reserves the conversation's message; null while it already has one. A new message ends the
     * last refusal's reason. */
    reserve(scope, value) {
      if (snapshot(scope).reserved) return null;
      const reserved = reservations.reserve(scope, value);
      write(scope, { reserved, refusal: null });
      return reserved;
    },
    /** The reserved message's request is in flight. */
    begin(scope) {
      write(scope, { sending: true });
    },
    /** Records the server's answer to the request (none for a success). An unconfirmed message
     * keeps its reservation for Retry, unless a read already showed its copy, which proves it is
     * stored; any other answer releases it. A stored message that failed keeps the answer's
     * sentence as its notice; a refused message goes back to the field with it as its reason. A
     * refusal for an expired session returns nothing to the field: the sign-in path keeps the text. */
    finish(scope, answer) {
      const result = outcome(answer);
      if (result === 'unconfirmed' && !snapshot(scope).shown) {
        write(scope, { sending: false });
        return;
      }
      if (result !== 'refused') accept(scope, answer?.stored === true ? userMessage(answer) : undefined);
      else release(scope, isSessionExpired(answer) ? {} : { returned: { ...reservedMessage(snapshot(scope).reserved), reason: userMessage(answer) } });
    },
    /** Any read of the conversation that holds the reserved message's stored copy proves it was
     * stored. An unconfirmed message is accepted at once; a message still on its way is marked
     * shown, and its answer then accepts it even when that answer leaves it unconfirmed. */
    settleFromRead(scope, messages, authorId) {
      const { reserved, sending, shown } = snapshot(scope);
      if (!reserved || !copied(reserved, messages, authorId)) return;
      if (!sending) accept(scope);
      else if (!shown) write(scope, { shown: true });
    },
    /** A read holds these messages: an accepted message whose copy it holds is no longer kept,
     * once every request of the thread issued up to its acceptance has been answered
     * (`answeredThrough`). An answer issued before the message was stored can lack its copy,
     * whatever its version (a stored message that Chief did not receive leaves the version as
     * it was), and it would then hide the message. */
    forgetShown(scope, messages, authorId, answeredThrough) {
      const { accepted } = snapshot(scope);
      const kept = accepted.filter(message => !copied(message, messages, authorId) || !answeredThrough(message.issuedBefore));
      if (kept.length !== accepted.length) write(scope, { accepted: kept });
    },
    /** Forgets every conversation's messages held in memory, for the next person to use the tab:
     * the reservation store keeps each person's own reservations under their ID. */
    reset() {
      const names = [...scopes.keys()];
      scopes.clear();
      names.forEach(name => listeners.get(name)?.forEach(listener => listener()));
    },
    /** The refused message's text and files, once; its reason stays as `refusal`, for every visit
     * to the conversation, until the next message is reserved. */
    takeReturned(scope) {
      const { returned } = snapshot(scope);
      if (returned) write(scope, { returned: null, refusal: returned.reason });
      return returned;
    },
  };
}
