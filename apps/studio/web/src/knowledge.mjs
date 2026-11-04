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

