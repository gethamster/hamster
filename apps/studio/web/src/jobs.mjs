export const jobsFor = (t) =>
  t.jobs || {
    context: [],
    artifacts: [],
    build: { mode: "new", app: "", repository: "" },
    secondApprover: "",
    signoffs: [],
  };
export function artifactReviews(artifact) {
  if (artifact.reviews !== undefined) return artifact.reviews;
  return [{ reviewerId: artifact.approverId, status: artifact.status, at: artifact.at,
    ...(artifact.approvedAt ? { approvedAt: artifact.approvedAt } : {}) }];
}
export function handoffContext(t) {
  const j = jobsFor(t);
  const artifacts = [...t.records.artifacts, ...j.artifacts];
  return [
    `Continue thread ${t.id}: ${t.title}`,
    `People: ${t.members.map((m) => m.name).join(", ")}`,
    `Brief: ${t.brief}`,
    `Current step: ${t.stage}; version ${t.revision}`,
    `App: ${j.build.mode === "existing" ? j.build.app : "New app"}`,
    `Repository: ${j.build.repository || "Not provided"}`,
    `Links:\n${j.context.map((c) => `${c.label}: ${c.url}`).join("\n") || "None"}`,
    `Artifacts:\n${artifacts.map((a) => `${a.title}${a.status ? ` (${a.status})` : ""}\n${a.body}`).join("\n\n") || "None"}`,
    `Latest feedback: ${t.feedback || "None"}`,
    "This is copied context from a local UX walkthrough, not a connected thread. Add the assistant response back to the thread manually.",
  ].join("\n\n");
}
