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
};
export type Summary = { id: string; path: string; revision: string; type?: string | null; title?: string | null; status?: string | null; standing: Standing; appliesTo?: string[]; snippet?: string; score?: number; term?: Term };
type Link = { rel: string; document: Summary };
export type HistoryEntry = { revision: string; path: string; actor: string; actorId?: string; at: string; status?: "proposed" | "accepted" | "rejected" | "superseded" | "retired" | null };
type Receipt = { id: string; action: "accept" | "reject" | "retire"; reviewedRevision: string; revision: string | null; rationale: string; actor: string; at: string; superseded: string[]; channel: "studio" | "mcp-app" | "system" | null };
export type DocumentView = {
  revision: string;
  head: string | null;
  canDecide: boolean;
  canEdit?: boolean;
  contributors?: { id: string; name: string }[];
  document: Summary & { content: string; rationale?: string | null };
  links: { outgoing: Link[]; backlinks: Link[]; unresolved: { rel: string; target: string }[] };
  history: HistoryEntry[];
  /** The history holds every version, so versions may be numbered. */
  historyComplete?: boolean;
  /** A pending version of this accepted document: accepting it makes it the current version. */
  pending?: { id: string; revision: string; content: string; rationale?: string | null };
  receipts: Receipt[];
};
