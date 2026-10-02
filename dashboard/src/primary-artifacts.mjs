/** Semantic roles remain stable when a document is renamed or revised. */
export const primaryRoles = [
  { kind: "brief", label: "Brief" },
  { kind: "criteria", label: "Spec" },
  { kind: "plan", label: "Plan" },
];
export function primaryArtifacts(thread) {
  const documents = [...(thread.jobs?.artifacts || []), ...(thread.records?.artifacts || [])];
  return primaryRoles.flatMap(role => {
    const artifact = documents.find(document => document.kind === role.kind);
    return artifact ? [{ ...role, id: artifact.id }] : [];
  });
}
export function withPrimaryBrief(thread) {
  if (primaryArtifacts(thread).some(item => item.kind === "brief")) return thread;
  const brief = {
    id: `${thread.id}:brief`, threadId: thread.id, kind: "brief", title: "Brief",
    body: thread.brief, revision: 0, at: new Date().toISOString(), producer: "Discovery",
  };
  return { ...thread, records: { ...thread.records, artifacts: [...thread.records.artifacts, brief] } };
}
export function currentBrief(thread) {
  const primary = primaryArtifacts(thread).find(item => item.kind === "brief");
  const document = [...(thread.jobs?.documentDrafts || []), ...(thread.jobs?.artifacts || []), ...(thread.records?.artifacts || [])]
    .find(item => (item.artifactId || item.id) === primary?.id);
  return document || { title: "Brief", body: thread.brief };
}
