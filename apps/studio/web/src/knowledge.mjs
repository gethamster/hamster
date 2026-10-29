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
