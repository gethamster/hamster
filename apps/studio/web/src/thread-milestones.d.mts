import type { ThreadDetail } from './thread-shapes';
import type { TimelineEvent } from './thread-timeline.mjs';
import type { MediaCardModel, ThreadMedia } from './media-card.mjs';

export type MilestoneKind =
  | 'proposed_ux'
  | 'as_built_ux'
  | 'change'
  | 'review'
  | 'decision'
  | 'question';

export type MilestoneStatus = 'done' | 'wait' | 'open';

export type MilestoneTarget =
  | { type: 'message'; id: string; at?: string | null }
  | { type: 'media'; mediaId: string; cardKey?: string; at?: string | null }
  | { type: 'change'; id: string; href: string | null; at?: string | null }
  | { type: 'artifact'; artifactId: string; at?: string | null }
  | { type: 'question'; key: string; at?: string | null };

export interface ThreadMilestone {
  key: string;
  kind: MilestoneKind;
  stageLabel: string;
  waitsForChecks?: boolean;
  isHold?: boolean;
  title: string;
  meta: string;
  status: MilestoneStatus;
  at: string | null;
  target: MilestoneTarget;
}

export interface ActivityItem {
  key: string;
  at: string | null;
  title: string;
  meta: string;
  kind: string;
  status: MilestoneStatus | null;
  milestone: boolean;
  target: MilestoneTarget;
}

export interface MessageMilestoneBadge {
  kind: MilestoneKind;
  label: string;
  status: MilestoneStatus;
}

export const AS_BUILT_EXCLUSION_RE: RegExp;
export const MILESTONE_STAGE_LABELS: Record<MilestoneKind, string>;
export const MILESTONE_BADGE_LABELS: Record<MilestoneKind, string>;

export function explicitMilestoneKind(value: unknown): MilestoneKind | null;
export function isExcludedVisualArtifact(item: Partial<ThreadMedia> | null | undefined): boolean;
export function classifyMediaMilestone(item: Partial<ThreadMedia> | null | undefined): 'proposed_ux' | 'as_built_ux' | null;
export function classifyCommentMilestone(entry: Record<string, any> | null | undefined, mediaById?: Map<string, ThreadMedia>): MilestoneKind | null;
export function threadMilestones(thread: Partial<ThreadDetail> | null | undefined): ThreadMilestone[];
export function milestoneActionLabel(item: Pick<ThreadMilestone, 'kind' | 'status' | 'waitsForChecks' | 'isHold'>): 'Open' | 'Review' | 'Answer' | 'View';
export function summaryMilestones(milestones: ThreadMilestone[] | null | undefined, limit?: number): { visible: ThreadMilestone[]; overflow: ThreadMilestone[] };
export function messageMilestone(message: { text?: string; mediaIds?: string[]; about?: { kind?: string }; milestone?: string | null } | null | undefined, thread?: Partial<ThreadDetail> | null): MessageMilestoneBadge | null;
export function isKeyTimelineEvent(event: TimelineEvent | null | undefined): boolean;
export function isKeyMediaCard(card: MediaCardModel | null | undefined, mediaById?: Map<string, ThreadMedia>): boolean;
export function resolveMilestoneMessageIndex(target: MilestoneTarget | null | undefined, displayedMessages: { id?: string; at?: string; mediaIds?: string[] }[] | null | undefined): number;
export function activityItems(thread: Partial<ThreadDetail> | null | undefined): ActivityItem[];
