import type { ExchangeMessage, TimelineEvent } from './thread-timeline.mjs';
import type { MediaCardModel } from './media-card.mjs';

/** An item the card may draw: its id, its inline image data (`src`) and a video's member link (`video`). */
type InlineMedia = { id: string; src: string; video: string };

export function cardThread(read: unknown): {
  id: string; title: string; teamWork: Record<string, unknown>; conversation: unknown[]; localSessions: unknown[];
  origin: { at?: string; by?: string | null; conversationId: null } | null; media: unknown[]; members: { id: string; name: string }[];
  records: { artifacts: []; prototypes: []; releases: []; approvals: [] }; knowledgeProposals: [];
};

export type CardTimeline = {
  earlier: boolean;
  messages: (ExchangeMessage & { media: MediaCardModel | null })[];
  events: { event: TimelineEvent; index: number }[];
  media: { index: number; at: string; card: MediaCardModel }[];
};

export function cardTimeline(read: unknown, inline: readonly InlineMedia[]): CardTimeline;

export function cardStatus(read: unknown, now?: number): { animate: boolean; label: string };
