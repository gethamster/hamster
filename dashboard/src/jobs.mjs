import {
  validArtifactDocument,
  validArtifactDrafts,
} from "./artifact-edits.mjs";
const timestamp = (value) =>
  typeof value === "string" && Number.isFinite(Date.parse(value));
const text = (v, max = 4000) =>
  typeof v === "string" && v.trim().length > 0 && v.length <= max;
const web = (v) => {
  try {
    const u = new URL(v);
    return (
      ["http:", "https:"].includes(u.protocol) && !u.username && !u.password
    );
  } catch {
    return false;
  }
};
export const jobsFor = (t) =>
  t.jobs || {
    context: [],
    artifacts: [],
    build: { mode: "new", app: "", repository: "" },
    secondApprover: "",
    signoffs: [],
  };
const withJobs = (t, patch) => ({ ...t, jobs: { ...jobsFor(t), ...patch } });
export function addContext(t, label, url) {
  const jobs = jobsFor(t);
  if (!text(label, 120) || !text(url, 2000) || !web(url))
    throw new Error("Add a valid http or https link.");
  if (jobs.context.length >= 30)
    throw new Error("This thread supports up to 30 links.");
  return withJobs(t, {
    context: [
      ...jobs.context,
      {
        id: `link-${jobs.context.length + 1}`,
        label: label.trim(),
        url: url.trim(),
      },
    ],
  });
}
export function configureBuild(t, mode, app, repository, kind) {
  if (t.phase !== "discovery")
    throw new Error("This prototype has already been started.");
  if (
    !["new", "existing"].includes(mode) ||
    (mode === "existing" && !text(app, 120)) ||
    typeof app !== "string" ||
    app.length > 120 ||
    typeof repository !== "string" ||
    repository.length > 2000 ||
    (repository && !web(repository)) ||
    !["ideas", "notes", "estimate", "calculator"].includes(kind)
  )
    throw new Error("Choose an app and a valid repository link, if provided.");
  return {
    ...withJobs(t, {
      build: { mode, app: app.trim(), repository: repository.trim() },
    }),
    previewKind: kind,
  };
}
export function createDraftArtifact(t) {
  const jobs = jobsFor(t);
  if (jobs.artifacts.length >= 30) throw new Error("This thread supports up to 30 custom artifacts.");
  return withJobs(t, { artifacts: [...jobs.artifacts, {
    id: `${t.id}:custom:${jobs.artifacts.length + 1}`, title: "Untitled", body: "",
    document: { type: "doc", content: [{ type: "paragraph" }] },
    approverId: "owner", status: "draft", reviews: [], at: new Date().toISOString(),
  }] });
}
export function createArtifact(t, title, body, approverId, document) {
  const jobs = jobsFor(t);
  if (
    !text(title, 120) ||
    !text(body, 100000) ||
    (document !== undefined && !validArtifactDocument(document)) ||
    !t.members.some((m) => m.id === approverId)
  )
    throw new Error("Add a title, content, and approver.");
  if (jobs.artifacts.length >= 30)
    throw new Error("This thread supports up to 30 custom artifacts.");
  return withJobs(t, {
    artifacts: [
      ...jobs.artifacts,
      {
        id: `${t.id}:custom:${jobs.artifacts.length + 1}`,
        title: title.trim(),
        body: body.trim(),
        ...(document === undefined
          ? {}
          : { document: structuredClone(document) }),
        approverId,
        status: "pending",
        at: new Date().toISOString(),
      },
    ],
  });
}
export function artifactReviews(artifact) {
  if (artifact.reviews !== undefined) return artifact.reviews;
  return [{ reviewerId: artifact.approverId, status: artifact.status, at: artifact.at,
    ...(artifact.approvedAt ? { approvedAt: artifact.approvedAt } : {}) }];
}
const reviewStatus = (reviews) => {
  const active = reviews.filter((r) => r.status !== "cancelled");
  return active.some((r) => r.status !== "approved") ? "pending" : active.length ? "approved" : "draft";
};
function updateArtifactReviews(t, id, update) {
  const jobs = jobsFor(t);
  const artifact = jobs.artifacts.find((a) => a.id === id);
  if (!artifact) throw new Error("Artifact not found.");
  if (t.jobs?.documentDrafts?.some(d => d.artifactId === id))
    throw new Error("Submit the changed version before reviewing it.");
  const previousReviews = artifactReviews(artifact);
  const reviews = update(previousReviews);
  const version = artifact.version || 1;
  const eventFor = (review, status, at) => ({id: crypto.randomUUID(), version, reviewerId: review.reviewerId, status, comment: review.comment || "", at});
  const priorEvents = artifact.reviewEvents || previousReviews
    .filter(review => ["approved", "changes_requested", "cancelled"].includes(review.status))
    .map(review => eventFor(review, review.status, review.decidedAt || review.approvedAt || review.cancelledAt));
  const changes = reviews.flatMap(review => {
    const previous = previousReviews.find(item => item.reviewerId === review.reviewerId && item.status !== "cancelled");
    if (previous && JSON.stringify(previous) === JSON.stringify(review)) return [];
    if (review.status === "cancelled" && previousReviews.includes(review)) return [];
    const eventStatus = review.status === "pending" ? (previous ? "withdrawn" : "requested") : review.status;
    return [eventFor(review, eventStatus, new Date().toISOString())];
  });
  if (priorEvents.length + changes.length > 1000) throw new Error("This artifact has reached its review history limit.");
  const status = reviewStatus(reviews);
  const { approvedAt: _approvedAt, ...rest } = artifact;
  const next = { ...rest, reviews, status, reviewEvents: [...priorEvents, ...changes],
    ...(status === "approved" ? { approvedAt: new Date().toISOString() } : {}) };
  return withJobs(t, { artifacts: jobs.artifacts.map((a) => a.id === id ? next : a) });
}
export function requestArtifactReview(t, id, reviewerId) {
  const artifact = jobsFor(t).artifacts.find(a => a.id === id);
  if (artifact && !text(artifact.body, 100000)) throw new Error("Add content before requesting approval.");
  if (reviewerId === "owner" || !t.members.some((m) => m.id === reviewerId))
    throw new Error("Choose a teammate to review this artifact.");
  return updateArtifactReviews(t, id, (reviews) => {
    if (reviews.some((r) => r.reviewerId === reviewerId && r.status !== "cancelled"))
      throw new Error("This person already has a review request.");
    if (reviews.length >= 100) throw new Error("This artifact has reached its review request limit.");
    return [...reviews, { reviewerId, version: artifact.version || 1, status: "pending", at: new Date().toISOString() }];
  });
}
export function cancelArtifactReview(t, id, reviewerId) {
  return updateArtifactReviews(t, id, (reviews) => {
    if (!reviews.some((r) => r.reviewerId === reviewerId && r.status === "pending"))
      throw new Error("Only a pending review can be cancelled.");
    return reviews.map((r) => r.reviewerId === reviewerId && r.status === "pending"
      ? { ...r, status: "cancelled", cancelledAt: new Date().toISOString() } : r);
  });
}
export function setArtifactReview(t, id, actor, status, comment = "", expectedVersion) {
  const artifact = jobsFor(t).artifacts.find(a => a.id === id);
  if (expectedVersion !== undefined && expectedVersion !== (artifact?.version || 1))
    throw new Error("This version has changed. Review the latest version.");
  if (!["approved", "changes_requested", "pending"].includes(status) ||
      typeof comment !== "string" || comment.length > 5000)
    throw new Error("Choose a review decision and a comment of up to 5,000 characters.");
  return updateArtifactReviews(t, id, (reviews) => {
    if (!t.members.some((m) => m.id === actor) ||
        !reviews.some((r) => r.reviewerId === actor && r.status !== "cancelled"))
      throw new Error("Only the requested reviewer can change their decision.");
    const decidedAt = new Date().toISOString();
    return reviews.map((r) => {
      if (r.reviewerId !== actor || r.status === "cancelled") return r;
      const { approvedAt: _approvedAt, decidedAt: _decidedAt, ...rest } = r;
      return { ...rest, status, comment: comment.trim(),
        ...(status !== "pending" ? { decidedAt } : {}),
        ...(status === "approved" ? { approvedAt: decidedAt } : {}) };
    });
  });
}
export function approveArtifact(t, id, actor) {
  const artifact = jobsFor(t).artifacts.find((a) => a.id === id);
  if (!artifact || !artifactReviews(artifact).some((r) => r.reviewerId === actor && r.status === "pending"))
    throw new Error("Only the requested approver can approve this artifact.");
  return setArtifactReview(t, id, actor, "approved");
}
export function setSecondApprover(t, id) {
  const jobs = jobsFor(t);
  if (jobs.signoffs.length || t.phase === "released")
    throw new Error(
      "Approval requirements are locked after the first approval.",
    );
  if (id && (id === "owner" || !t.members.some((m) => m.id === id)))
    throw new Error("Choose a teammate as the second approver.");
  return withJobs(t, { secondApprover: id });
}
export function collectSignoff(t, actor) {
  const jobs = jobsFor(t);
  if (
    !jobs.secondApprover ||
    !t.members.some((m) => m.id === actor) ||
    t.phase !== "review" ||
    t.approvedRevision !== t.revision ||
    !["owner", jobs.secondApprover].includes(actor) ||
    jobs.signoffs.some((v) => v.actor === actor)
  )
    throw new Error(
      "This approval is not available for this person or version.",
    );
  return withJobs(t, {
    signoffs: [
      ...jobs.signoffs,
      { actor, revision: t.revision, at: new Date().toISOString() },
    ],
  });
}
export function clearSignoffs(t) {
  return t.jobs ? withJobs(t, { signoffs: [] }) : t;
}
function validCurrentRelease(t, j) {
  if (t.phase !== "released" || !j.secondApprover) return true;
  const approval = t.records.approvals.find(
    (a) => a.revision === t.revision && a.status === "approved",
  );
  return (
    !!approval &&
    Array.isArray(approval.signoffs) &&
    approval.signoffs.length === 2 &&
    j.signoffs.every((v) =>
      approval.signoffs.some(
        (saved) =>
          saved.actor === v.actor &&
          saved.revision === v.revision &&
          saved.at === v.at,
      ),
    )
  );
}
function validContext(items) {
  return (
    Array.isArray(items) &&
    items.length <= 30 &&
    items.every(
      (c) =>
        c &&
        text(c.id, 100) &&
        text(c.label, 120) &&
        text(c.url, 2000) &&
        web(c.url),
    ) &&
    new Set(items.map((c) => c.id)).size === items.length
  );
}
function validReviews(a, member) {
  if (a.reviews === undefined) return ["pending", "approved"].includes(a.status);
  const reviews = a.reviews;
  if (!Array.isArray(reviews) || reviews.length > 100) return false;
  const active = reviews.filter((r) => r && r.status !== "cancelled");
  return reviews.every((r) => r && member(r.reviewerId) && timestamp(r.at) &&
    (r.version === undefined || r.version === (a.version || 1)) &&
    ["pending", "approved", "changes_requested", "cancelled"].includes(r.status) &&
    (r.comment === undefined || (typeof r.comment === "string" && r.comment.length <= 5000)) &&
    (r.status === "changes_requested" ? timestamp(r.decidedAt) :
      r.status === "approved" ? (r.decidedAt === undefined || timestamp(r.decidedAt)) : r.decidedAt === undefined) &&
    (r.status === "approved" ? timestamp(r.approvedAt) : r.approvedAt === undefined) &&
    (r.status === "cancelled" ? timestamp(r.cancelledAt) : r.cancelledAt === undefined)) &&
    new Set(active.map((r) => r.reviewerId)).size === active.length &&
    a.status === reviewStatus(reviews);
}
function validArtifacts(items, member) {
  return (
    Array.isArray(items) &&
    items.length <= 30 &&
    items.every(
      (a) =>
        a &&
        text(a.id) &&
        text(a.title, 120) &&
        (text(a.body, 100000) || (a.status === "draft" && typeof a.body === "string" && a.body.length <= 100000)) &&
        (a.document === undefined || validArtifactDocument(a.document)) &&
        member(a.approverId) &&
        validReviews(a, member) &&
        (a.reviewEvents === undefined || (Array.isArray(a.reviewEvents) && a.reviewEvents.length <= 1000 &&
          new Set(a.reviewEvents.map(event => event?.id)).size === a.reviewEvents.length &&
          a.reviewEvents.every(event => event && text(event.id) && event.version === (a.version || 1) && member(event.reviewerId) &&
            ["requested", "approved", "changes_requested", "cancelled", "withdrawn"].includes(event.status) && timestamp(event.at) &&
            typeof event.comment === "string" && event.comment.length <= 5000))) &&
        (a.version === undefined || (Number.isInteger(a.version) && a.version > 0)) &&
        (a.versions === undefined || (Array.isArray(a.versions) && a.versions.length <= 500 && new Set(a.versions.map(v => v?.version)).size === a.versions.length && a.versions.every(v => v && v.versions === undefined && v.id === a.id && v.version < a.version && validArtifacts([v], member)))) &&
        timestamp(a.at) &&
        (a.status !== "approved" || timestamp(a.approvedAt)),
    ) &&
    new Set(items.map((a) => a.id)).size === items.length
  );
}
function validBuild(build) {
  return (
    !!build &&
    ["new", "existing"].includes(build.mode) &&
    typeof build.app === "string" &&
    build.app.length <= 120 &&
    (build.mode !== "existing" || text(build.app, 120)) &&
    typeof build.repository === "string" &&
    build.repository.length <= 2000 &&
    (!build.repository || web(build.repository))
  );
}
function validSignoffs(t, j, member) {
  return (
    typeof j.secondApprover === "string" &&
    (!j.secondApprover ||
      (j.secondApprover !== "owner" && member(j.secondApprover))) &&
    Array.isArray(j.signoffs) &&
    j.signoffs.length <= 2 &&
    j.signoffs.every(
      (v) =>
        v &&
        ["owner", j.secondApprover].includes(v.actor) &&
        member(v.actor) &&
        v.revision === t.revision &&
        timestamp(v.at),
    ) &&
    new Set(j.signoffs.map((v) => v.actor)).size === j.signoffs.length &&
    (!j.signoffs.length ||
      (!!j.secondApprover && ["review", "released"].includes(t.phase))) &&
    (t.phase !== "released" ||
      !j.secondApprover ||
      (j.signoffs.length === 2 && validCurrentRelease(t, j)))
  );
}
export function validJobs(t) {
  if (t.jobs === undefined) return true;
  const j = t.jobs,
    member = (id) => t.members.some((m) => m.id === id);
  return (
    !!j &&
    validContext(j.context) &&
    validArtifacts(j.artifacts, member) &&
    validBuild(j.build) &&
    validArtifactDrafts(t, j.documentDrafts) &&
    validSignoffs(t, j, member)
  );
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
