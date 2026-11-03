import type { Standing } from "./knowledge.mjs";

export type Summary = { id: string; path: string; revision: string; type?: string | null; title?: string | null; status?: string | null; standing: Standing; appliesTo?: string[]; snippet?: string; score?: number };
type Link = { rel: string; document: Summary };
type HistoryEntry = { revision: string; path: string; actor: string; at: string };
type Receipt = { id: string; action: "accept" | "reject" | "retire"; reviewedRevision: string; revision: string | null; rationale: string; actor: string; at: string; superseded: string[] };
export type DocumentView = {
  revision: string;
  head: string | null;
  canDecide: boolean;
  document: Summary & { content: string; rationale?: string | null };
  links: { outgoing: Link[]; backlinks: Link[]; unresolved: { rel: string; target: string }[] };
  history: HistoryEntry[];
  receipts: Receipt[];
};

