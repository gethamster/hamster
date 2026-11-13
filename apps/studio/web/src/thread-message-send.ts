import { ApiError, post } from "./api";
import { clearOperation, pendingOperation, reserveOperation } from "./agent-intelligence";
import { commandBody, createMessageOutbox, messageValue, outcome, reservationName, type MessageValue, type SendAnswer } from "./message-outbox.mjs";
import { answeredThrough, lastIssued } from "./thread-requests.mjs";
import type { ConversationMessage, ThreadDetail } from "./thread-shapes";

/** Shared by every view of a conversation, so it outlives navigation. */
export const threadMessages = createMessageOutbox({
  get: name => pendingOperation<MessageValue>(name),
  reserve: (name, value) => reserveOperation(name, value),
  clear: clearOperation,
}, lastIssued);

/** The server's answer to a failed send; no status when there was no answer. */
const answerOf = (error: unknown): SendAnswer => error instanceof ApiError ? error : {};

/** What the server's answer to a failed send decides. */
export const sendOutcome = (error: unknown) => outcome(answerOf(error));

/** Reserves the message and sends it. Resolves with the thread's detail when the server
 * accepts it; rejects with the server's error after recording the outcome. Returns null,
 * sending nothing, while the conversation already has a message reserved. */
export function sendThreadMessage(
  threadId: string,
  conversationId: string,
  message: Parameters<typeof messageValue>[0],
): Promise<ThreadDetail> | null {
  const name = reservationName(threadId, conversationId);
  return threadMessages.reserve(name, messageValue(message)) ? deliver(threadId, name) : null;
}

/** Resends an unconfirmed message with its reserved operation ID and body. */
export function retryThreadMessage(threadId: string, conversationId: string): Promise<ThreadDetail> | null {
  const name = reservationName(threadId, conversationId);
  const { reserved, sending } = threadMessages.snapshot(name);
  return reserved && !sending ? deliver(threadId, name) : null;
}

/** A read of the conversation (a poll, or any command's answer): a reserved message whose copy
 * it holds is settled, and an accepted one whose copy it holds stops being kept once no request
 * of the thread issued before its acceptance is still on its way. */
export function observeThreadRead(threadId: string, conversationId: string, messages: readonly ConversationMessage[], authorId: string) {
  const name = reservationName(threadId, conversationId);
  threadMessages.settleFromRead(name, messages, authorId);
  threadMessages.forgetShown(name, messages, authorId, ticket => answeredThrough(threadId, ticket));
}

async function deliver(threadId: string, name: string): Promise<ThreadDetail> {
  const reserved = threadMessages.snapshot(name).reserved!;
  threadMessages.begin(name);
  try {
    const detail = await post<ThreadDetail>(`/api/v1/threads/${encodeURIComponent(threadId)}/commands`, commandBody(reserved));
    threadMessages.finish(name);
    return detail;
  } catch (error) {
    threadMessages.finish(name, answerOf(error));
    throw error;
  }
}
