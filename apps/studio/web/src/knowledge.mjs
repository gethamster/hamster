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

const LABELS = { accepted: "Accepted guidance", proposed: "Proposal", historical: "Historical", reference: "Reference" };
export function standingLabel(standing) {
  return LABELS[standing] || "Reference";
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

// List or Cards, per user (App passes storage already scoped to the signed-in user).
export const KNOWLEDGE_VIEW_KEY = "studio.knowledge-view";
const VIEWS = ["list", "cards"];
export function readKnowledgeView(storage) {
  try { const value = storage?.getItem(KNOWLEDGE_VIEW_KEY); return VIEWS.includes(value) ? value : "list"; }
  catch { return "list"; }
}
export function saveKnowledgeView(storage, value) {
  if (!VIEWS.includes(value)) return false;
  try { storage.setItem(KNOWLEDGE_VIEW_KEY, value); return true; }
  catch { return false; }
}

// Arrow-key movement through `count` items laid out `columns` wide; null when the key doesn't move.
export function moveIndex(key, index, count, columns = 1) {
  if (count < 1) return null;
  const step = { ArrowDown: columns, ArrowUp: -columns, ...(columns > 1 ? { ArrowRight: 1, ArrowLeft: -1 } : {}) }[key];
  if (key === "Home") return 0;
  if (key === "End") return count - 1;
  if (step === undefined) return null;
  const next = index + step;
  return next < 0 || next >= count ? index : next;
}
