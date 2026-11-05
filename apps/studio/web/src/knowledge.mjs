// Hash routes for the Knowledge page: #knowledge&project=<id>&doc=<id>&revision=<id>.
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
  return { project: id("project"), doc: id("doc"), revision: id("revision") };
}

export function knowledgeHash({ project, doc, revision } = {}) {
  const params = new URLSearchParams();
  params.set("knowledge", "");
  if (project) params.set("project", project);
  if (doc) params.set("doc", doc);
  if (revision) params.set("revision", revision);
  return params.toString().replace("knowledge=", "knowledge");
}

/** "accepted" → "Accepted". */
export function capitalize(text) {
  return text.replace(/^./, letter => letter.toUpperCase());
}

// A person's decision on a document, in one vocabulary that matches its pill (Accepted guidance, Rejected, Retired).
// Studio's Activity list, the decision card's sentence and its fullscreen Activity all take their words from here.
const RECEIPT_VERBS = { accept: "accepted", reject: "rejected", retire: "retired" };
const RECEIPT_CHANNELS = { studio: "in Studio", "mcp-app": "from a card in chat" };

/** What the person did: "accepted", "rejected" or "retired". */
export function receiptVerb(action) {
  return RECEIPT_VERBS[action] ?? "decided";
}

/** Where they did it: "in Studio", "from a card in chat", or "" when the channel is unknown or the system's. */
export function receiptChannel(channel) {
  return RECEIPT_CHANNELS[channel] ?? "";
}

/** An Activity entry after the person's name: "Accepted this version in Studio". */
export function receiptSentence(receipt) {
  const verb = receiptVerb(receipt.action);
  const channel = receiptChannel(receipt.channel);
  return `${capitalize(verb)} this version${channel ? ` ${channel}` : ""}`;
}

const LABELS = { accepted: "Accepted guidance", proposed: "Proposal", historical: "Historical", reference: "Reference" };
export function standingLabel(standing) {
  return LABELS[standing] || "Reference";
}

// Typed relations in the order a card shows them (what replaced or was replaced first, then what binds, then
// mentions), each in its two directions: as this document's link, and as another document's link back to it.
const RELATION_LABELS = {
  supersedes: { outgoing: "Replaces", backlink: "Replaced by" },
  constrained_by: { outgoing: "Constrained by", backlink: "Constrains" },
  depends_on: { outgoing: "Depends on", backlink: "Needed by" },
  references: { outgoing: "References", backlink: "Referenced by" },
};
export const RELATION_ORDER = Object.keys(RELATION_LABELS);

/** A relation in words, as seen from the document: `outgoing` for its own link, `backlink` for another document's
 * link to it. "" for a relation the cards and Studio don't name. */
export function relationLabel(rel, direction) {
  return RELATION_LABELS[rel]?.[direction] ?? "";
}

export function knowledgeListPaths(project, query, standings) {
  const base = `/api/v1/projects/${encodeURIComponent(project)}/knowledge`;
  return (standings.length ? [...new Set(standings)] : [""]).map(standing => {
    const params = new URLSearchParams();
    if (query.trim()) params.set("q", query);
    if (standing) params.set("standing", standing);
    return `${base}/${query.trim() ? "search" : "documents"}${params.size ? `?${params}` : ""}`;
  });
}

export function mergeKnowledgeResults(responses, search) {
  const items = [...new Map(responses.flatMap(value => value.results ?? value.documents ?? []).map(item => [item.id, item])).values()];
  return search ? items.sort((a, b) => (b.score ?? 0) - (a.score ?? 0)) : items;
}
