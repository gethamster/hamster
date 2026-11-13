import type { MessageAttachment } from './components/MessageAttachments';
import type { ConversationMessage } from './thread-shapes';

export type MessageValue = {
  expectedVersion: number | null;
  payload: { text: string; resourceId?: string; attachmentIds?: string[] };
  attachments: MessageAttachment[];
};
export type MessageReservation = { operationId: string; value: MessageValue };
export type OutboxMessage = { operationId: string; text: string; attachments: MessageAttachment[] };
export type PendingMessage = OutboxMessage & { state: 'sending' | 'unconfirmed' | 'accepted' };
export type MessageOutcome = 'accepted' | 'stored' | 'refused' | 'unconfirmed';
export type OutboxSnapshot = {
  sending: string | null;
  accepted: readonly OutboxMessage[];
  returned: OutboxMessage | null;
};
type ReadMessage = Pick<ConversationMessage, 'authorId' | 'operationId'>;
export type MessageOutbox = {
  snapshot(scope: string): OutboxSnapshot;
  subscribe(scope: string, listener: () => void): () => void;
  begin(scope: string, operationId: string): void;
  finish(scope: string, message: OutboxMessage, error?: { status?: number; stored?: boolean }): MessageOutcome;
  observePoll(scope: string, messages: readonly ReadMessage[], authorId: string): void;
  takeReturned(scope: string): OutboxMessage | null;
};
export function reservationName(threadId: string, conversationId: string): string;
export function messageValue(message: {
  text: string;
  files?: MessageAttachment[];
  resourceId?: string;
  expectedVersion?: number | null;
}): MessageValue;
export function commandBody(reservation: MessageReservation): {
  operationId: string;
  expectedVersion: number | null;
  action: 'message';
  payload: MessageValue['payload'];
};
export function reservedMessage(reservation: MessageReservation): OutboxMessage;
export function outcome(error?: { status?: number; stored?: boolean }): MessageOutcome;
export function copied(message: { operationId: string }, messages: readonly ReadMessage[], authorId: string): boolean;
export function pendingMessages(
  reservation: MessageReservation | null,
  snapshot: OutboxSnapshot,
  messages: readonly ReadMessage[],
  authorId: string,
): PendingMessage[];
export function createMessageOutbox(): MessageOutbox;
