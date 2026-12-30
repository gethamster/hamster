import type { KnowledgeProposal, LocalSession, ThreadDetail } from './thread-shapes';
import type { KnowledgeKind } from './knowledge-kind.mjs';

/** The dot beside a state (`StatusPill`'s tone). */
export type ArtifactTone = 'waiting' | 'done' | 'attention' | 'ended';

export type KnowledgeStanding = 'proposed' | 'accepted' | 'rejected' | 'superseded' | 'retired' | 'reference';

export const STANDING_TONES: Record<string, ArtifactTone>;

export type ChangeOrigin =
  | { from: 'sandbox'; branch: null; raisedBy: null; words: string }
  | { from: 'branch'; branch: string; raisedBy: string | null; words: string };

export type KnowledgeArtifact = {
  kind: 'knowledge'; key: string; title: string; path: string | null;
  /** What kind of knowledge it is, and "<Kind> · <path>" for its row. */
  type: KnowledgeKind; meta: string; standing: KnowledgeStanding; label: string; tone: ArtifactTone | null;
  /** Opens in the thread's document view; null for a proposal no artifact shows. */
  artifactId: string | null;
  /** The Knowledge page at the proposed revision, for a proposal. */
  href: string | null;
  proposal: KnowledgeProposal | null;
};
export type ChangeArtifact = { kind: 'change'; key: string; title: string; description: string | null; meta: string; state: string; label: string; tone: ArtifactTone | null;
  /** Still waiting for a person or a merge; a settled change (merged, rejected, closed) is not. */
  open: boolean; origin: ChangeOrigin; href: string };
export type SandboxArtifact = { kind: 'sandbox'; key: string; title: string; status: string | null; /** "Large, with Docker": the sandbox's size and Docker state. */ shape: string | null; summary: string | null; report: string | null; href: string | null; linkLabel: string | null };
export type ThreadArtifact = KnowledgeArtifact | SandboxArtifact;

export function changeOrigin(change: { sourceBranch?: string | null; branch?: string | null; raisedBy?: string | null; requestedBy?: string | null }): ChangeOrigin;
export function threadArtifacts(thread: Pick<ThreadDetail, 'id' | 'projectId' | 'records' | 'knowledgeProposals' | 'teamWork'> & { title?: string }): ThreadArtifact[];
export function threadChanges(thread: Pick<ThreadDetail, 'projectId' | 'teamWork'> & { title?: string }): ChangeArtifact[];
export function roleWords(role: string): string;
export function involvedPeople(thread: Pick<ThreadDetail, 'members'> & { localSessions?: LocalSession[] | unknown }): { id: string; name: string; detail: string }[];
