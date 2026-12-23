import type { ThreadDetail } from './thread-shapes';

type Base = { key: string; at: string | null; text?: string; system?: boolean; actor?: string | null; joined?: string; join?: boolean; result?: { title: string; content: string } };
export type TimelineEvent =
  | (Base & { kind: 'origin'; at: string; text: string; conversationId: string | null; opening: string | null })
  | (Base & { kind: 'person' | 'sandbox'; at: string; text: string; detail?: string | null; title?: string; entry?: string; quote?: string | null })
  | (Base & { kind: 'result'; at: string; text: string; details: string | null; checks: { command: string; passed: boolean }[]; repositories: { name: string; branch: string; commit: string; pullRequest: string | null }[] })
  | (Base & { kind: 'change'; id: string; at: string; since: string | null; text: string; status: string | null; state: string | null; change: string; description: string | null; href: string | null; raisedBy: string | null; branch: string | null; heads: string[]; results: ChangeResult[] })
  | (Base & { kind: 'knowledge'; at: string; text: string; change: string; artifactId: string | null; href: string | null; quiet?: boolean; detail?: string | null })
  | (Base & { kind: 'conversation'; at: string; text: string; entry: string; quote: string | null; detail: string | null; artifactId?: string | null; href?: string | null; overlaps?: { title: string; href: string | null }[] })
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
  /** On a help entry only: waiting, or the owner's answer (`help.rs`). */
  help?: HelpState;
};
/** An agent said it acted on a comment or message: who acted, and for whom (`as`); on a help entry, what came of it. */
export type Pickup = { entryId: string; agent: string; as: string; at: string; by?: { memberId: string; name?: string | null } | null; outcome?: HelpOutcome; note?: string | null };
/** What the thread's owner did with a help entry. */
export type HelpOutcome = 'used' | 'handed-on' | 'declined';
/** A help entry's state: waiting for the owner, or their answer with its one-line note. */
export type HelpState = { state: 'waiting' } | { state: HelpOutcome; note?: string | null; by?: string; at?: string };
/** What a message is about, shown as a pill above its bubble: a change, a proposal, or the message a reply answers. */
export type MessageAbout = { kind: 'change' | 'document' | 'message'; text: string; href: string | null; targetId: string | null; artifactId?: string | null };
export type ExchangeMessage = { id: string; author: string; authorId?: string; text: string; at: string; metadata: string | null; exchange: true; outgoing: boolean; mediaIds?: string[]; about?: MessageAbout; pickedUp?: Pickup[]; help?: HelpState; claim?: string; milestone?: string };

export function entryVisibility(entry: Pick<ConversationEntry, 'kind' | 'visibility' | 'data'> | null | undefined): EntryVisibility;
export function timelineEvents(thread: (Pick<ThreadDetail, 'teamWork' | 'members' | 'records' | 'projectId' | 'title' | 'viewerId'> & { knowledgeProposals?: ThreadDetail['knowledgeProposals'] } & { origin?: ThreadDetail['origin']; localSessions?: unknown; conversation?: ConversationEntry[] }) | null | undefined): TimelineEvent[];
/** The timeline's last line when it is a sandbox start with nothing after it, else null. */
export function trailingSandboxStart(placements: { index: number; event: TimelineEvent }[], messageCount: number): string | null;
export function exchangeMessages(thread: { viewerId?: string; conversation?: ConversationEntry[] } | null | undefined): ExchangeMessage[];
/** The side panel id that opens a revision line on its changes, and back. */
export function revisionRecordId(entryId: string): string;
export function revisionEntryId(recordId: string | null | undefined): string | null;
/** The two versions a revision line compares, when it carries them. */
export function revisionVersions(entry: ConversationEntry | null | undefined): { documentId: string; revision: string; previousDocumentId: string | null; previousRevision: string | null } | null;
export function timelinePlacements(messages: { at?: string }[], events: TimelineEvent[]): { event: TimelineEvent; index: number }[];
export function eventTime(at: string, now?: Date, locale?: string): string;
export function timeSpan(from: string, to: string, now?: Date): string;
export function mergeJoins<M extends { author?: string; at?: string; metadata?: string | null }>(events: TimelineEvent[], messages: M[]): { events: TimelineEvent[]; messages: M[] };
export function openingMessage(thread: Pick<ThreadDetail, 'messages' | 'title'> | null | undefined): { id: string; text: string; restatesTitle: boolean } | null;
export function shownMessages<M extends { id?: string }>(thread: (Pick<ThreadDetail, 'messages' | 'title'> & { origin?: ThreadDetail['origin'] }) | null | undefined, messages: M[]): M[];

/** One item of a thread's list of remaining work: who claimed it and the change raised for it. */
export type RemainingItem = { item: number; text: string; claimedBy: string | null; change: { id: string; title: string | null; state: string | null } | null };
/** The thread read's `moreComing` (`remaining.rs`): present only when its "more coming" line is a list. */
export type MoreComing = { line?: string; items?: { item: number; text: string; claimedBy?: { memberId: string; name?: string | null } | null; change?: { id: string; title?: string | null; state?: string | null } | null }[] };
/** The thread's list of remaining work; empty on a thread without a list. */
export function remainingWork(thread: { moreComing?: MoreComing } | null | undefined): RemainingItem[];

/** How many help entries on the thread wait for the owner's answer; 0 on a thread nobody helped. */
export function helpWaiting(thread: { conversation?: ConversationEntry[] } | null | undefined): number;

/** A hold placed from the thread and in force now: what it holds, its backstop expiry and who placed it. */
export type ActiveHold = { holdId: string; holds: string; expiresAt: string; by: string | null };
/** One hold in force on the thread read (`thread_holds.rs`, contracts/v1/release-hold.schema.json plus its state). */
export type ThreadHold = { hold_id: string; holds?: string; state: string; expires_at: string; holder?: { member_id: string; name?: string | null } };
/** The holds placed from this thread that are in force, from the thread read's `holds`. */
export function activeHolds(thread: { holds?: ThreadHold[] } | null | undefined): ActiveHold[];
