import { apiSession, post } from "./api";
import { clearOperation, pendingOperation, reserveOperation } from "./agent-intelligence";
import { commandBody, copied, createMessageOutbox, messageValue, outcome, reservationName, reservedMessage, type MessageReservation, type MessageValue } from "./message-outbox.mjs";
import { isSessionExpired, keepExpiredDraft } from "./session-expiry.mjs";
import type { ConversationMessage, ThreadDetail } from "./thread-shapes";

/** Shared by every view of a conversation, so it outlives navigation. */
export const threadMessages = createMessageOutbox();

export const reservedThreadMessage = (threadId: string, conversationId: string) =>
  pendingOperation<MessageValue>(reservationName(threadId, conversationId));

/** Reserves the message and sends it. Resolves with the thread's detail when the server
 * accepts it; rejects with the server's error after recording the outcome. Returns null,
 * sending nothing, while the conversation already has a message reserved. */
export function sendThreadMessage(
  threadId: string,
  conversationId: string,
  message: Parameters<typeof messageValue>[0],
): Promise<ThreadDetail> | null {
  const name = reservationName(threadId, conversationId);
  if (pendingOperation(name)) return null;
  return deliver(threadId, conversationId, reserveOperation(name, messageValue(message)));
}

/** Resends an unconfirmed message with its reserved operation ID and body. */
export function retryThreadMessage(threadId: string, conversationId: string): Promise<ThreadDetail> | null {
  const name = reservationName(threadId, conversationId);
  const reservation = pendingOperation<MessageValue>(name);
  if (!reservation || threadMessages.snapshot(name).sending) return null;
  return deliver(threadId, conversationId, reservation);
}

/** A poll read of the conversation: a copy takes over its accepted message, and over an
 * unconfirmed reservation, which is then released. */
export function observeThreadRead(threadId: string, conversationId: string, messages: readonly ConversationMessage[], authorId: string) {
  const name = reservationName(threadId, conversationId);
  const reservation = pendingOperation<MessageValue>(name);
  if (reservation && !threadMessages.snapshot(name).sending && copied(reservation, messages, authorId)) clearOperation(name);
  threadMessages.observePoll(name, messages, authorId);
}

async function deliver(threadId: string, conversationId: string, reservation: MessageReservation): Promise<ThreadDetail> {
  const name = reservationName(threadId, conversationId);
  const message = reservedMessage(reservation);
  threadMessages.begin(name, reservation.operationId);
  let detail: ThreadDetail;
  try {
    detail = await post<ThreadDetail>(`/api/v1/threads/${encodeURIComponent(threadId)}/commands`, commandBody(reservation));
  } catch (error) {
    // Release before the store notifies, so its listeners read the reservation as it now stands.
    const failed = error as { status?: number; stored?: boolean };
    if (outcome(failed) !== "unconfirmed") clearOperation(name);
    if (isSessionExpired(error)) keepExpiredDraft(sessionStorage, apiSession()?.user.id, conversationId, message.text);
    threadMessages.finish(name, message, failed);
    throw error;
  }
  clearOperation(name);
  threadMessages.finish(name, message);
  return detail;
}
