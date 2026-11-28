import type { ConversationEntry } from './thread-timeline.mjs';

/** One revision inside a run, with the two versions it compares. */
export type RevisionStep = {
  entryId: string; at: string; from: number | null; to: number | null; changed: string | null;
  documentId: string | null; revision: string | null; previousDocumentId: string | null; previousRevision: string | null;
};
/** A conversation entry; a run of revisions also lists the revisions it covers. */
export type RunEntry = ConversationEntry & { since?: string; entryIds?: string[]; revisions?: RevisionStep[] };

export const REVISION_GAP_MS: number;
export function changedLine(added: number, removed: number, sections: string[]): string;
/** The conversation, oldest first, with each run of two or more revisions as one entry. */
export function revisionRuns(conversation: ConversationEntry[] | null | undefined): RunEntry[];
