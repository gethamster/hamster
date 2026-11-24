import type { ThreadDetail } from './thread-shapes';

type Base = { key: string; at: string | null; text?: string };
export type TimelineEvent =
  | (Base & { kind: 'origin'; at: string; text: string; conversationId: string | null; opening: string | null })
  | (Base & { kind: 'person' | 'sandbox'; at: string; text: string; detail?: string | null; title?: string; entry?: string; quote?: string | null })
  | (Base & { kind: 'result'; at: string; text: string; details: string | null; checks: { command: string; passed: boolean }[]; repositories: { name: string; branch: string; commit: string; pullRequest: string | null }[] })
  | (Base & { kind: 'change'; at: string; text: string; change: string; href: string | null })
  | (Base & { kind: 'knowledge'; at: string; text: string; change: string; artifactId: string | null; href: string | null; quiet?: boolean; detail?: string | null })
  | (Base & { kind: 'conversation'; at: string; text: string; entry: string; quote: string | null; detail: string | null })
  | (Base & { kind: 'question'; question: string; answer: string | null; answeredBy?: string; waitingFor?: string | null; questionId?: string | null; respondentId?: string });

/** One entry of a thread's conversation (`thread_conversation.rs`). */
export type ConversationEntry = {
  entryId: string; kind: string; at: string; summary: string; body?: string | null;
  by?: { memberId: string; name?: string | null } | null; to?: { memberId: string; name?: string | null }[];
  about?: { kind: string; id: string; title?: string; name?: string } | null; data?: Record<string, any>;
};
export type ExchangeMessage = { id: string; author: string; authorId?: string; text: string; at: string; metadata: string | null; exchange: true; outgoing: boolean; mediaIds?: string[] };

export function timelineEvents(thread: (Pick<ThreadDetail, 'teamWork' | 'members' | 'records' | 'projectId' | 'title'> & { knowledgeProposals?: ThreadDetail['knowledgeProposals'] } & { origin?: ThreadDetail['origin']; localSessions?: unknown; conversation?: ConversationEntry[] }) | null | undefined): TimelineEvent[];
export function exchangeMessages(thread: { viewerId?: string; conversation?: ConversationEntry[] } | null | undefined): ExchangeMessage[];
export function timelinePlacements(messages: { at?: string }[], events: TimelineEvent[]): { event: TimelineEvent; index: number }[];
export function eventTime(at: string, now?: Date): string;
export function openingMessage(thread: Pick<ThreadDetail, 'messages' | 'title'> | null | undefined): { id: string; text: string; restatesTitle: boolean } | null;
export function shownMessages<M extends { id?: string }>(thread: (Pick<ThreadDetail, 'messages' | 'title'> & { origin?: ThreadDetail['origin'] }) | null | undefined, messages: M[]): M[];
