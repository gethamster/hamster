import type { TeamWorkStatus } from './thread-shapes';

export function shortenIds(text: string | null | undefined): string;
export function paragraphs(text: string | null | undefined): string;
export function sandboxStatus(work: TeamWorkStatus | null | undefined): string | null;
export function sandboxSummary(work: TeamWorkStatus | null | undefined): { summary: string | null; report: string | null };
