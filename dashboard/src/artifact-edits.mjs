import { jobsFor, requestArtifactReview } from "./jobs.mjs";
const nodeTypes = new Set([
  "doc",
  "paragraph",
  "text",
  "heading",
  "bulletList",
  "orderedList",
  "listItem",
  "taskList",
  "taskItem",
  "blockquote",
  "codeBlock",
  "hardBreak",
  "horizontalRule",
  "table",
  "tableRow",
  "tableHeader",
  "tableCell",
]);
const markTypes = new Set([
  "bold",
  "italic",
  "underline",
  "strike",
  "code",
  "link",
]);
export const safeArtifactLink = (value) => {
  try {
    const url = new URL(value);
    return (
      ["https:", "http:", "mailto:"].includes(url.protocol) &&
      !url.username &&
      !url.password
    );
  } catch {
    return false;
  }
};
const attrsValid = (attrs) =>
  attrs === undefined ||
  (attrs &&
    typeof attrs === "object" &&
    !Array.isArray(attrs) &&
    Object.entries(attrs).every(([key, value]) => {
      if (key === "href")
        return typeof value === "string" && safeArtifactLink(value);
      if (key === "level")
        return Number.isInteger(value) && value >= 1 && value <= 6;
      if (["start", "colspan", "rowspan"].includes(key))
        return Number.isInteger(value) && value >= 1 && value <= 10000;
      if (key === "colwidth")
        return (
          value === null ||
          (Array.isArray(value) &&
            value.length <= 100 &&
            value.every((v) => Number.isFinite(v) && v > 0 && v <= 10000))
        );
      if (key === "checked") return typeof value === "boolean";
      if (key === "width")
        return (
          value === null ||
          (Number.isFinite(value) && value > 0 && value <= 10000)
        );
      if (key === "align" || key === "textAlign")
        return (
          value === null ||
          ["left", "center", "right", "justify"].includes(value)
        );
      if (["language", "title", "target", "rel", "class"].includes(key))
        return (
          value === null || (typeof value === "string" && value.length <= 200)
        );
      return false;
    }));
const blocks = new Set([
  "paragraph",
  "heading",
  "bulletList",
  "orderedList",
  "taskList",
  "blockquote",
  "codeBlock",
  "horizontalRule",
  "table",
]);
function validChildren(node) {
  const children = node.content === undefined ? [] : node.content;
  if (!Array.isArray(children)) return false;
  if (["text", "hardBreak", "horizontalRule"].includes(node.type))
    return children.length === 0;
  if (["paragraph", "heading"].includes(node.type))
    return children.every((child) =>
      ["text", "hardBreak"].includes(child?.type),
    );
  if (node.type === "codeBlock")
    return children.every(
      (child) => child?.type === "text" && !child.marks?.length,
    );
  if (node.type === "tableRow")
    return children.every((child) =>
      ["tableCell", "tableHeader"].includes(child?.type),
    );
  if (!children.length) return false;
  if (["doc", "blockquote", "tableCell", "tableHeader"].includes(node.type))
    return children.every((child) => blocks.has(child?.type));
  if (node.type === "table")
    return children.every((child) => child?.type === "tableRow");
  if (node.type === "taskList")
    return children.every((child) => child?.type === "taskItem");
  if (["bulletList", "orderedList"].includes(node.type))
    return children.every((child) => child?.type === "listItem");
  if (["taskItem", "listItem"].includes(node.type))
    return (
      children[0]?.type === "paragraph" &&
      children.every((child) => blocks.has(child?.type))
    );
  return false;
}
export function validArtifactDocument(document) {
  let count = 0;
  const visit = (node, depth) => {
    if (
      !node ||
      typeof node !== "object" ||
      Array.isArray(node) ||
      depth > 40 ||
      ++count > 10000 ||
      !nodeTypes.has(node.type) ||
      !attrsValid(node.attrs)
    )
      return false;
    if (
      Object.keys(node).some(
        (k) => !["type", "attrs", "text", "content", "marks"].includes(k),
      )
    )
      return false;
    if (
      node.text !== undefined &&
      (node.type !== "text" ||
        typeof node.text !== "string" ||
        !node.text.length ||
        node.text.length > 100000)
    )
      return false;
    if (node.type === "text" && typeof node.text !== "string") return false;
    if (
      node.marks !== undefined &&
      (!Array.isArray(node.marks) ||
        node.marks.length > 6 ||
        !node.marks.every(
          (m) =>
            m &&
            markTypes.has(m.type) &&
            attrsValid(m.attrs) &&
            Object.keys(m).every((k) => ["type", "attrs"].includes(k)),
        ))
    )
      return false;
    return (
      validChildren(node) &&
      (node.content === undefined ||
        (Array.isArray(node.content) &&
          node.content.every((n) => visit(n, depth + 1))))
    );
  };
  try {
    return (
      document?.type === "doc" &&
      JSON.stringify(document).length <= 500000 &&
      visit(document, 0)
    );
  } catch {
    return false;
  }
}
const artifactsFor = (t) => [
  ...(t.jobs?.artifacts || []),
  ...(t.records?.artifacts || []),
];
const validDraft = (d) =>
  d &&
  typeof d.title === "string" &&
  !!d.title.trim() &&
  d.title.length <= 120 &&
  typeof d.body === "string" &&
  d.body.length <= 100000 &&
  validArtifactDocument(d.document);
export const artifactDraftFor = (thread, id) =>
  thread.jobs?.documentDrafts?.find((d) => d.artifactId === id);
export function validArtifactDrafts(thread, drafts) {
  if (drafts === undefined) return true;
  const ids = new Set(artifactsFor(thread).map((a) => a.id));
  return (
    Array.isArray(drafts) &&
    drafts.length <= 500 &&
    new Set(drafts.map((d) => d?.artifactId)).size === drafts.length &&
    drafts.every(
      (d) =>
        validDraft(d) &&
        ids.has(d.artifactId) &&
        typeof d.updatedAt === "string" &&
        Number.isFinite(Date.parse(d.updatedAt)),
    )
  );
}
export function saveArtifactDraft(thread, id, input) {
  if (!artifactsFor(thread).some((a) => a.id === id) || !validDraft(input))
    throw new Error("Enter a document title and valid content.");
  const unreviewed = thread.jobs?.artifacts.find(a => a.id === id && a.status === "draft" && a.reviews?.length === 0);
  if (unreviewed) return { ...thread, jobs: { ...jobsFor(thread), artifacts: thread.jobs.artifacts.map(a => a.id === id ? { ...a, title: input.title.trim(), body: input.body, document: structuredClone(input.document) } : a) } };
  const jobs = jobsFor(thread),
    existing = jobs.documentDrafts || [];
  if (!existing.some((d) => d.artifactId === id) && existing.length >= 500)
    throw new Error("This thread has reached its document limit.");
  const draft = {
    artifactId: id,
    title: input.title.trim(),
    body: input.body,
    document: structuredClone(input.document),
    updatedAt: new Date().toISOString(),
  };
  return {
    ...thread,
    jobs: {
      ...jobs,
      documentDrafts: [...existing.filter((d) => d.artifactId !== id), draft],
    },
  };
}
export function submitArtifactDraft(thread, id, approverId) {
  const draft = artifactDraftFor(thread, id);
  if (!draft)
    throw new Error("Save document changes before requesting approval.");
  const previous = artifactsFor(thread).find(a => a.id === id);
  const { versions = [], ...snapshot } = previous;
  const revision = previous.version || 1;
  const next = {
    ...snapshot, title: draft.title, body: draft.body,
    document: structuredClone(draft.document), version: revision + 1,
    versions: [...versions, structuredClone({ ...snapshot, version: revision, approverId: snapshot.approverId || approverId, ...(snapshot.status ? {} : {status: "draft", reviews: []}) })],
    status: "draft", reviews: [], reviewEvents: [], approverId,
    at: new Date().toISOString(),
  };
  delete next.approvedAt;
  const jobs = jobsFor(thread);
  const updated = { ...thread, jobs: { ...jobs,
    artifacts: jobs.artifacts.some(a => a.id === id)
      ? jobs.artifacts.map(a => a.id === id ? next : a)
      : [...jobs.artifacts, next],
    documentDrafts: (jobs.documentDrafts || []).filter(d => d.artifactId !== id),
  } };
  return requestArtifactReview(updated, id, approverId);
}
export function artifactVersions(artifact) {
  return [...(artifact.versions || []), { ...artifact, version: artifact.version || 1 }];
}
