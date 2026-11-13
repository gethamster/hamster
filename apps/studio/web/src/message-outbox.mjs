// Messages a person sent from a thread composer that the list shows before the server's copy.
// An entry is the server's copy once a read holds a message by the same author with the same
// operation ID; until then the list shows the entry, so a read that lacks the copy never makes
// the message vanish.

export const outboxScope = (userId, conversationId) => JSON.stringify([userId, conversationId]);

const EMPTY = Object.freeze([]);

/** True when one of the entries still waits for its command's response. */
export const sending = entries => entries.some(entry => entry.state === 'sending');

/** True when the message is the stored copy of the entry. */
export const matches = (entry, message) =>
  Boolean(message.operationId) && message.authorId === entry.authorId && message.operationId === entry.operationId;

/** The entries the list shows after its messages: every entry not yet returned to the field
 * whose stored copy is not among the messages. */
export const visible = (entries, messages) =>
  entries.filter(entry => entry.state !== 'returned' && !messages.some(message => matches(entry, message)));

export function createMessageOutbox() {
  const scopes = new Map();
  const listeners = new Map();
  let sequence = 0;
  const snapshot = scope => scopes.get(scope) ?? EMPTY;
  const write = (scope, entries) => {
    if (entries.length) scopes.set(scope, entries);
    else scopes.delete(scope);
    listeners.get(scope)?.forEach(listener => listener());
  };
  const update = (scope, change) => {
    const entries = snapshot(scope);
    const next = entries.flatMap(entry => change(entry) ?? []);
    if (next.length !== entries.length || next.some((entry, index) => entry !== entries[index])) write(scope, next);
  };
  const decided = (entry, messages) =>
    messages.some(message => matches(entry, message)) ? null : { ...entry, state: 'returned' };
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
    /** The new entry, or null while another message of this scope waits for its response. */
    begin(scope, { operationId, authorId, text, attachments = [] }) {
      const entries = snapshot(scope);
      if (sending(entries)) return null;
      const entry = {
        key: String(++sequence),
        operationId,
        authorId,
        text: text.trim(),
        attachments: attachments.map(({ id, name, mediaType, size }) => ({ id, name, mediaType, size })),
        state: 'sending',
        failedAt: null,
      };
      write(scope, [...entries, entry]);
      return entry;
    },
    /** The command answered: the server stored the message. */
    settle(scope, key) {
      update(scope, entry => (entry.key === key && entry.state === 'sending' ? { ...entry, state: 'sent' } : entry));
    },
    /** The command failed: whether the server stored the message is decided by a later read. */
    fail(scope, key) {
      const failedAt = ++sequence;
      update(scope, entry => (entry.key === key && entry.state === 'sending' ? { ...entry, state: 'failed', failedAt } : entry));
    },
    /** A read issued after the failure: a stored copy takes the entry's place; without one, the
     * entry's text and files go back to the field. */
    decide(scope, key, messages) {
      update(scope, entry => (entry.key === key && entry.state === 'failed' ? decided(entry, messages) : entry));
    },
    /** Take before issuing a poll read and pass to `observePoll`, so a read already in flight when
     * a command failed decides nothing. */
    readMark: () => sequence,
    /** A poll read of the scope's conversation: a sent entry whose copy it holds is dropped, and a
     * failed entry is decided when the read was issued after the failure. */
    observePoll(scope, messages, mark) {
      update(scope, entry => {
        if (entry.state === 'sent') return messages.some(message => matches(entry, message)) ? null : entry;
        if (entry.state === 'failed' && mark >= entry.failedAt) return decided(entry, messages);
        return entry;
      });
    },
    /** The text and files of the scope's returned entries, in the order they were sent, once. */
    takeReturned(scope) {
      const returned = snapshot(scope).filter(entry => entry.state === 'returned');
      if (!returned.length) return null;
      update(scope, entry => (entry.state === 'returned' ? null : entry));
      return {
        text: returned.map(entry => entry.text).filter(Boolean).join('\n\n'),
        attachments: returned.flatMap(entry => entry.attachments),
      };
    },
  };
}
