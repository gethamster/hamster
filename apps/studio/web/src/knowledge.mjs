import { EMPHASIS_MARKS, readOutsideCode, splitFrontmatter } from "./markdown.mjs";
import { threadUrl } from "./navigation.mjs";
// Hash routes for the Knowledge page: #knowledge&project=<id>&doc=<id>[&version=<revision>].
// A document always opens on its current version. `version` opens its version history at that
// version; an old link's `revision` is ignored and only noted (`pinned`).
const UUID = /^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$/i;

export function isKnowledgeHash(hash) {
  return new URLSearchParams(String(hash || "").replace(/^#/, "")).has("knowledge");
}

export function knowledgeRoute(hash) {
  const params = new URLSearchParams(String(hash || "").replace(/^#/, ""));
  const id = (key) => {
    const value = params.get(key);
    return value && UUID.test(value) ? value : null;
  };
  return { project: id("project"), doc: id("doc"), version: id("version"), pinned: !!id("revision") };
}

export function knowledgeHash({ project, doc, version, filters } = {}) {
  const params = new URLSearchParams();
  params.set("knowledge", "");
  if (project) params.set("project", project);
  if (doc) params.set("doc", doc);
  if (version) params.set("version", version);
  if (filters?.query) params.set("q", filters.query);
  if (filters?.standings?.length) params.set("standing", [...new Set(filters.standings)].sort().join(","));
  if (filters?.types?.length) params.set("type", [...new Set(filters.types)].sort().join(","));
  if (filters?.includeSystem) params.set("system", "true");
  return params.toString().replace("knowledge=", "knowledge");
}

/** The channel a decision made on a card in chat names, in Studio's Activity and the card's own. */
export const FROM_A_CARD = "from a card in chat";

/** What a person's decision on a document did, in Studio's Activity words, which the decision card's Activity shares. */
export function receiptSentence(receipt) {
  const did = receipt.action === "accept" ? "Accepted this version" : receipt.action === "retire" ? "Archived this version" : "Rejected this version";
  return receipt.channel === "mcp-app" ? `${did} ${FROM_A_CARD}` : did;
}

/** The status and standing a confirmed decision leaves a document in, from the action the server recorded: Reject on
 * accepted guidance is recorded as `retire` (acceptance.rs `Outcome::of`). */
export function decidedFacts(action) {
  if (action === "accept") return { status: "accepted", standing: "accepted" };
  return { status: action === "retire" ? "retired" : "rejected", standing: "historical" };
}

/** The one set of status words every Knowledge surface shows: a document's recorded status, and its standing. A
 * historical standing alone, without the status that ended it, reads "No longer in force". */
const STATUS_WORDS = { proposed: "Proposed", accepted: "Accepted", rejected: "Rejected", superseded: "Superseded", retired: "Archived" };
const STANDING_WORDS = { accepted: "Accepted", proposed: "Proposed", historical: "No longer in force", reference: "Reference" };
const ENDED = ["rejected", "superseded", "retired"];
/** The standings as Studio's Knowledge list filters and groups them, each with its label there. */
export const STANDING_GROUPS = Object.entries(STANDING_WORDS);
/** Historical versions are reached through each current document, not the library status filter. */
export const LIST_STANDINGS = STANDING_GROUPS.filter(([standing]) => standing !== "historical");
/** A document's status word: what ended a historical document when its `status` says so, else its standing's. */
export function standingLabel(standing, status) {
  if (standing === "historical" && ENDED.includes(status)) return STATUS_WORDS[status];
  return STANDING_WORDS[standing] || "Reference";
}
/** A recorded lifecycle status (a version's, or a thread artifact's) in the same words. */
export function statusLabel(status) {
  return STATUS_WORDS[status] || "Reference";
}

/** Browsing preferences are independent of the document/revision route. */
export function knowledgeFilters(hash) {
  const params = new URLSearchParams(String(hash || "").replace(/^#/, ""));
  return {
    query: params.get("q") || "",
    standings: (params.get("standing") || "").split(",").filter(value => LIST_STANDINGS.some(([standing]) => standing === value)),
    types: (params.get("type") || "").split(",").filter(Boolean),
    includeSystem: params.get("system") === "true",
  };
}

export function knowledgeListPath(project, filters, page = { offset: 0 }, sort = "title") {
  const params = new URLSearchParams();
  if (sort === "updated") params.set("sort", "updated");
  const query = filters.query.trim();
  if (query) params.set("q", query);
  if (filters.standings.length) params.set("standing", [...new Set(filters.standings)].sort().join(","));
  if (filters.types.length) params.set("type", [...new Set(filters.types)].sort().join(","));
  if (filters.includeSystem) params.set("includeSystem", "true");
  if (page.offset) params.set("offset", String(page.offset));
  if (page.revision) params.set("revision", page.revision);
  return `/api/v1/projects/${encodeURIComponent(project)}/knowledge/${query ? "search" : "documents"}${params.size ? `?${params}` : ""}`;
}

export function knowledgeTypeLabel(type) {
  if (!type) return "Document";
  if (type.toLowerCase() === "term") return "Vocabulary";
  return type.charAt(0).toUpperCase() + type.slice(1);
}

/** "you and Ben Okafor": the people a proposal waits on, the viewer as "you" and first; null for nobody. */
export function waitingOnNames(members, viewerId) {
  const names = (members ?? []).map(member => viewerId && member?.memberId === viewerId ? "you" : member?.name).filter(Boolean)
    .sort((a, b) => Number(b === "you") - Number(a === "you"));
  if (!names.length) return null;
  return names.length === 1 ? names[0] : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;
}

/** The threads a document came from, for its "From thread" line: each `{threadId, title, href,
 * note}`, in the order the server lists them (proposed, revised, brought). `note` says how a
 * thread contributed when it did not propose it ("revised", "brought in"). */
export function documentThreads(threads) {
  const notes = { revised: "revised", brought: "brought in" };
  return (threads ?? []).filter(thread => thread?.threadId).map(thread => ({
    threadId: thread.threadId,
    title: thread.title || "Untitled thread",
    href: threadUrl({ thread: thread.threadId }),
    note: notes[thread.role] ?? null,
  }));
}

/** What Share says on a document: a proposal asks the person to review or decide it; anything
 * else only tells them. `name` is the person picked. */
export function shareWords(standing, name) {
  return standing === "proposed"
    ? { hint: "They are asked to review or decide.", done: `Asked ${name} to review.`, mark: "Asked" }
    : { hint: "", done: `Shared with ${name}.`, mark: "Shared" };
}

const STATUS_STANDING = { proposed: "proposed", accepted: "accepted", rejected: "historical", superseded: "historical", retired: "historical" };
/** A document's kind and standing from its own OKF frontmatter (`type`, `supabuild.status`), for a
 * view that has the file but not the knowledge read: no status reads as reference text. */
export function documentFacts(content) {
  const meta = Object.fromEntries(splitFrontmatter(content).meta);
  return { type: meta.type || null, standing: STATUS_STANDING[meta["supabuild.status"]] || "reference" };
}

/** A snippet as one plain line: links, emphasis, code ticks and heading or quote marks drop out; code reads as written. */
export function plainExcerpt(text) {
  return readOutsideCode(String(text || ""), prose => prose
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(EMPHASIS_MARKS, "")
    .replace(/^\s*(?:#{1,6}|>)+\s*/gm, ""))
    .replace(/\s+/g, " ")
    .trim();
}

/** The display choices the menu offers; anything else falls back to the default. */
/** How rows can group, as the Threads page offers its own: None or Type. */
export const KNOWLEDGE_GROUPS = ["None", "Type"];
export const DISPLAY_DEFAULTS = { sort: "updated", group: "None", excerpts: true };
export function normalizeDisplay(raw) {
  const value = raw && typeof raw === "object" ? raw : {};
  return {
    sort: value.sort === "title" ? "title" : DISPLAY_DEFAULTS.sort,
    // `groupByType` is the earlier on/off form of the same choice.
    group: KNOWLEDGE_GROUPS.includes(value.group) ? value.group : value.groupByType === true ? "Type" : DISPLAY_DEFAULTS.group,
    excerpts: typeof value.excerpts === "boolean" ? value.excerpts : DISPLAY_DEFAULTS.excerpts,
  };
}

/** The document `step` rows from `current` in the order shown (1 next, -1 previous), clamped at the ends;
 * with none open, the first for next and the last for previous. */
export function neighborDocument(ids, current, step) {
  if (!ids.length) return null;
  const at = ids.indexOf(current);
  if (at < 0) return step > 0 ? ids[0] : ids[ids.length - 1];
  return ids[Math.min(ids.length - 1, Math.max(0, at + step))];
}

/** Rows in the order shown: with `groupByType`, grouped by type label (A to Z), keeping each group's order. */
export function listedDocuments(items, groupByType) {
  if (!groupByType) return [{ label: null, items }];
  const groups = new Map();
  for (const item of items) {
    const label = knowledgeTypeLabel(item.type);
    groups.set(label, [...(groups.get(label) ?? []), item]);
  }
  return [...groups].sort(([a], [b]) => a.localeCompare(b)).map(([label, grouped]) => ({ label, items: grouped }));
}

/**
 * What a pending version changes, as short lines for the "Changes proposed" panel: the title as
 * before → after, then the changed sections, then lines added and removed. `changes` is the
 * server's comparison (`what_changed`): `titleBefore`/`titleAfter` only when the title changed.
 */
export function pendingChangeLines(changes) {
  if (!changes) return [];
  const lines = [];
  if (changes.titleAfter != null && changes.titleBefore !== changes.titleAfter) {
    lines.push(`Title: “${changes.titleBefore ?? ""}” → “${changes.titleAfter}”`);
  }
  const sections = (changes.sections ?? []).filter(section => section !== "title");
  if (sections.length) lines.push(`Sections changed: ${sections.join(", ")}`);
  const added = changes.linesAdded ?? 0, removed = changes.linesRemoved ?? 0;
  if (added || removed) lines.push(`${added} ${added === 1 ? "line" : "lines"} added, ${removed} removed`);
  return lines;
}

/**
 * A reason split into the amendments an older rationale ran together ("Amended: …" paragraphs),
 * so each shows as its own item. A paragraph that starts no amendment belongs to the one before.
 */
export function reasonItems(reason) {
  const items = [];
  for (const paragraph of String(reason ?? "").split(/\n{2,}/).map(part => part.trim()).filter(Boolean)) {
    const amended = paragraph.match(/^Amended:\s*([\s\S]*)$/);
    if (amended || !items.length) items.push(amended ? amended[1].trim() : paragraph);
    else items[items.length - 1] += `\n\n${paragraph}`;
  }
  return items;
}

export const KNOWLEDGE_LIST_STALE_TIME_MS = 30_000;
export const KNOWLEDGE_DOCUMENT_STALE_TIME_MS = 60_000;
