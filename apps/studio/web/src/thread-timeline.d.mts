import type { ThreadDetail } from './thread-shapes';

type Base = { key: string; at: string | null; text?: string; system?: boolean; actor?: string | null; joined?: string; join?: boolean; result?: { title: string; content: string } };
export type TimelineEvent =
  | (Base & { kind: 'origin'; at: string; text: string; conversationId: string | null; opening: string | null })
  | (Base & { kind: 'person' | 'sandbox'; at: string; text: string; detail?: string | null; title?: string; entry?: string; quote?: string | null })
  | (Base & { kind: 'result'; at: string; text: string; details: string | null; checks: { command: string; passed: boolean }[]; repositories: { name: string; branch: string; commit: string; pullRequest: string | null }[] })
  | (Base & { kind: 'change'; id: string; at: string; since: string | null; text: string; status: string | null; state: string | null; change: string; description: string | null; href: string | null; raisedBy: string | null; branch: string | null; heads: string[]; results: ChangeResult[] })
  | (Base & { kind: 'knowledge'; at: string; text: string; change: string; artifactId: string | null; href: string | null; quiet?: boolean; detail?: string | null })
  | (Base & { kind: 'conversation'; at: string; text: string; entry: string; quote: string | null; detail: string | null; artifactId?: string | null; href?: string | null })
  | (Base & { kind: 'question'; question: string; answer: string | null; answeredBy?: string; waitingFor?: string | null; questionId?: string | null; respondentId?: string });

/** A result note shown on its change's line. */
export type ChangeResult = { key: string; title: string; artifactId: string | null; href: string | null; at: string };

/** Visibility tier of a conversation entry, matching `thread_conversation.rs`. */
export type EntryVisibility = 'primary' | 'quiet' | 'hidden';

/** One entry of a thread's conversation (`thread_conversation.rs`). */
export type ConversationEntry = {
  entryId: string; kind: string; visibility?: EntryVisibility; at: string; summary: string; body?: string | null;
  by?: { memberId: string; name?: string | null } | null; to?: { memberId: string; name?: string | null }[];
  about?: { kind: string; id: string; title?: string; name?: string } | null; data?: Record<string, any>;
  /** On a comment or message: each agent that said it acted on it, oldest first (`pickups.rs`). */
  pickedUp?: Pickup[];
};
/** An agent said it acted on a comment or message: who acted, and for whom (`as`). */
export type Pickup = { entryId: string; agent: string; as: string; at: string; by?: { memberId: string; name?: string | null } | null };
/** What a message is about, shown as a pill above its bubble: a change, a proposal, or the message a reply answers. */
export type MessageAbout = { kind: 'change' | 'document' | 'message'; text: string; href: string | null; targetId: string | null; artifactId?: string | null };
export type ExchangeMessage = { id: string; author: string; authorId?: string; text: string; at: string; metadata: string | null; exchange: true; outgoing: boolean; mediaIds?: string[]; about?: MessageAbout; pickedUp?: Pickup[] };

export function entryVisibility(entry: Pick<ConversationEntry, 'kind' | 'visibility' | 'data'> | null | undefined): EntryVisibility;
export function timelineEvents(thread: (Pick<ThreadDetail, 'teamWork' | 'members' | 'records' | 'projectId' | 'title' | 'viewerId'> & { knowledgeProposals?: ThreadDetail['knowledgeProposals'] } & { origin?: ThreadDetail['origin']; localSessions?: unknown; conversation?: ConversationEntry[] }) | null | undefined): TimelineEvent[];
export function exchangeMessages(thread: { viewerId?: string; conversation?: ConversationEntry[] } | null | undefined): ExchangeMessage[];
/** The side panel id that opens a revision line on its changes, and back. */
export function revisionRecordId(entryId: string): string;
export function revisionEntryId(recordId: string | null | undefined): string | null;
/** The two versions a revision line compares, when it carries them. */
export function revisionVersions(entry: ConversationEntry | null | undefined): { documentId: string; revision: string; previousDocumentId: string | null; previousRevision: string | null } | null;
export function timelinePlacements(messages: { at?: string }[], events: TimelineEvent[]): { event: TimelineEvent; index: number }[];
export function eventTime(at: string, now?: Date): string;
export function timeSpan(from: string, to: string, now?: Date): string;
export function mergeJoins<M extends { author?: string; at?: string; metadata?: string | null }>(events: TimelineEvent[], messages: M[]): { events: TimelineEvent[]; messages: M[] };
export function openingMessage(thread: Pick<ThreadDetail, 'messages' | 'title'> | null | undefined): { id: string; text: string; restatesTitle: boolean } | null;
export function shownMessages<M extends { id?: string }>(thread: (Pick<ThreadDetail, 'messages' | 'title'> & { origin?: ThreadDetail['origin'] }) | null | undefined, messages: M[]): M[];
