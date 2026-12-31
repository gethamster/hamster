import type { LessonMeasure } from "./lesson-measure.mjs";
import type { PendingChanges } from "./knowledge.mjs";
import type { Standing } from "./knowledge.mjs";

/** A vocabulary term's names and meaning (`type: term`). */
export type Term = {
  origin: "seed" | "learned" | "human";
  preferred: string;
  aliases: string[];
  avoid: { name: string; reason: string }[];
  definition: string;
  identity?: string | null;
  states: string[];
  represents: string[];
  /** Context about other terms, never rules. A term of another project has no name here. */
  relations?: TermRelation[];
  /** How to write about the concept, written by a person. */
  instruction?: string | null;
};
export type TermRelation = { rel: "kind_of" | "part_of" | "same_as_in"; says?: string; termId?: string; term?: string; preferred?: string; project?: string };
export type Summary = { id: string; updatedAt?: string | null; path: string; revision: string; type?: string | null; title?: string | null; status?: string | null; standing: Standing; appliesTo?: string[]; snippet?: string; score?: number; term?: Term;
  /** A proposal's links that do not open, said before a person accepts it. */ linkWarning?: string };
type Link = { rel: string; document: Summary };
export type HistoryEntry = { maintenance?: boolean; revision: string; path: string; actor: string; actorId?: string; at: string; status?: "proposed" | "accepted" | "rejected" | "superseded" | "retired" | null;
  /** Why this version changed: its change note, on the version that wrote it. */ reason?: string | null };
type Receipt = { id: string; action: "accept" | "reject" | "retire"; reviewedRevision: string; revision: string | null; rationale: string; actor: string; actorId?: string; at: string; superseded: string[]; channel: "studio" | "mcp-app" | "system" | null };
export type BuildChoices = { threadId: string; local: boolean };
export type BuildRequest = { threadId: string; destination: "cloud" | "local" };
export type DocumentView = {
  build?: BuildChoices | null;
  revision: string;
  head: string | null;
  canDecide: boolean;
  canEdit?: boolean;
  contributors?: { id: string; name: string }[];
  document: Summary & { successor?: Summary & { content?: string }; content: string; rationale?: string | null };
  links: { outgoing: Link[]; backlinks: Link[]; unresolved: { rel: string; target: string }[] };
  history: HistoryEntry[];
  /** The history holds every version, so versions may be numbered. */
  historyComplete?: boolean;
  /** A pending version of this accepted document: accepting it makes it the current version. */
  pending?: {
    id: string; revision: string; content: string; rationale?: string | null; linkWarning?: string | null;
    /** What it changes against the accepted text: title before and after, sections, lines. */ changes?: PendingChanges | null;
    /** Why: its change note, or what an older one's rationale added. */ reason?: string | null;
    /** Who published its current text. */ proposedBy?: { actor: string; actorId?: string | null; at?: string | null } | null;
  };
  receipts: Receipt[];
  discussion?: { entryId: string; kind: string; at: string; body: string | null;
    by?: { name?: string | null } | null; data?: { evidence?: string } | null }[];
  /** Who published a proposal's current content, when that can be told. */
  proposedBy?: { actor: string; actorId?: string | null; at?: string | null } | null;
  /** Who a proposal waits on: its named deciders and the people asked to review it. */
  waitingOn?: { members: { memberId: string; name: string }[] };
  /** Who the document was shared with, newest share per person; `review` when they were asked to review a proposal. */
  sharedWith?: SharedWith[];
  /** The threads that contributed the document and that the viewer can read: where it was proposed, revised or brought in. */
  threads?: DocumentThread[];
  /** The thread this document belongs to, when attached to one the viewer can read. */
  thread?: { id: string; title: string } | null;
  /** Verified obligations on recent changes the viewer can read. */
  contractUses?: {
    title: string; obligation: string; revision?: string | null; documentRevision?: string; url: string;
    status: "failed" | "fixing" | "needs_evidence" | "not_run" | "running" | "passed";
  }[];
  /** A lesson's counts: threads served, opened and cited, how that work ended, and why it is worth a look. */
  measure?: LessonMeasure;
};
export type DocumentThread = { threadId: string; title: string; studioUrl?: string; role: "proposed" | "revised" | "brought" };
export type SharedWith = { memberId: string; name: string | null; review: boolean; at: string };
