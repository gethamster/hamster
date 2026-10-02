import { validReleaseSignals } from "./release-signals.mjs";
/** Persisted demo evidence. No production checks or deployments are represented. */
export const emptyRecords = () => ({
  artifacts: [],
  prototypes: [],
  approvals: [],
  releases: [],
  events: [],
  migrated: false,
});
const stamp = () => new Date().toISOString();
function artifact(t, kind, title, body, revision, at, index) {
  return {
    id: `${t.id}:artifact:${index}`,
    threadId: t.id,
    kind,
    title,
    body,
    revision,
    at,
    producer: ["brief", "criteria", "plan"].includes(kind)
      ? "Discovery"
      : "Delivery",
  };
}
export function recordTransition(previous, next, action, actor) {
  const base = previous.records || emptyRecords();
  let r = { ...base };
  const at = stamp();
  const rev = next.revision;
  const addArtifacts = (specs) => {
    r = {
      ...r,
      artifacts: [
        ...r.artifacts,
        ...specs.map(([kind, title, body], i) =>
          artifact(next, kind, title, body, rev, at, r.artifacts.length + i),
        ),
      ],
    };
  };
  if (action === "build")
    addArtifacts([
      ...(!r.artifacts.some(a => a.kind === "brief") ? [["brief", "Agreed brief", next.brief]] : []),
      [
        "criteria",
        "Acceptance criteria",
        `Outcome: ${next.brief}\n\n• Complete the primary interaction without leaving the prototype.\n• Handle empty input without losing existing work.\n• Review the result with the thread owner.\n\nIllustrative criteria; Discovery is simulated.`,
      ],
      [
        "plan",
        "Delivery plan",
        "1. Build the smallest interactive slice.\n2. Exercise the primary and empty-input paths.\n3. Collect feedback on a revision-specific preview.\n4. Request approval before a demo release.",
      ],
    ]);
  if (
    action === "complete" ||
    (action === "message" && ["prototype", "review"].includes(previous.phase))
  ) {
    r = {
      ...r,
      approvals: r.approvals.map((a) =>
        a.status === "pending" ? { ...a, status: "superseded" } : a,
      ),
    };
    addArtifacts([
      [
        "implementation",
        `Implementation · v${rev}`,
        `Interactive ${next.previewKind || "ideas"} sample attached to this revision.\n${next.feedback ? `Requested change: ${next.feedback}\nFeedback is recorded, not automatically implemented.` : "Primary interactions are available in the sample preview."}`,
      ],
      [
        "evidence",
        `Test evidence · v${rev}`,
        "Illustrative checklist, not executed CI evidence:\n• Primary interaction: ready for manual review\n• Empty input: ready for manual review\n• Persistence and production integration: out of scope",
      ],
    ]);
    r = {
      ...r,
      prototypes: [
        ...r.prototypes,
        {
          id: `${next.id}:prototype:${rev}`,
          threadId: next.id,
          title: next.title,
          revision: rev,
          brief: next.brief,
          feedback: next.feedback,
          previewKind: next.previewKind || "ideas",
          artifactIds: r.artifacts.map((a) => a.id),
          at,
        },
      ],
    };
  }
  const snapshot = r.prototypes.find((p) => p.revision === rev);
  if (action === "review" && snapshot)
    r = {
      ...r,
      approvals: [
        ...r.approvals,
        {
          id: `${next.id}:approval:${rev}`,
          threadId: next.id,
          title: next.title,
          revision: rev,
          prototypeId: snapshot.id,
          artifactIds: snapshot.artifactIds,
          status: "pending",
          requestedBy: actor,
          at,
        },
      ],
    };
  if (action === "release" && snapshot) {
    const approval = r.approvals.find(
      (a) => a.revision === rev && a.status === "pending",
    );
    if (!approval) throw new Error("This revision has no pending approval.");
    r = {
      ...r,
      approvals: r.approvals.map((a) =>
        a.id === approval.id
          ? {
              ...a,
              status: "approved",
              approvedBy: actor,
              approvedAt: at,
              ...(next.jobs?.secondApprover
                ? { signoffs: next.jobs.signoffs }
                : {}),
            }
          : a,
      ),
      releases: [
        ...r.releases,
        {
          id: `${next.id}:release:${rev}`,
          threadId: next.id,
          title: next.title,
          revision: rev,
          prototypeId: snapshot.id,
          approvalId: approval.id,
          artifactIds: snapshot.artifactIds,
          environment: "Demo",
          at,
        },
      ],
    };
  }
  if (action !== "message" || previous.phase !== "discovery") {
    const names = {
      build: "Brief agreed · handed to Delivery",
      complete: `Prototype v${rev} ready`,
      message: ["building", "released"].includes(previous.phase)
        ? "Discussion continued"
        : `Feedback recorded · prototype v${rev}`,
      review: `Approval requested · v${rev}`,
      release: `Released to demo · v${rev}`,
    };
    r = {
      ...r,
      events: [...r.events, { title: names[action], revision: rev, at }],
    };
  }
  return { ...next, records: r };
}
export function migrateRecords(t) {
  let next = { ...t, records: emptyRecords() };
  if (t.phase !== "discovery") {
    next = recordTransition(next, next, "build", "owner");
    if (t.revision > 0)
      next = recordTransition(next, next, "complete", "owner");
  }
  return {
    ...next,
    records: {
      ...next.records,
      events: [],
      migrated: true,
      observed: { phase: t.phase, revision: t.revision },
    },
  };
}

export function validRecords(t) {
  const r = t.records;
  const historical = (phase) =>
    r.migrated &&
    r.observed?.phase === phase &&
    r.observed.revision === t.revision;
  const text = (v) =>
    typeof v === "string" && v.length > 0 && v.length <= 20000;
  if (
    !r ||
    typeof r.migrated !== "boolean" ||
    !["artifacts", "prototypes", "approvals", "releases", "events"].every(
      (k) => Array.isArray(r[k]) && r[k].length <= 1000,
    )
  )
    return false;
  if (!validReleaseSignals(t)) return false;
  const all = [...r.artifacts, ...r.prototypes, ...r.approvals, ...r.releases];
  if (
    !all.every(
      (x) =>
        x &&
        text(x.id) &&
        x.threadId === t.id &&
        text(x.title) &&
        Number.isSafeInteger(x.revision) &&
        x.revision >= 0 &&
        x.revision <= t.revision &&
        text(x.at),
    )
  )
    return false;
  if (new Set(all.map((x) => x.id)).size !== all.length) return false;
  if (
    new Set(r.prototypes.map((p) => p.revision)).size !== r.prototypes.length ||
    new Set(r.approvals.map((a) => a.revision)).size !== r.approvals.length
  )
    return false;
  if (t.revision > 0 && !r.prototypes.some((p) => p.revision === t.revision))
    return false;
  if (
    r.approvals.some(
      (a) =>
        a.status === "pending" &&
        (a.revision !== t.revision || t.phase !== "review"),
    )
  )
    return false;
  if (
    t.phase === "review" &&
    !historical("review") &&
    !r.approvals.some(
      (a) => a.revision === t.revision && a.status === "pending",
    )
  )
    return false;
  if (
    t.phase === "released" &&
    !historical("released") &&
    !r.releases.some((x) => x.revision === t.revision)
  )
    return false;
  if (
    !r.artifacts.every(
      (a) =>
        text(a.body) &&
        ["brief", "criteria", "plan", "implementation", "evidence"].includes(
          a.kind,
        ) &&
        ["Discovery", "Delivery"].includes(a.producer),
    )
  )
    return false;
  const current = r.prototypes.find((p) => p.revision === t.revision);
  if (
    current &&
    (current.brief !== t.brief ||
      current.feedback !== t.feedback ||
      current.previewKind !== (t.previewKind || "ideas") ||
      current.title !== t.title)
  )
    return false;
  const sameIds = (a, b) =>
    a.length === b.length && a.every((id, i) => id === b[i]);
  const links = (x) =>
    Array.isArray(x.artifactIds) &&
    x.artifactIds.length <= 1000 &&
    new Set(x.artifactIds).size === x.artifactIds.length &&
    x.artifactIds.every((id) =>
      r.artifacts.some((a) => a.id === id && a.revision <= x.revision),
    );
  if (
    !r.prototypes.every(
      (p) =>
        p.revision > 0 &&
        text(p.brief) &&
        typeof p.feedback === "string" &&
        p.feedback.length <= 4000 &&
        ["ideas", "notes", "estimate", "calculator"].includes(p.previewKind) &&
        links(p),
    )
  )
    return false;
  const preview = (x) =>
    r.prototypes.some(
      (p) =>
        p.id === x.prototypeId &&
        p.revision === x.revision &&
        p.title === x.title &&
        Array.isArray(x.artifactIds) &&
        sameIds(p.artifactIds, x.artifactIds),
    );
  if (
    !r.approvals.every(
      (a) =>
        preview(a) &&
        links(a) &&
        (a.signoffs === undefined ||
          (Array.isArray(a.signoffs) &&
            a.signoffs.length === 2 &&
            new Set(a.signoffs.map((v) => v.actor)).size === 2 &&
            a.signoffs.some((v) => v.actor === "owner") &&
            a.signoffs.every(
              (v) =>
                v &&
                v.revision === a.revision &&
                typeof v.at === "string" &&
                Number.isFinite(Date.parse(v.at)) &&
                t.members.some((m) => m.id === v.actor),
            ))) &&
        ["pending", "superseded", "approved"].includes(a.status) &&
        t.members.some((m) => m.id === a.requestedBy) &&
        (a.status !== "approved" ||
          (text(a.approvedAt) &&
            t.members.some(
              (m) =>
                m.id === a.approvedBy &&
                (["owner", "reviewer"].includes(m.role) ||
                  (Array.isArray(a.signoffs) &&
                    a.signoffs.length === 2 &&
                    a.signoffs.some((v) => v.actor === "owner") &&
                    a.signoffs.some((v) => v.actor === a.approvedBy) &&
                    a.signoffs.every(
                      (v) =>
                        v.revision === a.revision &&
                        t.members.some((person) => person.id === v.actor),
                    ))),
            ))),
    )
  )
    return false;
  if (
    !r.releases.every(
      (x) =>
        preview(x) &&
        links(x) &&
        x.environment === "Demo" &&
        r.approvals.some(
          (a) =>
            a.id === x.approvalId &&
            a.status === "approved" &&
            a.revision === x.revision &&
            a.prototypeId === x.prototypeId &&
            a.approvedAt === x.at &&
            sameIds(a.artifactIds, x.artifactIds),
        ),
    )
  )
    return false;
  return r.events.every(
    (e) =>
      e &&
      text(e.title) &&
      text(e.at) &&
      Number.isSafeInteger(e.revision) &&
      e.revision >= 0 &&
      e.revision <= t.revision,
  );
}
