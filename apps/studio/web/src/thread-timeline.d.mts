import type { ThreadDetail } from './thread-shapes';

type Base = { key: string; at: string | null; text?: string };
export type TimelineEvent =
  | (Base & { kind: 'origin'; at: string; text: string; conversationId: string | null })
  | (Base & { kind: 'person' | 'sandbox'; at: string; text: string; detail?: string | null; title?: string })
  | (Base & { kind: 'result'; at: string; text: string; details: string | null; checks: { command: string; passed: boolean }[]; repositories: { name: string; branch: string; commit: string; pullRequest: string | null }[] })
  | (Base & { kind: 'change'; at: string; text: string; change: string; href: string | null })
  | (Base & { kind: 'knowledge'; at: string; text: string; change: string; artifactId: string | null; href: string | null })
  | (Base & { kind: 'question'; question: string; answer: string | null; answeredBy?: string; waitingFor?: string | null });

export function timelineEvents(thread: (Pick<ThreadDetail, 'teamWork' | 'members' | 'records' | 'projectId' | 'title'> & { knowledgeProposals?: ThreadDetail['knowledgeProposals'] } & { origin?: ThreadDetail['origin']; localSessions?: unknown }) | null | undefined): TimelineEvent[];
export function timelinePlacements(messages: { at?: string }[], events: TimelineEvent[]): { event: TimelineEvent; index: number }[];
export function eventTime(at: string, now?: Date): string;
