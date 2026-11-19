// @ts-check
// Every read of a thread and every command on it holds a ticket from when it is issued until it
// settles. An answer can lack a sent message's stored copy only when its request was issued
// before the message was stored, so the outbox keeps an accepted message until every request of
// its thread issued up to its acceptance has been answered (`message-outbox.mjs` `forgetShown`).
let issued = 0;
/** @type {Map<string, Set<number>>} */
const open = new Map();

/** The ticket of the latest request issued, for any thread. */
export const lastIssued = () => issued;

/** Holds a ticket for `request`, a request of the thread issued just now, until it settles. The
 * ticket is returned before anything awaiting the request runs.
 * @template T
 * @param {string} threadId
 * @param {Promise<T>} request
 * @returns {Promise<T>} */
export function trackThreadRequest(threadId, request) {
  const ticket = ++issued;
  const tickets = open.get(threadId) ?? new Set();
  tickets.add(ticket);
  open.set(threadId, tickets);
  return request.finally(() => {
    tickets.delete(ticket);
    if (!tickets.size && open.get(threadId) === tickets) open.delete(threadId);
  });
}

/** True when every request of the thread issued up to `ticket` has settled.
 * @param {string} threadId
 * @param {number} ticket */
export function answeredThrough(threadId, ticket) {
  for (const held of open.get(threadId) ?? []) if (held <= ticket) return false;
  return true;
}
