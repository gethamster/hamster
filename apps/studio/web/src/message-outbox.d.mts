import type { MessageAttachment } from './components/MessageAttachments';
import type { ConversationMessage } from './thread-shapes';

export type MessageValue = {
  expectedVersion: number | null;
  payload: { text: string; resourceId?: string; attachmentIds?: string[] };
  attachments: MessageAttachment[];
};
export type MessageReservation = { operationId: string; value: MessageValue };
export type OutboxMessage = { operationId: string; text: string; attachments: MessageAttachment[] };
/** An accepted message, with the ticket of the latest thread request issued when it was accepted,
 * and the server's sentence when it stored the message but could not deliver it. */
export type AcceptedMessage = OutboxMessage & { issuedBefore: number; notice?: string };
/** A refused message on its way back to the field, with the server's reason. */
export type ReturnedMessage = OutboxMessage & { reason: string };
export type PendingBubble = OutboxMessage & { state: 'sending' | 'unconfirmed' | 'accepted'; notice?: string };
export type MessageOutcome = 'accepted' | 'refused' | 'unconfirmed';
/** The server's answer to a failed send, as `api.ts` throws it: its sentence (the error's message,
 * which becomes a refusal's reason or a stored message's notice), its status and `stored`. `{}`
 * when there was no answer. */
export type SendAnswer = (Error & { status?: number; stored?: boolean }) | Record<string, never>;
export type OutboxSnapshot = {
  reserved: MessageReservation | null;
  sending: boolean;
  /** A read showed the reserved message's copy while its request was in flight. */
  shown: boolean;
  accepted: readonly AcceptedMessage[];
  returned: ReturnedMessage | null;
  /** The last refused message's reason, once its text went back to the field; cleared by the next reserve. */
  refusal: string | null;
};
type ReadMessage = Pick<ConversationMessage, 'authorId' | 'operationId'>;
export type MessageReservations = {
  get(name: string): MessageReservation | null;
  reserve(name: string, value: MessageValue): MessageReservation;
  clear(name: string): void;
};
export type MessageOutbox = {
  snapshot(scope: string): OutboxSnapshot;
  subscribe(scope: string, listener: () => void): () => void;
  reserve(scope: string, value: MessageValue): MessageReservation | null;
  begin(scope: string): void;
  finish(scope: string, answer?: SendAnswer): void;
  settleFromRead(scope: string, messages: readonly ReadMessage[], authorId: string): void;
  forgetShown(scope: string, messages: readonly ReadMessage[], authorId: string, answeredThrough: (ticket: number) => boolean): void;
  takeReturned(scope: string): ReturnedMessage | null;
  reset(): void;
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
export function outcome(answer?: SendAnswer): MessageOutcome;
export function copied(message: { operationId: string }, messages: readonly ReadMessage[], authorId: string): boolean;
export function pendingBubbles(snapshot: OutboxSnapshot, messages: readonly ReadMessage[], authorId: string): PendingBubble[];
export function createMessageOutbox(reservations: MessageReservations, lastIssued: () => number): MessageOutbox;
