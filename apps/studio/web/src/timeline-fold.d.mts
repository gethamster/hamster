import type { TimelineEvent } from './thread-timeline.mjs';

export const FOLD_AT: number;
export type Fold<E> = { key: string; entries: E[]; summary: string };
export function foldRuns<E extends { event?: TimelineEvent; at?: string | null }>(entries: E[], min?: number, locale?: string): ({ entry: E; fold?: undefined } | { fold: Fold<E>; entry?: undefined })[];
export function foldSummary(events: TimelineEvent[], now?: Date, locale?: string): string;
