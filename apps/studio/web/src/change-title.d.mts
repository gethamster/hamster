import type { ChangeOrigin } from './thread-artifacts.mjs';
import type { TeamWorkStatus } from './thread-shapes';

type Change = { repository?: string; subject?: string | null; sourceBranch?: string | null; branch?: string | null; raisedBy?: string | null; requestedBy?: string | null };
export function subjectTitle(subject: string | null | undefined): string;
export function branchTitle(branch: string | null | undefined): string;
export function changeOrigin(change: Change): ChangeOrigin;
export function changeTitle(change: Change, work: TeamWorkStatus | null | undefined, threadTitle?: string): string;
export function changeMeta(change: Change): string;
export function plainLines(markdown: string | null | undefined): string;
export function plainText(markdown: string | null | undefined): string;
export function changeDescription(change: { description?: string | null } | null | undefined): string | null;
export function releaseTitle(change: { title?: string | null; threadTitle?: string | null } | null | undefined): { title: string; thread: string | null };
