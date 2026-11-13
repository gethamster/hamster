import type { MessageAttachment } from './components/MessageAttachments';
import type { ConversationMessage } from './thread-shapes';

/** `sending` until the command answers; `sent` once it did; `failed` until a read decides
 * whether the server stored it; `returned` when it did not, until the field takes it back. */
export type OutboxState = 'sending' | 'sent' | 'failed' | 'returned';
export type OutboxEntry = {
  key: string;
  operationId: string;
  authorId: string;
  text: string;
  attachments: MessageAttachment[];
  state: OutboxState;
  failedAt: number | null;
};
export type OutboxMessage = Pick<ConversationMessage, 'authorId' | 'operationId'>;
export type MessageOutbox = {
  snapshot(scope: string): readonly OutboxEntry[];
  subscribe(scope: string, listener: () => void): () => void;
  begin(scope: string, message: { operationId: string; authorId: string; text: string; attachments?: MessageAttachment[] }): OutboxEntry | null;
  settle(scope: string, key: string): void;
  fail(scope: string, key: string): void;
  decide(scope: string, key: string, messages: readonly OutboxMessage[]): void;
  readMark(): number;
  observePoll(scope: string, messages: readonly OutboxMessage[], mark: number): void;
  takeReturned(scope: string): { text: string; attachments: MessageAttachment[] } | null;
};
export function outboxScope(userId: string, conversationId: string): string;
export function sending(entries: readonly OutboxEntry[]): boolean;
export function matches(entry: OutboxEntry, message: OutboxMessage): boolean;
export function visible(entries: readonly OutboxEntry[], messages: readonly OutboxMessage[]): OutboxEntry[];
export function createMessageOutbox(): MessageOutbox;
