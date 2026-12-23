import type { ThreadDetail } from './thread-shapes';
import type { ThreadMilestone } from './thread-milestones.mjs';
import type { MediaTileImage, ThreadMedia } from './media-card.mjs';
import type { MessageAbout } from './thread-timeline.mjs';

export interface ThreadContextSummary {
  summary: string | null;
  projectName: string | null;
  starter: string | null;
  originLabel: string | null;
  updatedAt: string | null;
}

export type WhereWereAtTone = 'done' | 'ended' | 'wait' | 'open' | 'working';

export interface WhereWereAtSummary {
  tone: WhereWereAtTone;
  sentence: string;
}

export interface SingleVisualAid {
  mode: 'single';
  label: string;
  badge: string;
  caption: string;
  tile: MediaTileImage;
  at: string | null;
}

export type AsBuiltScenarioKind = 'before_after' | 'single' | 'video';

export interface AsBuiltScenarioVariant {
  id: string;
  caption: string;
  beforeCaption: string | null;
  afterCaption: string | null;
  hasDistinctCaptions: boolean;
  before?: MediaTileImage;
  after?: MediaTileImage;
  tile?: MediaTileImage;
  at: string | null;
  orientation: 'landscape' | 'portrait' | 'unknown';
  theme: 'light' | 'dark' | null;
  headSha: string | null;
}

export interface AsBuiltScenario {
  id: string;
  scenarioKey: string;
  label: string;
  kind: AsBuiltScenarioKind;
  viewport: 'desktop' | 'mobile' | 'unknown';
  orientation: 'landscape' | 'portrait' | 'unknown';
  theme: 'light' | 'dark' | null;
  at: string | null;
  caption: string;
  beforeCaption: string | null;
  afterCaption: string | null;
  hasDistinctCaptions: boolean;
  before?: MediaTileImage;
  after?: MediaTileImage;
  tile?: MediaTileImage;
  variants?: {
    light?: AsBuiltScenarioVariant;
    dark?: AsBuiltScenarioVariant;
  };
}

export interface AsBuiltTargetChange {
  id: string;
  state: string;
  isActive: boolean;
  isMerged: boolean;
  title: string | null;
  branch: string | null;
  headSha: string | null;
}

export interface AsBuiltGalleryAid {
  mode: 'gallery';
  label: string;
  badge: string;
  targetChange: AsBuiltTargetChange | null;
  hasNewerActiveChangeWithoutMedia: boolean;
  capturedAtSha: string | null;
  branchHeadSha: string | null;
  isStale: boolean;
  earlierMediaCount: number;
  scenarios: AsBuiltScenario[];
  at: string | null;
}

export type VisualAid = SingleVisualAid | AsBuiltGalleryAid;

export interface ThreadVisualAids {
  proposed: SingleVisualAid | null;
  asBuilt: AsBuiltGalleryAid | null;
  totalMediaCount: number;
}

export interface DeriveVisualAidsOptions {
  theme?: 'light' | 'dark' | null;
}

export type BeforeAfterViewMode = 'side-by-side' | 'stacked' | 'split';

export interface ImageDimensions {
  width?: number | null;
  height?: number | null;
}

export function canSplitBeforeAfterPair(
  beforeDims: ImageDimensions | null | undefined,
  afterDims: ImageDimensions | null | undefined,
): boolean;
export function defaultBeforeAfterMode(
  beforeDims: ImageDimensions | null | undefined,
  afterDims: ImageDimensions | null | undefined,
): 'side-by-side' | 'stacked';
export function resolveBeforeAfterMode(
  currentMode: BeforeAfterViewMode | string | null | undefined,
  beforeDims: ImageDimensions | null | undefined,
  afterDims: ImageDimensions | null | undefined,
): BeforeAfterViewMode;

export function isExcludedVisualArtifact(item: Partial<ThreadMedia> | null | undefined): boolean;
export function deriveThreadContext(
  thread: Partial<ThreadDetail> | null | undefined,
  projects?: { id: string; name: string }[] | null,
): ThreadContextSummary;
export function deriveWhereWereAt(
  thread: Partial<ThreadDetail> | null | undefined,
  milestones?: ThreadMilestone[] | null,
): WhereWereAtSummary;
export function deriveVisualAids(
  thread: Partial<ThreadDetail> | null | undefined,
  options?: DeriveVisualAidsOptions,
): ThreadVisualAids;
export interface HumanComment {
  id: string;
  author: string;
  authorId: string | null;
  text: string;
  at: string | null;
  about: MessageAbout | null;
  outgoing: boolean;
  tiles: MediaTileImage[];
}

export function deriveMilestoneArtifacts(
  thread: Partial<ThreadDetail> | null | undefined,
  milestones?: ThreadMilestone[] | null,
): Record<string, MediaTileImage[]>;
export function deriveHumanComments(thread: Partial<ThreadDetail> | null | undefined): HumanComment[];
