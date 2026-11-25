import { splitFrontmatter } from "./markdown.mjs";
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
  const did = receipt.action === "accept" ? "Accepted this version as project guidance"
    : receipt.action === "retire" ? "Stopped using this version as project guidance" : "Rejected this proposal";
  return receipt.channel === "mcp-app" ? `${did} ${FROM_A_CARD}` : did;
}

const LABELS = { accepted: "Accepted guidance", proposed: "Proposal", historical: "Historical", reference: "Reference" };
/** The standings as Studio's Knowledge list filters and groups them, each with its label there. */
export const STANDING_GROUPS = [["accepted", "Accepted guidance"], ["proposed", "Proposals"], ["historical", "Historical"], ["reference", "Reference"]];
/** The standings the Knowledge list offers as filters. History is not a list status: an older
 * document opens from the current one's history panel and links. */
export const LIST_STANDINGS = STANDING_GROUPS.filter(([standing]) => standing !== "historical");
export function standingLabel(standing) {
  return LABELS[standing] || "Reference";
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

export function knowledgeListPath(project, filters, page = { offset: 0 }) {
  const params = new URLSearchParams();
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

const STANDING_WORDS = { accepted: "Accepted", proposed: "Proposed", historical: "Historical", reference: "Reference" };
/** A document's kind and standing as one small badge reads them, for example "Decision · Proposed". */
export function kindAndStanding(type, standing) {
  return `${knowledgeTypeLabel(type)} · ${STANDING_WORDS[standing] || "Reference"}`;
}

/** What Share says on a document: a proposal asks the person to review or decide it; anything
 * else only tells them. `name` is the person picked. */
export function shareWords(standing, name) {
  return standing === "proposed"
    ? { hint: "They are asked to review or decide.", done: `Asked ${name} to review.`, mark: "Asked" }
    : { hint: "They are told about it.", done: `Shared with ${name}.`, mark: "Shared" };
}

const STATUS_STANDING = { proposed: "proposed", accepted: "accepted", rejected: "historical", superseded: "historical", retired: "historical" };
/** A document's kind and standing from its own OKF frontmatter (`type`, `supabuild.status`), for a
 * view that has the file but not the knowledge read: no status reads as reference text. */
export function documentFacts(content) {
  const meta = Object.fromEntries(splitFrontmatter(content).meta);
  return { type: meta.type || null, standing: STATUS_STANDING[meta["supabuild.status"]] || "reference" };
}
